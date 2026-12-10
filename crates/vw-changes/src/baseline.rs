//! A session's review baseline: a tree object of the working tree when the session started,
//! kept as an index file and a tree id in our app data.
//!
//! Depends on: `git`, `objects`, `statcache`, `repo`, `store`, `worktree`, `error`. Called by: `diff`,
//! `review`, vw-core-api.
//! Invariants:
//! - Taking, loading and moving a baseline writes only our files and objects in the repository; no
//!   ref, no index, no HEAD, no stash, no config. The working tree is read by us, never by git
//!   (`worktree::scan`), so no repository filter or hook runs.
//! - Every blob the baseline needs that `HEAD` does not reach is copied into `blobs/`, so after a
//!   `git gc --prune=now` [`Baseline::ensure_objects`] can write them back and rebuild the exact same tree.
//!   If even that fails (history rewritten and pruned), the baseline is reported lost, never guessed.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use vw_platform::sync::LockRecover;

use crate::error::ChangesError;
use crate::git::{Call, Index};
use crate::ignoresnap::IgnoreSnapshot;
use crate::objects::write_tree;
use crate::objects::{Entries, read_index, write_index};
use crate::repo::{Repo, head_tree};
use crate::statcache::StatCache;
use crate::store::{BaselineState, CheckoutIdentity, STATE_VERSION, SessionDir, now_ms};
use crate::worktree::{self, LargeFile, Scan};

// Separating the metadata result keeps the unavailable-time path testable without simulating a filesystem.
pub(crate) fn creation_time_ns(
    path: &Path,
    created: std::io::Result<std::time::SystemTime>,
) -> Result<u64, ChangesError> {
    created
        .map_err(|error| ChangesError::io("identify", path, error))?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_nanos()).ok())
        .ok_or_else(|| ChangesError::Refused("the checkout's creation time is unusable".into()))
}

fn checkout_identity(repo: &Repo) -> Result<CheckoutIdentity, ChangesError> {
    fn directory_id(path: &Path) -> Result<(u64, u64), ChangesError> {
        #[cfg(windows)]
        let file = vw_platform::final_path::open_metadata(path);
        #[cfg(unix)]
        let file = {
            use std::os::unix::fs::OpenOptionsExt;

            let named = std::fs::symlink_metadata(path)
                .map_err(|error| ChangesError::io("identify", path, error))?;
            if !named.is_dir() && !named.file_type().is_symlink() {
                return Err(ChangesError::Refused(
                    "the checkout directory is not a folder".into(),
                ));
            }
            let target = std::fs::metadata(path)
                .map_err(|error| ChangesError::io("identify", path, error))?;
            if !target.is_dir() {
                return Err(ChangesError::Refused(
                    "the checkout directory is not a folder".into(),
                ));
            }
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)
        };
        #[cfg(not(any(unix, windows)))]
        let file = Err(std::io::ErrorKind::Unsupported.into());
        let file = file.map_err(|error| ChangesError::io("open", path, error))?;
        #[cfg(unix)]
        if !file
            .metadata()
            .map_err(|error| ChangesError::io("identify", path, error))?
            .is_dir()
        {
            return Err(ChangesError::Refused(
                "the checkout directory is not a folder".into(),
            ));
        }
        vw_platform::final_path::identity(&file)
            .map(|(id, _)| id.components())
            .map_err(|error| ChangesError::io("identify", path, error))
    }
    fn created_ns(path: &Path) -> Result<u64, ChangesError> {
        creation_time_ns(
            path,
            std::fs::metadata(path).and_then(|meta| meta.created()),
        )
    }
    let git_dir = std::fs::canonicalize(&repo.git_dir)
        .map_err(|error| ChangesError::io("identify", &repo.git_dir, error))?;
    let common_file = git_dir.join("commondir");
    let common_dir = match crate::read_fixed::regular(&common_file)
        .and_then(|bytes| String::from_utf8(bytes).map_err(std::io::Error::other))
    {
        Ok(path) => git_dir.join(path.trim_end_matches(['\r', '\n'])),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => git_dir.clone(),
        Err(error) => return Err(ChangesError::io("read", &common_file, error)),
    };
    let objects = common_dir.join("objects");
    Ok(CheckoutIdentity {
        created_ns: Some([
            created_ns(&repo.root)?,
            created_ns(&git_dir)?,
            created_ns(&objects)?,
        ]),
        root_id: directory_id(&repo.root)?,
        git_dir_id: directory_id(&git_dir)?,
        objects_id: directory_id(&common_dir.join("objects"))?,
        git_dir,
    })
}

/// How often a refresh ignores the stat cache and reads every file (review integrity: a cache fooled in a
/// way we did not foresee is corrected within this time).
pub const FULL_PASS: std::time::Duration = std::time::Duration::from_secs(60);

/// The result of opening a session's stored baseline.
#[derive(Debug)]
pub enum Loaded {
    /// No baseline was ever taken for this session.
    None,
    /// The intact baseline.
    Ready(Box<Baseline>),
    /// A baseline was taken but cannot be trusted any more (why, for the user). Show changes against the
    /// last commit and take a new baseline only when the user asks ([`diff_against_head`]).
    Lost(String),
}

/// The changes of the working tree against `HEAD`, for a session whose baseline was lost. Builds a separate
/// baseline from `HEAD` in `dir/against-head/` (the session's own baseline files are not touched) and
/// returns it with its first diff; refresh it again with [`crate::refresh`].
///
/// # Errors
/// git and filesystem failures.
pub fn against_head(repo: Repo, dir: &SessionDir) -> Result<Baseline, ChangesError> {
    Baseline::from_head(repo, dir.child("against-head")?)
}

/// [`against_head`] and its diff, in one call.
///
/// # Errors
/// git and filesystem failures.
pub fn diff_against_head(repo: Repo, dir: &SessionDir) -> Result<crate::Diff, ChangesError> {
    crate::refresh(&against_head(repo, dir)?)
}

/// A session's baseline.
#[derive(Debug)]
pub struct Baseline {
    repo: Repo,
    dir: SessionDir,
    state: BaselineState,
    /// Identity of the root opened for this review, including older saved states.
    root_identity: (u64, u64),
    /// The checkout this review was opened for (root, git folder, object folder, creation times); compared
    /// again before every scan, keep and revert so a repository re-created in place turns the review Lost.
    identity: CheckoutIdentity,
    /// Untracked files left out for their size when the baseline was taken.
    large: Vec<LargeFile>,
    /// The baseline as index entries (what `base.idx` holds).
    entries: Entries,
    /// The working tree's stat cache (`stat.json`).
    cache: Mutex<StatCache>,
    /// When every file was last read and hashed regardless of the cache.
    last_full: Mutex<std::time::Instant>,
}

impl Baseline {
    /// Takes a new baseline of the working tree now (replaces any earlier one of this session).
    ///
    /// # Errors
    /// git or filesystem failures; nothing of the old baseline is kept on failure.
    pub fn take(repo: Repo, dir: SessionDir) -> Result<Self, ChangesError> {
        Self::build(repo, dir, true)
    }

    /// A baseline equal to `HEAD`'s tree (a fresh Vibe worktree is a clean checkout; its working tree may
    /// already hold the agent's first edits when we notice the folder change).
    ///
    /// # Errors
    /// git or filesystem failures.
    pub fn from_head(repo: Repo, dir: SessionDir) -> Result<Self, ChangesError> {
        Self::build(repo, dir, false)
    }

    fn build(mut repo: Repo, dir: SessionDir, with_worktree: bool) -> Result<Self, ChangesError> {
        let identity = checkout_identity(&repo)?;
        let _ = crate::hold_recovery::recover_notes(&repo.root, identity.root_id, &dir);
        let base = dir.base_index();
        let current = dir.current_index();
        for stale in [&base, &current, &dir.path().join("stat.json")] {
            remove_if_present(stale)?;
        }
        let head = head_tree(&repo, &base)?;
        seed(&repo, &base, head.as_deref())?;
        let seeded = read_index(&repo, &base)?;
        let mut cache = StatCache::default();
        let (entries, large) = if with_worktree {
            let scan = worktree::scan(
                &repo,
                &seeded,
                &base,
                &mut cache,
                false,
                worktree::IgnoreEvidence {
                    rules: None,
                    ignored_at_start: None,
                },
                worktree::Compare::Bytes,
            )?;
            write_index(&repo, &base, &scan.entries)?;
            if scan.tracked_only {
                repo.tracked_only = true;
            }
            (scan.entries, scan.large)
        } else {
            (seeded, Vec::new())
        };
        let tree = write_tree(&repo, &base)?;
        let now = now_ms();
        if checkout_identity(&repo)? != identity {
            return Err(ChangesError::Refused(
                "the checkout changed while starting the review".into(),
            ));
        }
        let root_identity = identity.root_id;
        let opened_identity = identity.clone();
        let state = BaselineState {
            version: STATE_VERSION,
            repo_root: repo.root.clone(),
            scope: repo.scope.clone(),
            checkout_identity: Some(identity),
            tracked_only: repo.tracked_only,
            tree,
            taken_at_ms: now,
            updated_at_ms: now,
        };
        IgnoreSnapshot::take(&repo, &dir, &entries)?;
        crate::ignored_start::take(&repo, &dir, &base)?;
        let baseline = Self {
            repo,
            dir,
            state,
            root_identity,
            identity: opened_identity,
            large,
            entries,
            cache: Mutex::new(cache),
            last_full: Mutex::new(std::time::Instant::now()),
        };
        baseline.save_blobs()?;
        std::fs::copy(&base, &current).map_err(|e| ChangesError::io("copy", &base, e))?;
        baseline.persist()?;
        Ok(baseline)
    }

    /// The stored baseline of this session, when there is one and it is intact (see [`Baseline::open`]).
    #[must_use]
    pub fn load(repo: Repo, dir: SessionDir) -> Option<Self> {
        match Self::open(repo, dir) {
            Loaded::Ready(baseline) => Some(*baseline),
            Loaded::None | Loaded::Lost(_) => None,
        }
    }

    /// Opens the stored baseline. Never fails open (integrity check): a stored baseline that is
    /// unreadable, for another repository or scope, or whose index no longer builds the recorded tree (an
    /// edited `base.idx` or `state.json`, objects that cannot be repaired) is `Lost`, never `None`, so the
    /// caller cannot take a new baseline without the user asking for it.
    #[must_use]
    pub fn open(repo: Repo, dir: SessionDir) -> Loaded {
        Self::open_with_recovery(repo, dir, true)
    }

    /// Opens a previously reviewed baseline without moving any Revert recovery entries.
    #[must_use]
    pub fn open_for_confirmation(repo: Repo, dir: SessionDir) -> Loaded {
        Self::open_with_recovery(repo, dir, false)
    }

    fn open_with_recovery(mut repo: Repo, dir: SessionDir, recover: bool) -> Loaded {
        if !dir.has_state() {
            return Loaded::None;
        }
        let Some(state) = dir.read_state() else {
            return Loaded::Lost("the stored starting point cannot be read".into());
        };
        if state.repo_root != repo.root || state.scope != repo.scope {
            return Loaded::Lost("the stored starting point belongs to another folder".into());
        }
        let Ok(identity) = checkout_identity(&repo) else {
            return Loaded::Lost("the checkout could not be identified".into());
        };
        if state
            .checkout_identity
            .as_ref()
            .is_some_and(|expected| !expected.is_same_checkout(&identity))
        {
            return Loaded::Lost("the checkout changed since this review started".into());
        }
        if recover {
            let _ = crate::hold_recovery::recover_notes(&repo.root, identity.root_id, &dir);
        }
        let entries = match read_index(&repo, &dir.base_index()) {
            Ok(entries) => entries,
            Err(error) => {
                return Loaded::Lost(format!("the stored starting point is damaged ({error})"));
            }
        };
        // `large.json` is written with the first baseline, so a state without a readable one is damaged:
        // an empty list would let a pre-chat large file be deleted (fail closed).
        let large = match std::fs::read(dir.path().join("large.json")) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(list) => list,
                Err(error) => {
                    return Loaded::Lost(format!("the list of large files is damaged ({error})"));
                }
            },
            Err(error) => {
                return Loaded::Lost(format!("the list of large files cannot be read ({error})"));
            }
        };
        // What the review covers was decided at baseline; a later `status.showUntrackedFiles=no` written
        // by the agent into `.git/config` must not hide new files.
        repo.tracked_only = state.tracked_only;
        let cache = StatCache::load(&dir.path().join("stat.json"));
        let baseline = Self {
            repo,
            dir,
            state,
            root_identity: identity.root_id,
            identity,
            large,
            entries,
            cache: Mutex::new(cache),
            last_full: Mutex::new(std::time::Instant::now()),
        };
        if let Err(error) = baseline.ensure_objects() {
            return Loaded::Lost(error.to_string());
        }
        match write_tree(&baseline.repo, &baseline.dir.base_index()) {
            Ok(tree) if tree == baseline.state.tree => {}
            Ok(_) => {
                return Loaded::Lost(
                    "the stored starting point was changed after it was taken".into(),
                );
            }
            Err(error) => {
                return Loaded::Lost(format!("the stored starting point is damaged ({error})"));
            }
        }
        // Missing or damaged saved rules are never reconstructed from today's repository: their
        // original contents cannot be inferred. Refresh will show the uncertainty and keep new files.
        Loaded::Ready(Box::new(baseline))
    }

    /// The repository.
    #[must_use]
    pub fn repo(&self) -> &Repo {
        &self.repo
    }

    /// The session's data folder.
    #[must_use]
    pub fn dir(&self) -> &SessionDir {
        &self.dir
    }

    /// Proves the checkout is still the one this review was opened for: same root, git folder, object
    /// folder and creation times.
    ///
    /// # Errors
    /// `BaselineLost` when any part changed or cannot be identified now.
    pub(crate) fn verify_checkout(&self) -> Result<(), ChangesError> {
        match checkout_identity(&self.repo) {
            Ok(now) if now == self.identity => Ok(()),
            Ok(_) => Err(ChangesError::BaselineLost(
                "the checkout changed since this review started".into(),
            )),
            Err(error) => Err(ChangesError::BaselineLost(format!(
                "the checkout could not be identified ({error})"
            ))),
        }
    }

    pub(crate) fn root_identity(&self) -> (u64, u64) {
        self.root_identity
    }

    pub(crate) fn opened_identity(&self) -> &CheckoutIdentity {
        &self.identity
    }

    /// The persisted facts (tree id, times).
    #[must_use]
    pub fn state(&self) -> &BaselineState {
        &self.state
    }

    /// Untracked files that were too large to record when the baseline was taken.
    #[must_use]
    pub fn large(&self) -> &[LargeFile] {
        &self.large
    }

    /// The baseline's index entries.
    pub(crate) fn entries(&self) -> Entries {
        self.entries.clone()
    }

    /// Reads the working tree against `base` (the stat cache is updated and saved). With `trust` false, or
    /// when the last full pass is older than [`FULL_PASS`], every file is read and hashed again.
    pub(crate) fn scan(&self, base: &Entries, trust: bool) -> Result<Scan, ChangesError> {
        self.verify_checkout()?;
        let full = {
            let mut last = self.last_full.lock_or_recover();
            let due = !trust || last.elapsed() >= FULL_PASS;
            if due {
                *last = std::time::Instant::now();
            }
            due
        };
        let mut cache = self.cache.lock_or_recover();
        let rules = IgnoreSnapshot::load(&self.dir);
        let record = crate::ignored_start::load(&self.dir);
        let start = match &record {
            crate::ignored_start::Record::Present(start) => Some(start),
            _ => None,
        };
        let mut scan = worktree::scan(
            &self.repo,
            base,
            &self.dir.base_index(),
            &mut cache,
            !full,
            worktree::IgnoreEvidence {
                rules: rules.as_ref(),
                ignored_at_start: start,
            },
            worktree::Compare::AsGit,
        )?;
        if rules.is_none() {
            scan.unsafe_new = true;
            scan.notes.push("The ignore rules from the start of the chat could not be checked, and Revert keeps files that look new.".into());
        }
        cache.save(&self.dir.path().join("stat.json"));
        Ok(scan)
    }

    /// Drops the stat cache (after a forced gc its ids may name pruned blobs): every file is stored again.
    pub(crate) fn forget_stat_cache(&self) {
        let mut cache = self.cache.lock_or_recover();
        *cache = StatCache::default();
        let _ = std::fs::remove_file(self.dir.path().join("stat.json"));
    }

    /// Replaces the list of large untracked files the baseline accepts as they are (a keep of such a
    /// file); persisted by the next [`Baseline::commit_index`].
    pub fn set_large(&mut self, large: Vec<crate::worktree::LargeFile>) {
        self.large = large;
    }

    /// Moves the baseline to the tree now in `base.idx` (after a keep), saving the blobs it needs.
    ///
    /// # Errors
    /// git or filesystem failures.
    pub fn commit_index(&mut self) -> Result<(), ChangesError> {
        self.state.tree = write_tree(&self.repo, &self.dir.base_index())?;
        self.entries = read_index(&self.repo, &self.dir.base_index())?;
        self.state.updated_at_ms = now_ms();
        self.save_blobs()?;
        self.persist()
    }

    /// Makes sure the baseline tree exists in the repository; after a forced gc writes the saved blobs back
    /// and rebuilds the tree from `base.idx`. Returns true when it had to repair.
    ///
    /// # Errors
    /// `BaselineLost` when the rebuilt tree differs or cannot be written (blobs `HEAD` reached are gone too).
    pub fn ensure_objects(&self) -> Result<bool, ChangesError> {
        self.verify_checkout()?;
        if self.has_object(&self.state.tree)? {
            return Ok(false);
        }
        let mut list = Vec::new();
        let entries = std::fs::read_dir(self.dir.blobs())
            .map_err(|e| ChangesError::io("read", self.dir.blobs(), e))?;
        for entry in entries.flatten() {
            list.extend_from_slice(entry.path().to_string_lossy().as_bytes());
            list.push(b'\n');
        }
        if !list.is_empty() {
            crate::objects::object_writer(&self.repo, &self.dir.base_index())?
                .args(["hash-object", "-w", "--no-filters", "--stdin-paths"])
                .stdin(&list)
                .run()?;
        }
        let rebuilt = write_tree(&self.repo, &self.dir.base_index())
            .map_err(|e| ChangesError::BaselineLost(e.to_string()))?;
        if rebuilt != self.state.tree {
            return Err(ChangesError::BaselineLost(format!(
                "rebuilt tree {rebuilt} differs from {}",
                self.state.tree
            )));
        }
        Ok(true)
    }

    fn has_object(&self, id: &str) -> Result<bool, ChangesError> {
        Ok(
            Call::new(&self.repo.root, Index::Ours(&self.dir.base_index()))
                .args(["cat-file", "-e", id])
                .output()?
                .ok(),
        )
    }

    fn persist(&self) -> Result<(), ChangesError> {
        let path = self.dir.path().join("large.json");
        let bytes = serde_json::to_vec(&self.large)
            .map_err(|e| ChangesError::Parse(format!("large.json: {e}")))?;
        vw_platform::atomic_file::replace_file(
            &path,
            &bytes,
            vw_platform::atomic_file::MetadataPolicy::NewFile,
        )
        .map_err(|e| ChangesError::io("replace", &path, e))?;
        self.dir.write_state(&self.state)
    }

    /// Copies every baseline blob `HEAD` does not reach into `blobs/` and drops copies no longer needed.
    fn save_blobs(&self) -> Result<(), ChangesError> {
        let base = self.dir.base_index();
        let needed = blobs_outside_head(&self.repo, &base)?;
        let folder = self.dir.blobs();
        let have: HashSet<String> = std::fs::read_dir(&folder)
            .map_err(|e| ChangesError::io("read", &folder, e))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let missing: Vec<&String> = needed.iter().filter(|id| !have.contains(*id)).collect();
        if !missing.is_empty() {
            let mut request = Vec::new();
            for id in &missing {
                request.extend_from_slice(id.as_bytes());
                request.push(b'\n');
            }
            let out = Call::new(&self.repo.root, Index::Ours(&base))
                .args(["cat-file", "--batch"])
                .stdin(&request)
                .run()?;
            for (id, bytes) in crate::objects::parse_batch(&out)? {
                let path = folder.join(&id);
                std::fs::write(&path, bytes).map_err(|e| ChangesError::io("save", &path, e))?;
            }
        }
        for stale in have.difference(&needed) {
            let _ = std::fs::remove_file(folder.join(stale));
        }
        Ok(())
    }
}

fn remove_if_present(path: &Path) -> Result<(), ChangesError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(ChangesError::io("remove", path, e)),
    }
}

/// Fills `index` with `HEAD`'s tree, or empties it on an unborn branch.
fn seed(repo: &Repo, index: &Path, head: Option<&str>) -> Result<(), ChangesError> {
    let call = Call::new(&repo.root, Index::Ours(index));
    match head {
        Some(tree) => call.args(["read-tree", tree]).run()?,
        None => call.args(["read-tree", "--empty"]).run()?,
    };
    Ok(())
}

/// Blob ids in `index` that differ from `HEAD` (all of them on an unborn branch); gitlinks excluded.
fn blobs_outside_head(repo: &Repo, index: &Path) -> Result<HashSet<String>, ChangesError> {
    let Some(head) = head_tree(repo, index)? else {
        return all_blobs(repo, index);
    };
    let out = Call::new(&repo.root, Index::Ours(index))
        .args([
            "diff-index",
            "--cached",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            &head,
        ])
        .run()?;
    let mut needed = HashSet::new();
    // Records: ":<mode a> <mode b> <id a> <id b> <status>\0<path>\0".
    let mut fields = out.split(|b| *b == 0);
    while let Some(meta) = fields.next() {
        if meta.is_empty() {
            continue;
        }
        let _path = fields.next();
        let text = String::from_utf8_lossy(meta);
        let parts: Vec<&str> = text.trim_start_matches(':').split(' ').collect();
        if parts.len() < 5 {
            return Err(ChangesError::Parse(format!("diff-index record {text:?}")));
        }
        let (mode, id) = (parts[1], parts[3]);
        if mode != "000000" && mode != "160000" && id.bytes().any(|b| b != b'0') {
            needed.insert(id.to_owned());
        }
    }
    Ok(needed)
}

/// Every blob id in `index` (an unborn branch: nothing is reachable), gitlinks excluded.
fn all_blobs(repo: &Repo, index: &Path) -> Result<HashSet<String>, ChangesError> {
    let out = Call::new(&repo.root, Index::Ours(index))
        .args(["ls-files", "--stage", "-z"])
        .run()?;
    // Records: "<mode> <id> <stage>\t<path>\0".
    Ok(out
        .split(|b| *b == 0)
        .filter_map(|record| {
            let text = String::from_utf8_lossy(record);
            let meta = text.split('\t').next()?.to_owned();
            let mut parts = meta.split(' ');
            let mode = parts.next()?;
            let id = parts.next()?;
            (mode != "160000").then(|| id.to_owned())
        })
        .collect())
}

#[cfg(all(test, unix))]
#[test]
fn a_fifo_named_git_objects_does_not_wait_for_checkout_identity() {
    use std::sync::mpsc;
    use std::time::Duration;

    let root = std::env::temp_dir().join(format!("vw-objects-fifo-{}", std::process::id()));
    assert!(std::fs::create_dir(&root).is_ok());
    let git_dir = root.join(".git");
    assert!(std::fs::create_dir(&git_dir).is_ok());
    assert!(
        vw_platform::process_command::hidden("mkfifo")
            .arg(git_dir.join("objects"))
            .status()
            .is_ok_and(|status| status.success())
    );
    let repo = Repo {
        root: root.clone(),
        git_dir,
        git_dir_id: crate::origin::probe(&root.join(".git"))
            .expect("git dir")
            .id,
        destination: crate::repo::ObjectDestination {
            common_dir: root.join(".git"),
            common_dir_id: crate::origin::probe(&root.join(".git"))
                .expect("git dir")
                .id,
            objects_dir: root.join(".git/objects"),
            objects_dir_id: (0, 0),
        },
        scope: String::new(),
        object_format: "sha1".into(),
        tracked_only: false,
    };
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(checkout_identity(&repo).is_err());
    });
    let result = receive.recv_timeout(Duration::from_secs(2));
    assert!(std::fs::remove_dir_all(&root).is_ok());
    let Ok(result) = result else {
        panic!("checkout identity waited on a FIFO named objects");
    };
    assert!(result);
}
