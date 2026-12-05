//! The rig for the tests of a chat whose folder changed (`changes_move_tests`): a core without Vibe whose store the
//! test moves between folders, real git folders made for each test, a way to pause one Keep, Revert, refresh or
//! baseline, and a byte-for-byte snapshot of a folder (every file, its executable bit, index, HEAD and refs).
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde_json::{Value, json};
use vw_gate::{Confirmation, ConfirmationRequest, Confirmer};
use vw_platform::sync::LockRecover;

use crate::changes_view::{ChangesRequest, ChangesResult, ChangesView};
use crate::error::{CoreError, ErrorCode};

struct NoPrompt;
impl Confirmer for NoPrompt {
    fn confirm(
        &self,
        _: &ConfirmationRequest,
    ) -> impl std::future::Future<Output = Confirmation> + Send {
        std::future::poll_fn(|_| -> std::task::Poll<Confirmation> {
            panic!("a review must not prompt")
        })
    }
}

/// A core without Vibe whose store the test moves between folders.
pub(super) struct Rig {
    pub(super) core: crate::Core,
    pub(super) root: PathBuf,
    loaded: std::sync::Mutex<Vec<String>>,
    limit: Duration,
}

impl Rig {
    pub(super) async fn start(name: &str, hooks: Option<Arc<dyn crate::ChangesTestHooks>>) -> Self {
        Self::start_limited(name, hooks, Duration::from_secs(30)).await
    }

    /// As `start`, with the time a review may take before the chat's work starts without it.
    pub(super) async fn start_limited(
        name: &str,
        hooks: Option<Arc<dyn crate::ChangesTestHooks>>,
        limit: Duration,
    ) -> Self {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/tmp/changes-move-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let core = Self::start_at(root.clone(), hooks, limit).await;
        Self {
            core,
            root,
            loaded: std::sync::Mutex::default(),
            limit,
        }
    }

    async fn start_at(
        root: PathBuf,
        hooks: Option<Arc<dyn crate::ChangesTestHooks>>,
        limit: Duration,
    ) -> crate::Core {
        Box::pin(crate::Core::start(
            vw_supervisor::SupervisorConfig::new(
                root.join("no-server"),
                root.join("home"),
                root.clone(),
            ),
            Arc::new(vw_supervisor::NoSecret),
            NoPrompt,
            crate::CoreConfig {
                start_vibe: false,
                changes_dir: Some(root.join("data")),
                changes_baseline_limit: limit,
                changes_test_hooks: hooks,
                ..crate::CoreConfig::default()
            },
        ))
        .await
        .unwrap()
    }

    pub(super) async fn finish(self) {
        self.core.shutdown().await;
        let _ = std::fs::remove_dir_all(&self.root);
    }

    /// The session `id` is now in `folder`; `worked` gives it a started turn (agent work may have begun).
    pub(super) fn put(&self, id: &str, folder: &Path, worked: bool) {
        self.put_with(id, folder, worked, false, Vec::new());
    }

    /// As `put`, with the session running a turn and the entries Vibe has recorded so far.
    pub(super) fn put_with(
        &self,
        id: &str,
        folder: &Path,
        worked: bool,
        running: bool,
        history: Vec<Value>,
    ) {
        let turns = if worked || running {
            json!([{"id": "t1", "startedAt": 1, "inputEntryId": "u1"}])
        } else {
            json!([])
        };
        let status = if running {
            json!({"type": "running", "activeTurnId": "t1"})
        } else {
            json!({"type": "idle"})
        };
        let mut state = json!({"session": {"id": id, "cwd": folder, "status": status},
            "entries": [], "history": [], "turns": turns});
        state["history"] = Value::Array(history);
        let mut known = self.loaded.lock().unwrap();
        let kind = if known.iter().any(|k| k == id) {
            vw_session::LoadKind::Replace
        } else {
            known.push(id.to_owned());
            vw_session::LoadKind::New
        };
        drop(known);
        let _ = self.core.shared.store.load(state, kind).unwrap();
    }

    pub(super) async fn before_work(&self, id: &str) {
        self.core
            .changes_before_work(&json!({"sessionId": id}))
            .await;
    }

    pub(super) async fn read(&self, id: &str) -> ChangesView {
        let result = self
            .core
            .changes(
                crate::command::Origin::Ui,
                ChangesRequest::Read {
                    session_id: id.to_owned(),
                },
            )
            .await
            .unwrap();
        match result {
            ChangesResult::View { view } => view,
            _ => panic!("a read answers with a view"),
        }
    }

    /// One request as the wire sends it (JSON), so a test never depends on the request's Rust fields.
    pub(super) async fn act(&self, request: Value) -> Result<ChangesView, CoreError> {
        let request: ChangesRequest = serde_json::from_value(request)
            .map_err(|e| CoreError::new(ErrorCode::InvalidParams, e.to_string()))?;
        match self
            .core
            .changes(crate::command::Origin::Ui, request)
            .await?
        {
            ChangesResult::View { view } => Ok(view),
            _ => panic!("an action answers with a view"),
        }
    }

    /// What the window does for "Revert all": the request with the view's fingerprint, then, when the core names
    /// the files it would delete, the same request naming them.
    pub(super) async fn revert_all(&self, id: &str, view: &ChangesView) -> Result<(), CoreError> {
        let request = |deletes: Vec<String>| {
            with_id(
                json!({"op": "revert", "sessionId": id,
                "target": {"kind": "all", "fingerprint": view.fingerprint}, "deletePaths": deletes}),
                view,
            )
        };
        match self.act(request(Vec::new())).await {
            Err(error) if error.code == ErrorCode::ConfirmDeletes => {
                let named = error
                    .summary
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_owned)
                    .collect();
                self.act(request(named)).await.map(|_| ())
            }
            other => other.map(|_| ()),
        }
    }

    pub(super) fn make(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

pub(super) fn git(dir: &Path, args: &[&str]) -> String {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let out = vw_platform::process_command::hidden("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        // Detached Git housekeeping can change the fixture while snapshot() walks it.
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

pub(super) fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A repository in `dir` with the files committed.
pub(super) fn repo(dir: &Path, files: &[(&str, &str)]) {
    git(dir, &["init", "-q"]);
    git(dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    for (file, text) in files {
        write(dir, file, text);
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "base"]);
}

/// Every file under `root` (all of `.git` except its object store) with its bytes and executable bit.
pub(super) fn snapshot(root: &Path) -> BTreeMap<String, (Vec<u8>, bool)> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, (Vec<u8>, bool)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if rel == ".git/objects" {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(&path, root, out);
            } else {
                #[cfg(unix)]
                let exec = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let exec = false;
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|error| format!("unreadable: {error}").into_bytes());
                out.insert(rel, (bytes, exec));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// What differs between two snapshots, for the failure message.
pub(super) fn differences(
    before: &BTreeMap<String, (Vec<u8>, bool)>,
    after: &BTreeMap<String, (Vec<u8>, bool)>,
) -> Vec<String> {
    let mut found = Vec::new();
    for (path, was) in before {
        match after.get(path) {
            None => found.push(format!("deleted: {path}")),
            Some(now) if now != was => found.push(format!("changed: {path}")),
            Some(_) => {}
        }
    }
    for path in after.keys().filter(|p| !before.contains_key(*p)) {
        found.push(format!("new: {path}"));
    }
    found
}

/// Holds one Keep or Revert (`act`), one refresh (`refresh`), one baseline before it is installed (`install`), or a
/// move after the folder was compared with its last commit (`probe`) or after its starting point was saved (`save`)
/// until the test releases it. Armed by the test; only the first hit pauses.
pub(super) struct Pause {
    point: &'static str,
    armed: AtomicBool,
    pub(super) reached: AtomicBool,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Pause {
    pub(super) fn new(point: &'static str) -> (Arc<Self>, mpsc::Sender<()>) {
        let (send, receive) = mpsc::channel();
        let pause = Arc::new(Self {
            point,
            armed: AtomicBool::new(false),
            reached: AtomicBool::new(false),
            release: Mutex::new(receive),
        });
        (pause, send)
    }

    pub(super) fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    fn hold(&self, point: &str) {
        if self.point == point && self.armed.swap(false, Ordering::SeqCst) {
            self.reached.store(true, Ordering::SeqCst);
            let _ = self
                .release
                .lock_or_recover()
                .recv_timeout(Duration::from_secs(60));
        }
    }

    /// Waits until the first hit paused (or `until` says the paused work ended without reaching it).
    pub(super) async fn paused(&self, until: impl Fn() -> bool) {
        for _ in 0..2000 {
            if self.reached.load(Ordering::SeqCst) || until() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the work never reached the pause");
    }
}

impl crate::ChangesTestHooks for Pause {
    fn before_act(&self, _: &str) {
        self.hold("act");
    }
    fn before_refresh(&self, _: &str) {
        self.hold("refresh");
    }
    fn before_install(&self, _: &str) {
        self.hold("install");
    }
    fn after_probe(&self, _: &str) {
        self.hold("probe");
    }
    fn after_save(&self, _: &str) {
        self.hold("save");
    }
}

/// `request` with the view's review id, when the view has one (the window sends it back with every action).
pub(super) fn with_id(mut request: Value, view: &ChangesView) -> Value {
    if let Some(id) = serde_json::to_value(view).unwrap()["reviewId"].as_str() {
        request["reviewId"] = json!(id);
    }
    request
}

pub(super) fn review_id(view: &ChangesView) -> Option<String> {
    serde_json::to_value(view).unwrap()["reviewId"]
        .as_str()
        .map(str::to_owned)
}

pub(super) fn paths(view: &ChangesView) -> Vec<&str> {
    let mut all: Vec<&str> = view.files.iter().map(|f| f.path.as_str()).collect();
    all.sort_unstable();
    all
}

/// The history entry of a completed `enter_worktree` call as Vibe records it: its arguments and its structured result.
pub(super) fn entered(id: &str, path: &Path, input: Value, created: bool, status: &str) -> Value {
    let mut entry = json!({"id": id, "type": "effect", "turnId": "t1",
        "detail": {"toolName": "vibe.enter_worktree"},
        "state": {"status": status, "output": {"structured_content": {
            "path": path, "branch": "vibe/side-task", "created": created, "message": "moved"}}}});
    entry["detail"]["input"] = input;
    entry
}

/// A linked copy of `repo` (as the agent's `enter_worktree` or a chat's own copy makes) at `copy`.
pub(super) fn copy_of(repo: &Path, copy: &Path, kind: &str) {
    let at = copy.to_str().unwrap();
    match kind {
        "existing-branch" => {
            git(repo, &["branch", "topic"]);
            git(repo, &["worktree", "add", "-q", at, "topic"]);
        }
        "existing-copy" => {
            git(repo, &["worktree", "add", "-q", "-b", "vibe/old", at]);
            write(copy, "earlier.txt", "an earlier commit in the copy\n");
            git(copy, &["add", "-A"]);
            git(copy, &["commit", "-q", "-m", "earlier"]);
        }
        _ => {
            git(repo, &["worktree", "add", "-q", "-b", "vibe/new", at]);
        }
    }
}

impl Rig {
    /// The limit the next start of the app uses.
    pub(super) fn set_limit(&mut self, limit: Duration) {
        self.limit = limit;
    }

    /// The app starts again on the same data (a new core, an empty store).
    pub(super) async fn restart_app(&mut self, hooks: Option<Arc<dyn crate::ChangesTestHooks>>) {
        let fresh = Self::start_at(self.root.clone(), hooks, self.limit).await;
        let old = std::mem::replace(&mut self.core, fresh);
        old.shutdown().await;
        self.loaded.lock().unwrap().clear();
    }
}

/// A repository holding the person's own uncommitted work of every kind: a staged new file, an unstaged edit, an
/// untracked file, a deleted file, a staged rename, a changed executable bit and an ignored file. With `unborn`
/// the repository has no commit yet (only the staged, untracked and ignored files).
pub(super) fn person_repo(dir: &Path, unborn: bool) {
    if unborn {
        git(dir, &["init", "-q"]);
        git(dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        write(dir, ".gitignore", "ignored.log\n");
    } else {
        repo(
            dir,
            &[
                (".gitignore", "ignored.log\n"),
                ("keep.txt", "keep\n"),
                ("edit.txt", "line one\nline two\n"),
                ("gone.txt", "gone\n"),
                ("rename-me.txt", "rename\n"),
                ("tool.sh", "#!/bin/sh\necho hi\n"),
            ],
        );
    }
    write(dir, "staged.txt", "staged by the person\n");
    git(dir, &["add", "staged.txt"]);
    write(dir, "untracked.txt", "untracked, the person's\n");
    write(dir, "ignored.log", "ignored\n");
    if !unborn {
        write(
            dir,
            "edit.txt",
            "line one\nline two, edited by the person\n",
        );
        std::fs::remove_file(dir.join("gone.txt")).unwrap();
        git(dir, &["mv", "rename-me.txt", "renamed.txt"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join("tool.sh");
            let mut mode = std::fs::metadata(&path).unwrap().permissions();
            mode.set_mode(0o755);
            std::fs::set_permissions(&path, mode).unwrap();
        }
    }
}

/// A repository A whose chat has its review, and a second place B for the chat to move to.
pub(super) async fn chat_in(rig: &Rig) -> PathBuf {
    let first = rig.make("first");
    repo(
        &first,
        &[("shared.txt", "one\n"), ("README.md", "readme\n")],
    );
    rig.put("s1", &first, false);
    rig.before_work("s1").await;
    let view = rig.read("s1").await;
    assert_eq!(
        view.mode,
        crate::changes_view::ChangesMode::Git,
        "fixture {:?}: reason={:?}, fingerprint={}",
        first,
        view.reason,
        view.fingerprint
    );
    first
}
