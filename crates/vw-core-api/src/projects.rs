//! The `projects` command: the user's project groups (named projects, an optional main folder, the
//! user's order, the session -> project map). The store and the rules are in vw-projects; filing and the sweep in
//! `projects_filing`.
//!
//! Depends on: vw-projects, `projects_filing` (store access, sweep), `projects_view` (wire types), vw-gate (picked
//! folders). Called by: `dispatch` (`Command::Projects`), Host (saved-main-folder reveal admission).
//! Invariants:
//! - Both clients act alike (the Debug API controls the app as the user; no native dialog, no
//!   redaction for project requests). The hook inventory is exclusive to the window. The origin is still logged
//!   with every failure by `Core::execute`.
//! - A main folder must be a folder a known session works in, a project's main folder already, or one the user
//!   picked in the native dialog, for BOTH origins. The Debug API gets no wider rule: a `ui/projects` request's
//!   window commands run as the window's, and a folder it names becomes usable through the Debug API's `pickFolder`
//!   (the request's grant, `vw-host` `ui_grants`), so the rule stays one for both; a main folder reaches the
//!   page server.
//! - A selected main folder and its resolved path must both pass admission before the real path is saved.
//! - A saved alias can migrate only when its real path is admitted in its own right.
//! - `delete` never deletes a session: its members move to "not in a project".

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use serde_json::json;
use vw_platform::sync::LockRecover;
use vw_projects::{MAX_MOVE, Project, ProjectStore};

use crate::command::{CommandResult, Origin};
use crate::core::{Core, Shared};
use crate::error::{CoreError, ErrorCode};
use crate::projects_filing::{sweep, sweep_once, update};
use crate::projects_view::{ProjectView, ProjectsRequest, ProjectsResult};

fn view(project: &Project, sessions: usize) -> ProjectView {
    ProjectView {
        id: project.id.clone(),
        name: project.name.clone(),
        main_folder: project.main_folder.clone(),
        folder_name: project
            .main_folder
            .as_deref()
            .map(vw_projects::folder_label),
        auto: project.auto,
        sessions: u32::try_from(sessions).unwrap_or(u32::MAX),
    }
}

fn list(shared: &Shared) -> ProjectsResult {
    let swept = shared.projects.swept.load(Ordering::Relaxed);
    shared.projects.store.read(|s| {
        // Counts follow the chats that really exist; an automatic project whose chats are all gone is not listed.
        let projects = s
            .projects()
            .iter()
            .filter(|p| s.listed(p))
            .map(|p| view(p, s.live_member_count(&p.id)))
            .collect();
        ProjectsResult::List {
            projects,
            members: s.members().clone(),
            swept,
        }
    })
}

fn not_found(id: &str) -> CoreError {
    CoreError::new(
        ErrorCode::NotFound,
        format!("there is no project with the id {id:.40}"),
    )
}

/// Refuses a main folder the origin may not name (see the module invariants).
fn check_folder(shared: &Shared, folder: &str) -> Result<(), CoreError> {
    let path = Path::new(folder);
    if !path.is_absolute() {
        return Err(CoreError::new(
            ErrorCode::InvalidParams,
            "the main folder must be an absolute path",
        ));
    }
    let known = shared.projects.store.read(|s| {
        s.projects()
            .iter()
            .any(|p| p.main_folder.as_deref() == Some(folder))
    }) || shared.gate.is_picked_folder(path)
        || shared.names.is_session_folder(&shared.store, folder);
    if known {
        Ok(())
    } else {
        Err(CoreError::new(
            ErrorCode::Denied,
            "a main folder must be a folder a chat works in, or one chosen with Choose folder",
        ))
    }
}

/// A direct directory spelling the project store can keep without altering it.
pub(crate) fn real_folder(folder: &str) -> Option<String> {
    let path = Path::new(folder);
    if !path.is_absolute() {
        return None;
    }
    let real = vw_platform::canonical_plain(path).ok()?;
    if !real.is_dir() {
        return None;
    }
    let saved = vw_projects::normalize_folder(real.to_str()?);
    (real.as_path() == Path::new(&saved)).then_some(saved)
}

fn resolve_folder(shared: &Shared, folder: &str) -> Result<String, CoreError> {
    check_folder(shared, folder)?;
    let real = real_folder(folder).ok_or_else(|| {
        crate::project_instructions::refuse(
            "folderUnavailable",
            "the project's saved main folder is unavailable or linked",
        )
    })?;
    if real != folder {
        check_folder(shared, &real)?;
    }
    Ok(real)
}

#[derive(Clone)]
struct LinkedMainFolder {
    id: String,
    saved: String,
    real: String,
}

/// The aliases found when the project store was loaded.
#[derive(Default)]
pub(crate) struct LinkedMainFolders(Mutex<Vec<LinkedMainFolder>>);

impl LinkedMainFolders {
    fn load(&self, store: &ProjectStore) {
        let linked = store.read(|state| {
            state
                .projects()
                .iter()
                .filter_map(|project| {
                    let saved = project.main_folder.as_ref()?;
                    let real = real_folder(saved)?;
                    (real != *saved).then(|| LinkedMainFolder {
                        id: project.id.clone(),
                        saved: saved.clone(),
                        real,
                    })
                })
                .collect()
        });
        *self.0.lock_or_recover() = linked;
    }

    pub(crate) fn migrate(&self, shared: &Shared) {
        let linked = self.0.lock_or_recover().clone();
        let admitted: Vec<_> = linked
            .into_iter()
            .filter(|folder| {
                check_folder(shared, &folder.real).is_ok()
                    && resolve_folder(shared, &folder.saved).as_ref().ok() == Some(&folder.real)
            })
            .collect();
        if admitted.is_empty() {
            return;
        }

        let result = shared.projects.store.update(|state| {
            for folder in &admitted {
                let current = state
                    .project(&folder.id)
                    .and_then(|project| project.main_folder.as_ref());
                if current == Some(&folder.saved) {
                    state.set_main_folder(&folder.id, Some(&folder.real))?;
                }
            }
            Ok(())
        });
        match result {
            Ok(((), changed)) => {
                let migrated: BTreeSet<_> =
                    admitted.iter().map(|folder| folder.id.as_str()).collect();
                self.0
                    .lock_or_recover()
                    .retain(|folder| !migrated.contains(folder.id.as_str()));
                if changed {
                    shared.emit(crate::CoreEvent::ProjectsChanged {});
                }
            }
            Err(error) => tracing::warn!(%error, "projects: saved folders could not be updated"),
        }
    }
}

/// Captures linked paths in the saved projects and migrates those already admitted.
pub(crate) async fn load_linked_folders(shared: &Arc<Shared>) {
    if shared.projects.store.was_fresh() {
        return;
    }
    let shared = shared.clone();
    if let Err(error) = tokio::task::spawn_blocking(move || {
        let linked = &shared.projects.linked_folders;
        linked.load(&shared.projects.store);
        linked.migrate(&shared);
    })
    .await
    {
        tracing::warn!(%error, "projects: saved folders could not be checked");
    }
}

/// Retries previously loaded aliases when an accepted chat may admit a real folder.
pub(crate) async fn retry_linked_folders(shared: &Arc<Shared>) {
    if shared
        .projects
        .linked_folders
        .0
        .lock_or_recover()
        .is_empty()
    {
        return;
    }
    let shared = shared.clone();
    if let Err(error) =
        tokio::task::spawn_blocking(move || shared.projects.linked_folders.migrate(&shared)).await
    {
        tracing::warn!(%error, "projects: saved folders could not be checked");
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl Core {
    /// `start`: the same gated `session/start` as `startSession`, inside the filing hint of `project`.
    async fn start_in_project(
        &self,
        origin: Origin,
        project: String,
        agent_config: serde_json::Value,
    ) -> Result<CommandResult, CoreError> {
        if self
            .shared
            .projects
            .store
            .read(|s| s.project(&project).is_none())
        {
            return Err(not_found(&project));
        }
        // only `worktrees start` sets `agentConfig.worktree` (the same rule as `startSession`).
        if agent_config.get("worktree").is_some_and(|w| !w.is_null()) {
            return Err(CoreError::new(
                ErrorCode::InvalidParams,
                "agentConfig.worktree is set by Vibe Work only: start a copy with the worktrees command",
            ));
        }
        // Boxed: the session call's future would otherwise be inlined into every command's future.
        Box::pin(crate::projects_filing::with_hint(
            Some(vw_projects::Hint::Project(project)),
            self.session_call(
                origin,
                "session/start",
                json!({"agentConfig": agent_config}),
            ),
        ))
        .await
    }

    /// Executes one project request for `origin`.
    pub(crate) async fn projects(
        &self,
        origin: Origin,
        request: ProjectsRequest,
    ) -> Result<CommandResult, CoreError> {
        let shared = &self.shared;
        if let ProjectsRequest::Move { session_ids, .. } = &request
            && (session_ids.is_empty() || session_ids.len() > MAX_MOVE)
        {
            return Err(CoreError::new(
                ErrorCode::InvalidParams,
                format!("move 1 to {MAX_MOVE} chats"),
            ));
        }
        let now = vw_projects::now_ms();
        let result = match request {
            ProjectsRequest::Start {
                project_id,
                agent_config,
            } => {
                return self
                    .start_in_project(origin, project_id, agent_config)
                    .await;
            }
            ProjectsRequest::ListHooks {
                project_id,
                expected_folder,
                trusted,
            } => {
                self.list_project_hooks(origin, &project_id, &expected_folder, trusted)
                    .await?
            }
            ProjectsRequest::List {} => {
                sweep_once(shared);
                list(shared)
            }
            ProjectsRequest::Refresh {} => {
                sweep(shared).await?;
                list(shared)
            }
            ProjectsRequest::Create { name, main_folder } => {
                let main_folder = main_folder
                    .as_deref()
                    .map(|folder| resolve_folder(shared, folder))
                    .transpose()?;
                let project = update(shared, move |s| {
                    s.create(&name, main_folder.as_deref(), now)
                })
                .await?;
                ProjectsResult::Created {
                    project: view(&project, 0),
                }
            }
            ProjectsRequest::Rename { project_id, name } => {
                update(shared, move |s| s.rename(&project_id, &name)).await?;
                ProjectsResult::Done {}
            }
            ProjectsRequest::Delete { project_id } => {
                let moved = update(shared, move |s| s.delete(&project_id)).await?;
                ProjectsResult::Moved {
                    moved: count(moved),
                }
            }
            ProjectsRequest::Move {
                session_ids,
                project_id,
            } => {
                // A session Vibe Work has loaded counts as known even before its first listing.
                let loaded: std::collections::BTreeSet<String> = session_ids
                    .iter()
                    .filter(|id| shared.store.view(id).is_some())
                    .cloned()
                    .collect();
                let moved = update(shared, move |s| {
                    s.move_sessions(&session_ids, project_id.as_deref(), |id| {
                        loaded.contains(id)
                    })
                })
                .await?;
                ProjectsResult::Moved {
                    moved: count(moved),
                }
            }
            ProjectsRequest::Place { project_id, before } => {
                update(shared, move |s| s.place(&project_id, before.as_deref())).await?;
                ProjectsResult::Done {}
            }
            ProjectsRequest::SetFolder { project_id, folder } => {
                let folder = folder
                    .as_deref()
                    .map(|folder| resolve_folder(shared, folder))
                    .transpose()?;
                update(shared, move |s| {
                    s.set_main_folder(&project_id, folder.as_deref())
                })
                .await?;
                ProjectsResult::Done {}
            }
        };
        Ok(CommandResult::Projects { result })
    }
}

#[cfg(test)]
#[path = "projects_linked_tests.rs"]
mod linked_folder_tests;
