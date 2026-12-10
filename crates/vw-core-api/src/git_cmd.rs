//! The `git` command: the shared state, the dispatcher,
//! the branch bar (`status`), the Commit dialog (`prepareCommit`, `draftMessage`, `commit`) and the per-project
//! settings. Push, pull requests, the PR card and "Bring into main" are in `git_publish.rs`.
//!
//! Depends on: vw-git (git and forge side), `changes_facts` (the session's folder and running turn), `worktrees`
//! (records: is this session a copy, its base), `changes` (committed files leave the review), the key service
//! (the message model). Called by: `dispatch` (the `git` command).
//! Invariants:
//! - Without a changes folder (tests, runs without app data) the command answers `internal` "git is off".
//! - git work runs on `spawn_blocking`; a commit, push or bring-in of one repository runs one at a time
//!   (`GitHub::lock`).
//! - Nothing here reaches the network except the message model call (the user's key, the core's own direct
//!   call like OCR) and what `git_publish` does after a confirmation.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use vw_platform::sync::LockRecover;

use vw_git::GitError;
use vw_git::commit::{self, Expected};
use vw_git::identity::{self, CommitIdentity};
use vw_git::pr::PrCard;
use vw_git::state;

use crate::changes_facts::facts;
use crate::command::Origin;
use crate::core::Core;
use crate::error::{CoreError, ErrorCode};
use crate::git_view::{
    CommitPlanView, GitLocation, GitRequest, GitResult, GitSettings, GitStatusView,
};
use crate::worktrees::blocking;

struct CommitInput {
    paths: Vec<String>,
    message: String,
    expected: Expected,
    run_hooks: bool,
    identity: Option<CommitIdentity>,
}

/// The cached PR card of a session, and when the forge was last asked.
#[derive(Debug, Clone, Default)]
pub(crate) struct CardCache {
    pub(crate) card: Option<PrCard>,
    pub(crate) source: Option<crate::git_view::PrSource>,
    pub(crate) fetched_at_ms: u64,
    pub(crate) fetched_clock: Option<crate::clock::ClockReading>,
    pub(crate) note: Option<String>,
}

impl CardCache {
    pub(crate) fn within_floor(&self, now: crate::clock::ClockReading, floor: u64) -> bool {
        self.fetched_clock.is_some_and(|at| {
            now.instant.saturating_duration_since(at.instant)
                < std::time::Duration::from_millis(floor)
        })
    }
}

#[derive(Default)]
pub(crate) struct ApiPause {
    started: Option<crate::clock::ClockReading>,
    wait_ms: u64,
}
impl ApiPause {
    pub(crate) fn set(&mut self, now: crate::clock::ClockReading, reset_s: Option<u64>) {
        self.started = Some(now);
        self.wait_ms = reset_s.map_or(3_600_000, |s| {
            s.saturating_mul(1000).saturating_sub(now.wall_ms)
        });
    }
    pub(crate) fn left(&self, now: crate::clock::ClockReading) -> u64 {
        self.started.map_or(0, |at| {
            self.wait_ms.saturating_sub(
                u64::try_from(
                    now.instant
                        .saturating_duration_since(at.instant)
                        .as_millis(),
                )
                .unwrap_or(u64::MAX),
            )
        })
    }
}

/// The git feature's state in the core.
pub(crate) struct GitHub {
    /// `<changes dir>/git` (off without a changes folder).
    pub(crate) root: Option<PathBuf>,
    /// One commit, push or bring-in at a time.
    pub(crate) lock: tokio::sync::Mutex<()>,
    /// PR cards per session and selected repository.
    pub(crate) cards: Mutex<HashMap<String, CardCache>>,
    /// The Git panel's pull request lists, per session and repository (`git_pr_list`).
    pub(crate) lists: Mutex<HashMap<String, crate::git_pr_list::ListCache>>,
    /// Nested roots discovered from this loaded session's file effects; every use revalidates them.
    pub(crate) repos: Mutex<HashMap<String, (PathBuf, BTreeSet<String>)>>,
    /// GitHub's public API: the monotonic pause after a low rate budget.
    pub(crate) api_pause: Mutex<ApiPause>,
    /// Set once the person has been told that the saved Git settings file cannot be read (once per run).
    pub(crate) settings_damage_told: std::sync::atomic::AtomicBool,
}

impl GitHub {
    pub(crate) fn new(changes_dir: Option<&Path>) -> Self {
        Self {
            root: changes_dir.map(|d| d.join("git")),
            lock: tokio::sync::Mutex::new(()),
            cards: Mutex::new(HashMap::new()),
            lists: Mutex::new(HashMap::new()),
            repos: Mutex::new(HashMap::new()),
            api_pause: Mutex::new(ApiPause::default()),
            settings_damage_told: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// A private sub-folder of ours (`tmp` for message files, `gh` as gh's neutral folder), created on use.
    pub(crate) fn folder(&self, name: &str) -> Result<PathBuf, CoreError> {
        let root = self.root.as_ref().ok_or_else(|| {
            CoreError::new(
                ErrorCode::Internal,
                "git is off in this run (no data folder)",
            )
        })?;
        let dir = root.join(name);
        vw_platform::ensure_private_dir(root)
            .and_then(|()| vw_platform::ensure_private_dir(&dir))
            .map_err(|e| {
                CoreError::new(
                    ErrorCode::Internal,
                    format!("cannot prepare {}: {e}", dir.display()),
                )
            })?;
        Ok(dir)
    }

    pub(crate) fn card(&self, session: &str, root: &Path) -> CardCache {
        self.cards
            .lock_or_recover()
            .get(&format!("{session}:{}", root.display()))
            .cloned()
            .unwrap_or_default()
    }
}

#[allow(clippy::needless_pass_by_value)] // used as `.map_err(git_error)`
/// Maps a vw-git error to the command error (`blocked`/`rejected` as server codes, so the UI shows the text).
pub(crate) fn git_error(error: GitError) -> CoreError {
    let (code, server) = match &error {
        GitError::Blocked(_) => (ErrorCode::Denied, Some("blocked")),
        GitError::Stale(_) => (ErrorCode::Stale, None),
        GitError::Rejected(_) => (ErrorCode::ServerError, Some("rejected")),
        GitError::NotFound(_) => (ErrorCode::NotFound, None),
        _ => (ErrorCode::Internal, None),
    };
    let mut out = CoreError::new(code, error.to_string());
    out.server_code = server.map(str::to_owned);
    out
}

/// What the core knows about a session's git place.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    /// The working tree root.
    pub(crate) root: PathBuf,
    /// Its git dir.
    pub(crate) git_dir: PathBuf,
    /// The main repository's root (the copy's source; the root itself for a folder session).
    pub(crate) main_root: PathBuf,
    /// Copy or folder.
    pub(crate) location: GitLocation,
    /// A copy's base branch.
    pub(crate) base: Option<String>,
    /// A copy's own branch.
    pub(crate) own_branch: Option<String>,
    /// The session title.
    pub(crate) title: String,
    /// The agent's turn is running.
    pub(crate) running: bool,
}

impl Core {
    /// Executes one `git` request.
    ///
    /// # Errors
    /// `notFound` (unknown session, no repository), `denied` with server code `blocked` (the action is not
    /// possible here; the message says why), `stale`, `serverError`/`rejected` (git or the forge said no),
    /// `confirmationDeclined`, `internal`.
    pub async fn git(&self, origin: Origin, request: GitRequest) -> Result<GitResult, CoreError> {
        match request {
            GitRequest::Identity => {
                let shared = self.shared.clone();
                let settings = blocking(move || crate::git_identity::load(&shared.git)).await??;
                Ok(GitResult::Identity { settings })
            }
            GitRequest::SetIdentity { identity } => {
                let _guard = self.shared.git.lock.lock().await;
                let shared = self.shared.clone();
                let settings =
                    blocking(move || crate::git_identity::save(&shared.git, &identity)).await??;
                Ok(GitResult::Identity { settings })
            }
            GitRequest::AnswerIdentity { ask_id, identity } => {
                let _guard = self.shared.git.lock.lock().await;
                let shared = self.shared.clone();
                blocking(move || crate::git_identity_ask::answer(&shared, &ask_id, identity))
                    .await??;
                let shared = self.shared.clone();
                let settings = blocking(move || crate::git_identity::load(&shared.git)).await??;
                Ok(GitResult::Identity { settings })
            }
            GitRequest::Status { session_id, repo } => {
                self.git_status(&session_id, repo.as_deref()).await
            }
            GitRequest::PrepareCommit { session_id, repo } => {
                self.git_prepare(&session_id, repo.as_deref()).await
            }
            GitRequest::DraftMessage {
                session_id,
                repo,
                paths,
            } => self.git_draft(&session_id, repo.as_deref(), paths).await,
            GitRequest::Commit {
                session_id,
                repo,
                paths,
                message,
                branch,
                expected_head,
                run_hooks,
                identity,
            } => {
                let expected = Expected {
                    head: expected_head,
                    branch,
                };
                self.git_commit(
                    &session_id,
                    repo.as_deref(),
                    CommitInput {
                        paths,
                        message,
                        expected,
                        run_hooks,
                        identity,
                    },
                )
                .await
            }
            GitRequest::Settings { session_id, repo } => {
                let (_, place) = self.git_selected_place(&session_id, repo.as_deref())?;
                Ok(GitResult::Settings {
                    settings: self.git_settings(&place.main_root),
                })
            }
            GitRequest::SetSettings {
                session_id,
                repo,
                instruction,
                credit,
                run_hooks,
            } => {
                let (_, place) = self.git_selected_place(&session_id, repo.as_deref())?;
                let mut settings = self.git_settings(&place.main_root);
                if let Some(text) = instruction {
                    settings.instruction = text.chars().take(2000).collect();
                }
                if let Some(on) = credit {
                    settings.credit = on;
                }
                if let Some(on) = run_hooks {
                    settings.run_hooks = on;
                }
                // A disk-confirmed write: on the blocking pool, like the identity's.
                let (shared, root, saved) = (
                    self.shared.clone(),
                    place.main_root.clone(),
                    settings.clone(),
                );
                blocking(move || crate::git_settings::save(&shared.git, &root, &saved)).await??;
                Ok(GitResult::Settings { settings })
            }
            other => self.git_publish(origin, other).await,
        }
    }

    /// The session's git place, or why there is none.
    pub(crate) fn git_place(&self, session_id: &str) -> Result<Place, CoreError> {
        if let Some(folder) = self.workspace_folder(session_id)? {
            let (root, git_dir) = state::locate(&folder)
                .map_err(git_error)?
                .filter(|(root, _)| *root == folder)
                .ok_or_else(|| {
                    CoreError::new(
                        ErrorCode::NotFound,
                        "This folder has no version history yet.",
                    )
                })?;
            return Ok(Place {
                main_root: root.clone(),
                root,
                git_dir,
                location: GitLocation::Folder,
                base: None,
                own_branch: None,
                title: String::new(),
                running: false,
            });
        }
        let view = self
            .shared
            .store
            .view(session_id)
            .ok_or_else(|| CoreError::not_loaded(session_id))?;
        let session = facts(&view.state);
        let folder = session
            .cwd
            .clone()
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "the chat has no folder yet"))?;
        let located = state::locate(&folder).map_err(git_error)?;
        let Some((root, git_dir)) = located else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                "this chat's folder is not in a git repository",
            ));
        };
        let record = self
            .shared
            .worktrees
            .records()
            .ok()
            .and_then(|r| r.get(session_id))
            .filter(|r| r.decision != Some(vw_worktrees::Decision::Removed));
        let (location, base, own_branch, main_root) = match record {
            Some(r) => (
                GitLocation::Copy,
                Some(r.base_name.clone()),
                Some(r.branch.clone()),
                r.repo_root.clone(),
            ),
            None => (GitLocation::Folder, None, None, root.clone()),
        };
        // A base given as a commit id (a detached start) is not a branch to compare with.
        let base = base.filter(|b| {
            vw_git::names::valid_ref_name(b)
                && !(b.len() >= 40 && b.chars().all(|c| c.is_ascii_hexdigit()))
        });
        Ok(Place {
            root,
            git_dir,
            main_root,
            location,
            base,
            own_branch,
            title: session.title.clone().unwrap_or_default(),
            running: session.running.is_some(),
        })
    }

    /// The repository's saved settings; the defaults when none were saved. A settings file that exists but cannot be
    /// read gives the defaults too, and the person is told once per run, so the shown choices are not taken for saved
    /// ones.
    pub(crate) fn git_settings(&self, main_root: &Path) -> GitSettings {
        let loaded = crate::git_settings::load(&self.shared.git, main_root);
        if loaded.damaged
            && !self
                .shared
                .git
                .settings_damage_told
                .swap(true, std::sync::atomic::Ordering::AcqRel)
            && let Some(file) = crate::git_settings::file(&self.shared.git)
        {
            self.shared.emit(crate::CoreEvent::Alert {
                session_id: None,
                kind: crate::AlertKind::GitSettingsDamaged,
                message: crate::git_settings::damaged_text(&file),
            });
        }
        loaded.settings
    }

    pub(crate) async fn git_status(
        &self,
        session_id: &str,
        repo: Option<&str>,
    ) -> Result<GitResult, CoreError> {
        let crate::git_discovery::DiscoveredRepos {
            places: repos,
            unavailable,
        } = self.git_repos(session_id)?;
        let selected = repo.map(str::to_owned).or_else(|| {
            crate::git_discovery::default_root(repos.iter().map(|(r, _)| r.root.as_str()))
        });
        let place = match repos
            .iter()
            .find(|(r, _)| Some(&r.root) == selected.as_ref())
        {
            Some((_, place)) => place.clone(),
            None if repo.is_some() => {
                return Err(CoreError::new(
                    ErrorCode::NotFound,
                    "the selected repository was not found in this chat's file changes",
                ));
            }
            None => {
                return Ok(GitResult::Status {
                    status: GitStatusView {
                        session_id: session_id.to_owned(),
                        repos: Vec::new(),
                        repo: None,
                        available: false,
                        reason: Some(unavailable.map_or_else(
                            || {
                                "this chat's recorded file changes have no git repository"
                                    .to_owned()
                            },
                            |error| error.message,
                        )),
                        location: None,
                        state: None,
                        uncommitted: None,
                        to_push: None,
                        blocker: None,
                        running: false,
                        pr: None,
                    },
                });
            }
        };
        let p = place.clone();
        let (state, listed, to_push) = blocking(move || {
            let state = state::read_state(&p.root, &p.git_dir, p.base.as_deref());
            let listed = commit::list(&p.root);
            let to_push = state.as_ref().ok().and_then(|state| {
                vw_git::push::plan(&p.root, state, None)
                    .ok()
                    .map(|plan| plan.commits)
            });
            (state, listed, to_push)
        })
        .await?;
        let state = state.map_err(git_error)?;
        let pr = self
            .shared
            .git
            .card(session_id, &place.root)
            .card
            .filter(|card| Some(card.head.as_str()) == state.branch());
        let (uncommitted, mut blocker) = match listed {
            Ok(files) => (Some(u32::try_from(files.len()).unwrap_or(u32::MAX)), None),
            Err(GitError::Blocked(why)) => (None, Some(why)),
            Err(other) => return Err(git_error(other)),
        };
        if blocker.is_none() {
            blocker = state::blocker(&state);
        }
        Ok(GitResult::Status {
            status: GitStatusView {
                session_id: session_id.to_owned(),
                repos: repos.into_iter().map(|(r, _)| r).collect(),
                repo: selected,
                available: true,
                reason: None,
                location: Some(place.location),
                state: Some(state),
                uncommitted,
                to_push,
                blocker,
                running: place.running,
                pr,
            },
        })
    }

    /// The session's folder as Vibe recorded it (`None` before it has one).
    fn session_folder(&self, session_id: &str) -> Option<std::path::PathBuf> {
        let view = self.shared.store.view(session_id)?;
        facts(&view.state).cwd.clone()
    }

    async fn git_prepare(
        &self,
        session_id: &str,
        repo: Option<&str>,
    ) -> Result<GitResult, CoreError> {
        let (_, place) = self.git_selected_place(session_id, repo)?;
        let settings = self.git_settings(&place.main_root);
        let p = place.clone();
        let (state, listed, author, details, hooks, shared_config) = blocking(move || {
            (
                state::read_state(&p.root, &p.git_dir, None),
                commit::list(&p.root),
                commit::author(&p.root),
                identity::read(&p.root),
                vw_git::hooks::hooks(&p.root),
                identity::shares_config(&p.root).unwrap_or(false),
            )
        })
        .await?;
        let state = state.map_err(git_error)?;
        let mut blocker = state::blocker(&state);
        let files = match listed {
            Ok(files) => files,
            Err(GitError::Blocked(why)) => {
                blocker = Some(why);
                Vec::new()
            }
            Err(other) => return Err(git_error(other)),
        };
        if place.running && blocker.is_none() {
            blocker = Some(
                "Vibe is still working in this chat. Commit when the turn has finished.".to_owned(),
            );
        }
        let (author, author_problem) = match author {
            Ok(a) => (Some(a), None),
            Err(e) => (None, Some(e.to_string())),
        };
        let (author_name, author_email) = details.map_err(git_error)?;
        let author_problem = if author_name.is_none() || author_email.is_none() {
            Some(if shared_config {
                "Enter your name and email.".to_owned()
            } else {
                "Enter your name and email. They are saved for this repository.".to_owned()
            })
        } else {
            author_problem
        };
        let (author_name, author_email) = if author_name.is_none() || author_email.is_none() {
            let shared = self.shared.clone();
            let saved = blocking(move || crate::git_identity::load(&shared.git)).await??;
            let present = |value: String| (!value.trim().is_empty()).then_some(value);
            (
                author_name.or_else(|| present(saved.identity.name)),
                author_email.or_else(|| present(saved.identity.email)),
            )
        } else {
            (author_name, author_email)
        };
        // A session folder inside a larger repository commits in that whole repository; say so.
        let enclosing = self.session_folder(session_id).is_some_and(|folder| {
            let real = |p: &std::path::Path| {
                p.canonicalize()
                    .ok()
                    .map(|r| crate::changes_facts::path_key(&r))
            };
            real(&folder) != real(&place.root)
        });
        let note = (place.location == GitLocation::Folder).then(|| {
            if enclosing {
                format!(
                    "This commits on your branch in the repository {}, which contains this chat's folder. The list \
                     is every change git sees in that whole repository, also outside this folder; untick what should \
                     not go in.",
                    crate::git_publish::folder_label(&place)
                )
            } else {
                "This commits on your branch in your own folder. The list is every change git sees there, also \
                 changes made outside this chat; untick what should not go in."
                    .to_owned()
            }
        });
        Ok(GitResult::CommitPlan {
            plan: CommitPlanView {
                session_id: session_id.to_owned(),
                location: place.location,
                branch: state.branch().unwrap_or("").to_owned(),
                head: state.commit.clone(),
                files,
                author,
                author_name,
                author_email,
                author_problem,
                hooks: hooks.map_err(git_error)?,
                run_hooks: settings.run_hooks,
                credit: settings.credit,
                instruction: settings.instruction.clone(),
                note,
                blocker,
            },
        })
    }

    async fn git_commit(
        &self,
        session_id: &str,
        repo: Option<&str>,
        input: CommitInput,
    ) -> Result<GitResult, CoreError> {
        let CommitInput {
            paths,
            message,
            expected,
            run_hooks,
            identity,
        } = input;
        let (selected, place) = self.git_selected_place(session_id, repo)?;
        if place.running {
            return Err(git_error(GitError::Blocked(
                "Vibe is still working in this chat. Commit when the turn has finished.".to_owned(),
            )));
        }
        let _one = self.shared.git.lock.lock().await;
        self.git_validate_place(session_id, &place)?;
        // What the review shows now: committed files whose content is still what was committed leave it.
        let before = self.review_blobs(session_id).await;
        let scratch = self.shared.git.folder("tmp")?;
        let p = place.clone();
        let wanted = paths.clone();
        let done = blocking(move || {
            let (name, email) = identity::read(&p.root)?;
            // A copy shares its repository's config: the entered author is used for this commit only there.
            let mut this_commit = None;
            if (name.is_none() || email.is_none())
                && let Some(identity) = identity
            {
                if identity::shares_config(&p.root)? {
                    identity::validate(&identity)?;
                    this_commit = Some(identity);
                } else {
                    identity::save(&p.root, &identity)?;
                }
            }
            commit::commit(
                &p.root,
                &p.git_dir,
                &wanted,
                &message,
                &expected,
                &scratch,
                run_hooks,
                this_commit.as_ref(),
            )
        })
        .await?
        .map_err(git_error)?;
        let review_paths = if selected == "." {
            paths.clone()
        } else {
            paths
                .iter()
                .map(|path| format!("{selected}/{path}"))
                .collect()
        };
        let kept = self
            .keep_committed(session_id, &review_paths, &before)
            .await;
        tracing::info!(
            session = session_id,
            files = paths.len(),
            kept,
            hooks = run_hooks,
            "git commit"
        );
        crate::changes::refresh_and_emit(&self.shared, session_id).await;
        Ok(GitResult::Committed {
            commit: done.id,
            output: done.output,
            kept,
        })
    }

    /// The review's files as `path -> blob` (empty when the review is not a git review).
    async fn review_blobs(&self, session_id: &str) -> HashMap<String, Option<String>> {
        let read = crate::changes_view::ChangesRequest::Read {
            session_id: session_id.to_owned(),
        };
        match self.changes(Origin::Ui, read).await {
            Ok(crate::changes_view::ChangesResult::View { view }) => {
                view.files.into_iter().map(|f| (f.path, f.blob)).collect()
            }
            _ => HashMap::new(),
        }
    }

    /// Keeps, in the review, each committed file whose blob is unchanged since before the commit.
    async fn keep_committed(
        &self,
        session_id: &str,
        paths: &[String],
        before: &HashMap<String, Option<String>>,
    ) -> u32 {
        let now = self.review_blobs(session_id).await;
        let mut kept = 0;
        for path in paths {
            let (Some(old), Some(new)) = (before.get(path), now.get(path)) else {
                continue;
            };
            if old != new {
                continue;
            }
            let keep = crate::changes_view::ChangesRequest::Keep {
                session_id: session_id.to_owned(),
                target: vw_changes::Target::File {
                    path: path.clone(),
                    blob: new.clone(),
                },
                review_id: None,
            };
            if self.changes(Origin::Ui, keep).await.is_ok() {
                kept += 1;
            }
        }
        kept
    }
}
