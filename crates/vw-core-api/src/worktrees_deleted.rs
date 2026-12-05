//! Confirmed chat deletion and the last admission check before closing an uncertain channel.
//! Depends on the worktree records and session projection; called by dispatch and channel routing.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use vw_gate::{ConfirmationToken, GateError, Reply};
use vw_rpc::RpcError;

use crate::changes_facts::path_key;
use crate::channels::ChannelKey;
use crate::core::Shared;
use crate::{CoreError, ErrorCode};

const COPY_IN_USE: &str =
    "That copy is in use by another running chat. Try again when it has finished.";

/// Keep deletion bookkeeping inside the exact confirmed request.
pub(crate) async fn call(
    shared: &Arc<Shared>,
    method: &str,
    params: &Value,
    token: Option<&ConfirmationToken>,
    stop: Option<u64>,
) -> Result<Reply, GateError> {
    if method == "session/delete" {
        shared.gate.check(method, params, token)?;
    }
    let id = params["sessionId"]
        .as_str()
        .filter(|_| method == "session/delete");
    let one = if let Some(id) = id {
        Some(shared.deletes.lock(id).await)
    } else {
        None
    };
    let fallback = if let Some(id) = id {
        crate::session_delete::prepare(shared, id).await
    } else {
        None
    };
    let result = crate::turn_start::call(shared, method, params, token, stop).await;
    let result = if let Some(id) = id {
        crate::session_delete::finish(shared, id, fallback, result, one).await
    } else {
        result
    };
    // Vibe's delete leaves the chat's row (title, first-message preview) in `unified/.session-index.json` until its
    // next session/list rebuilds that index: list once, so a deleted chat leaves no copy of its words behind.
    if id.is_some() && result.is_ok() {
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            shared
                .gate
                .call("session/list", serde_json::json!({"limit": 1}), None),
        )
        .await;
    }
    crate::session_end::missing_reply(shared, method, params, result)
}

pub(super) fn refusal() -> RpcError {
    let method = "session/delete";
    RpcError::Local {
        method: method.to_owned(),
        source: Box::new(CoreError::new(ErrorCode::Denied, COPY_IN_USE).with_method(method)),
    }
}

/// A close can retire the entire Vibe process. The writer waits for work already
/// admitted by dispatch to publish its receipt and fences new work until close settles.
pub(super) async fn close_uncertain(shared: &Arc<Shared>, owner: &str) -> Result<(), RpcError> {
    // A native shell holds read admission through its reply. Check live shells while
    // queuing the writer, so waiting for a same-copy shell does not turn a refusal into Delete.
    let held = tokio::select! {
        biased;
        held = Arc::clone(&shared.worktrees.copy_close_admission).write_owned() => held,
        Some(true) = async {
            let key = shared.channels.key_of(owner)?;
            copy_has_peer_work(shared, owner, key, PeerWork::Shell).await
        } => return Err(refusal()),
    };
    let Some(key) = shared.channels.key_of(owner) else {
        return Ok(());
    };
    if copy_has_peer_work(shared, owner, key, PeerWork::Any).await != Some(false) {
        return Err(refusal());
    }

    tracing::debug!(method = "session/delete", "closing the checked channel");
    let channels = Arc::clone(&shared.channels);
    let owner = owner.to_owned();
    // Transport close continues after caller cancellation. Keep admission in the
    // same owned task and close only the incarnation that was checked.
    tokio::spawn(async move {
        let _held = held;
        channels.close_if(&owner, key).await;
    })
    .await
    .map_err(|_| refusal())
}

enum Location {
    Ordinary,
    Copy(PathBuf),
}

/// The managed worktree path takes precedence over the chat's cwd. An explicit
/// but unreadable worktree is an unknown location.
fn folder(state: &Value) -> Option<(&Path, bool)> {
    let session = state.get("session")?;
    let worktree = session
        .get("worktree")
        .filter(|worktree| !worktree.is_null());
    let path = Path::new(match worktree {
        Some(worktree) => worktree["path"].as_str()?,
        None => session["cwd"].as_str()?,
    });
    path.is_absolute().then_some((path, worktree.is_some()))
}

fn canonical_key(path: &Path) -> Option<PathBuf> {
    path.canonicalize().ok().map(|path| path_key(&path))
}

/// Establish the owner's copy from the record and path. Plain chats opened in
/// a copy have only a cwd, so verify their containing copy with Git's branch path.
fn location(shared: &Shared, owner: &str, path: &Path, worktree: bool) -> Option<Location> {
    let path = canonical_key(path)?;
    let root = match shared.worktrees.vibe_root().canonicalize() {
        Ok(root) => path_key(&root),
        Err(error) if !worktree && error.kind() == std::io::ErrorKind::NotFound => {
            return Some(Location::Ordinary);
        }
        Err(_) => return None,
    };
    if !worktree && !path.starts_with(&root) {
        return Some(Location::Ordinary);
    }
    if path == root || !path.starts_with(&root) {
        return None;
    }
    let records = shared.worktrees.records().ok()?;
    if worktree {
        let record = records.get(owner)?;
        let name = path_key(Path::new(&record.folder));
        return (path.file_name() == name.file_name()
            && record.decision != Some(vw_worktrees::Decision::Removed))
        .then_some(Location::Copy(path));
    }
    records
        .all_for_guard()
        .ok()?
        .into_iter()
        .find_map(|record| {
            if record.decision == Some(vw_worktrees::Decision::Removed) {
                return None;
            }
            let name = path_key(Path::new(&record.folder));
            if !path
                .ancestors()
                .any(|ancestor| ancestor.file_name() == name.file_name())
            {
                return None;
            }
            let copy = crate::worktrees::find_path(&record.repo_root, &record.branch)?;
            let copy = canonical_key(&copy)?;
            (copy != root
                && copy.starts_with(&root)
                && path.starts_with(&copy)
                && copy.file_name() == name.file_name())
            .then_some(Location::Copy(copy))
        })
}

enum PeerWork {
    Shell,
    Any,
}

/// Unknown owner identity or live-peer state keeps the owner channel open.
async fn copy_has_peer_work(
    shared: &Arc<Shared>,
    owner: &str,
    key: ChannelKey,
    work: PeerWork,
) -> Option<bool> {
    let view = channel_projection(shared, owner, key)?;
    let (path, worktree) = folder(&view.state)?;
    let path = path.to_path_buf();
    let owner_id = owner.to_owned();
    let core = Arc::clone(shared);
    let location = crate::worktrees::blocking(move || location(&core, &owner_id, &path, worktree))
        .await
        .ok()??;
    let Location::Copy(copy) = location else {
        return Some(false);
    };

    let peers = shared
        .channels
        .open_channels()
        .into_iter()
        .filter(|channel| channel.session_id != owner)
        .map(|channel| {
            let view = shared.store.view(&channel.session_id)?;
            let (path, _) = folder(&view.state)?;
            Some((channel.session_id, path.to_path_buf()))
        })
        .collect::<Option<Vec<_>>>()?;
    let matching = crate::worktrees::blocking(move || {
        peers
            .into_iter()
            .map(|(id, path)| {
                let inside = canonical_key(&path)?.starts_with(&copy);
                Some((id, path, inside))
            })
            .collect::<Option<Vec<_>>>()
    })
    .await
    .ok()??;

    for (id, path, inside) in matching {
        let Some((key, conn)) = shared.channels.delete_peer_binding(&id) else {
            continue;
        };
        let view = shared.store.view(&id)?;
        if path != folder(&view.state)?.0 {
            return None;
        }
        if inside
            && (conn.has_committed_request("session/shellCommand")
                || matches!(work, PeerWork::Any)
                    && (view.resync_pending
                        || view
                            .generation
                            .is_some_and(|generation| generation != key.0)
                        || conn.attachment_uncertain()
                        || crate::recovery::working(shared, &id)))
        {
            return Some(true);
        }
    }
    Some(false)
}

fn channel_projection(
    shared: &Shared,
    id: &str,
    key: ChannelKey,
) -> Option<vw_session::SessionView> {
    shared.store.view(id).filter(|view| {
        !view.resync_pending && view.generation.is_none_or(|generation| generation == key.0)
    })
}
