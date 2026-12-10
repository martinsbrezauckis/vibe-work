//! A confirmed delete and a replacement chat reply carry Changes cleanup failures.
//! Uses a test channel for Vibe's reply and a real comments store with an injected unlink refusal.
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use vw_changes::LineAnchor;
use vw_session::LoadKind;

use crate::{Core, Origin, offline_core};

const OLD: &str = "cleanup-source";
const NEW: &str = "cleanup-destination";
const OTHER: &str = "independent-chat";

fn state(id: &str, cwd: &std::path::Path) -> Value {
    json!({"session":{"id":id,"cwd":cwd,"status":{"type":"idle"}}, "eventId":1,
        "turns":[{"id":"finished","status":"completed"}],"history":[]})
}

async fn core(name: &str) -> Core {
    let core = offline_core::start_with(name, |config, dir| {
        config.changes_dir = Some(dir.join("changes"));
        config.connection_wait = std::time::Duration::from_millis(50);
    })
    .await;
    for id in [OLD, OTHER] {
        let _ = core
            .shared
            .store
            .load(state(id, &core.shared.default_cwd), LoadKind::New)
            .unwrap();
    }
    core
}

fn comment(core: &Core, session: &str) {
    core.shared
        .changes
        .comments
        .as_ref()
        .unwrap()
        .add(
            session,
            "a.txt",
            Vec::new(),
            LineAnchor {
                lines: Vec::new(),
                before: None,
                after: None,
                hint: 0,
            },
            "Check this change.",
        )
        .unwrap();
}

fn serve(core: &Core, method: &'static str, answer: Value) -> tokio::task::JoinHandle<()> {
    let (client, peer) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    core.shared.channels.bind_test_peer(OLD, conn, (0, 1));
    let cwd = core.shared.default_cwd.clone();
    tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(peer);
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap();
            let Some(id) = request.get("id") else {
                continue;
            };
            let result = if request["method"] == method {
                answer.clone()
            } else if request["method"] == "session/read" {
                json!({"state":state(OLD, &cwd)})
            } else {
                json!({})
            };
            let reply = json!({"jsonrpc":"2.0","id":id,"result":result});
            if write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .is_err()
            {
                break;
            }
        }
    })
}

#[tokio::test]
async fn confirmed_delete_reports_refused_comments_unlink() {
    check_delete(true, false).await;
}

#[tokio::test]
async fn confirmed_delete_reports_refused_baseline_removal() {
    check_delete(false, true).await;
}

#[tokio::test]
async fn confirmed_delete_reports_both_refusals_as_one_fact() {
    check_delete(true, true).await;
}

#[tokio::test]
async fn confirmed_delete_with_no_cleanup_to_do_has_no_cleanup_warning() {
    check_delete(false, false).await;
}

async fn check_delete(comments_fail: bool, baseline_fails: bool) {
    let core = core(&format!("delete-cleanup-{comments_fail}-{baseline_fails}")).await;
    let hub = &core.shared.changes;
    let comments = hub.comments.as_ref().unwrap();
    comment(&core, OTHER);
    if comments_fail || baseline_fails {
        comment(&core, OLD);
    }
    comments.fail_remove_for_test(comments_fail);
    let baseline = hub.dir.as_ref().unwrap().join("sessions").join(OLD);
    if baseline_fails {
        std::fs::create_dir_all(baseline.parent().unwrap()).unwrap();
        std::fs::write(
            &baseline,
            "The baseline folder cannot be removed as a directory.",
        )
        .unwrap();
    }
    let peer = serve(
        &core,
        "session/delete",
        json!({"deleted":true,"vwCleanupIncomplete":true,"vwCommentsNotMoved":true}),
    );
    let reply = core
        .forward(
            Origin::DebugApi,
            "session/delete",
            json!({"sessionId":OLD}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reply.result["deleted"], true);
    assert!(reply.result.get("vwCommentsNotMoved").is_none());
    assert!(core.shared.store.view(OLD).is_none());
    assert!(core.shared.store.view(OTHER).is_some());
    assert_eq!(comments.list(OLD).len(), usize::from(comments_fail));
    assert_eq!(comments.list(OTHER).len(), 1);
    assert_eq!(baseline.exists(), baseline_fails);
    if baseline_fails {
        std::fs::remove_file(baseline).unwrap();
    }
    core.shutdown().await;
    peer.abort();
    assert_eq!(
        reply.result["vwCleanupIncomplete"].as_bool(),
        (comments_fail || baseline_fails).then_some(true),
        "delete answer: {}",
        reply.result
    );
}

#[tokio::test]
async fn clear_handoff_reply_reports_refused_old_comments_unlink() {
    check_handoff("session/history/clear").await;
}

#[tokio::test]
async fn rewind_handoff_reply_reports_refused_old_comments_unlink() {
    check_handoff("session/rewind").await;
}

#[tokio::test]
async fn compact_handoff_reply_reports_refused_old_comments_unlink() {
    check_handoff("session/compact").await;
}

#[tokio::test]
async fn handoff_reply_reports_unreadable_source_comments() {
    let core = core("handoff-source-read-error").await;
    comment(&core, OLD);
    let source = core
        .shared
        .changes
        .dir
        .as_ref()
        .unwrap()
        .join("line-comments")
        .join(format!("{}.json", vw_changes::session_key(OLD)));
    let unreadable = [0xff];
    std::fs::write(&source, unreadable).unwrap();
    let result = clear_with_unmoved_comments(&core).await;
    assert_eq!(std::fs::read(source).unwrap(), unreadable);
    assert_unmoved_comments_reported(&result);
}

#[cfg(unix)]
#[tokio::test]
async fn handoff_reply_reports_refused_destination_save() {
    let core = core("handoff-destination-save-error").await;
    comment(&core, OLD);
    let dir = core.shared.changes.dir.as_ref().unwrap();
    let comments = dir.join("line-comments");
    let stored = dir.join("stored-comments");
    // Loading can read through the symlink, but the private writer refuses it.
    std::fs::rename(&comments, &stored).unwrap();
    std::os::unix::fs::symlink(&stored, &comments).unwrap();
    let result = clear_with_unmoved_comments(&core).await;
    std::fs::remove_file(&comments).unwrap();
    std::fs::rename(stored, comments).unwrap();
    assert_eq!(
        core.shared
            .changes
            .comments
            .as_ref()
            .unwrap()
            .list(OLD)
            .len(),
        1
    );
    assert_unmoved_comments_reported(&result);
}

async fn clear_with_unmoved_comments(core: &Core) -> Value {
    let method = "session/history/clear";
    let peer = serve(
        core,
        method,
        json!({"state":state(NEW, &core.shared.default_cwd),"vwCleanupIncomplete":true}),
    );
    let reply = core
        .forward(Origin::Ui, method, json!({"sessionId":OLD}), None)
        .await
        .unwrap();
    assert_eq!(reply.result["state"]["session"]["id"], NEW);
    assert!(core.shared.store.view(NEW).is_some());
    assert_eq!(
        core.shared.changes.comments.as_ref().unwrap().list(NEW),
        Vec::<vw_changes::LineComment>::new()
    );
    core.shutdown().await;
    peer.abort();
    reply.result
}

fn assert_unmoved_comments_reported(result: &Value) {
    assert_eq!(
        result["vwCommentsNotMoved"], true,
        "hand-off answer: {result}"
    );
    assert!(result.get("vwCleanupIncomplete").is_none(), "{result}");
}

async fn check_handoff(method: &'static str) {
    let core = core(method).await;
    comment(&core, OLD);
    comment(&core, OTHER);
    let comments = core.shared.changes.comments.as_ref().unwrap();
    comments.fail_remove_for_test(true);
    let peer = serve(
        &core,
        method,
        json!({"state":state(NEW, &core.shared.default_cwd),"message":"draft","vwCommentsNotMoved":true}),
    );
    let params = if method == "session/rewind" {
        json!({"sessionId":OLD,"entryId":"u1","inplace":false})
    } else {
        json!({"sessionId":OLD})
    };
    let reply = core
        .forward(Origin::Ui, method, params, None)
        .await
        .unwrap();
    assert_eq!(reply.result["state"]["session"]["id"], NEW);
    assert!(core.shared.store.view(NEW).is_some());
    assert_eq!(comments.list(NEW), comments.list(OLD));
    assert!(reply.result.get("vwCommentsNotMoved").is_none());
    assert_eq!(comments.list(OLD).len(), 1);
    assert_eq!(comments.list(OTHER).len(), 1);
    core.shutdown().await;
    peer.abort();
    assert_eq!(
        reply.result["vwCleanupIncomplete"], true,
        "{method} answer: {}",
        reply.result
    );
}
