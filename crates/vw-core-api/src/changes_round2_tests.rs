//! Regression tests for review identity, moved folders, and retained starting points.
use std::sync::Arc;

use serde_json::json;

use super::move_rig::{
    Pause, Rig, chat_in, copy_of, differences, entered, git, repo, snapshot, with_id, write,
};
use crate::changes_view::ChangesView;
use crate::error::ErrorCode;

async fn revert_one(rig: &Rig, view: &ChangesView, path: &str) -> bool {
    let Some(file) = view.files.iter().find(|file| file.path == path) else {
        return false;
    };
    let request = json!({"op": "revert", "sessionId": "s1", "deletePaths": [path],
        "target": {"kind": "file", "path": path, "blob": file.blob}});
    rig.act(with_id(request, view)).await.is_ok()
}

async fn returned_to_a_after_restart(single: bool) {
    let mut rig = Rig::start(if single { "return-one" } else { "return-all" }, None).await;
    let first = chat_in(&rig).await;
    let second = rig.make("second");
    repo(&second, &[("b.txt", "base\n")]);
    write(&second, "b.txt", "person's work in B\n");
    rig.put("s1", &second, true);
    assert!(rig.read("s1").await.baseline_lost);
    git(&first, &["checkout", "-q", "-b", "other"]);
    write(&first, "report.txt", "the person's checked-out report\n");
    git(&first, &["add", "report.txt"]);
    git(&first, &["commit", "-q", "-m", "report"]);
    write(&first, "shared.txt", "other work\n");
    rig.put("s1", &first, true);
    assert!(rig.read("s1").await.baseline_lost);
    rig.restart_app(None).await;
    rig.put("s1", &first, true);
    let before = snapshot(&first);
    let view = rig.read("s1").await;
    let accepted = if single {
        revert_one(&rig, &view, "report.txt").await
    } else {
        rig.revert_all("s1", &view).await.is_ok()
    };
    let touched = differences(&before, &snapshot(&first));
    rig.finish().await;
    assert!(
        view.baseline_lost && !accepted && touched.is_empty(),
        "lost={} accepted={accepted} touched={touched:?}",
        view.baseline_lost
    );
}

#[tokio::test]
async fn round2_unknown_return_single_revert_stays_read_only_across_restart() {
    returned_to_a_after_restart(true).await;
}

#[tokio::test]
async fn round2_unknown_return_revert_all_stays_read_only_across_restart() {
    returned_to_a_after_restart(false).await;
}

#[tokio::test]
async fn round2_explicit_restart_recovers_after_the_app_reopens() {
    let mut rig = Rig::start("recover-after-reopen", None).await;
    let _first = chat_in(&rig).await;
    let second = rig.make("second");
    repo(&second, &[("shared.txt", "one\n")]);
    write(&second, "shared.txt", "person's work\n");
    rig.put("s1", &second, true);
    assert!(rig.read("s1").await.baseline_lost);
    rig.restart_app(None).await;
    rig.put("s1", &second, true);
    assert!(rig.read("s1").await.baseline_lost);
    let started = rig
        .act(json!({"op": "restart", "sessionId": "s1"}))
        .await
        .unwrap();
    let before = snapshot(&second);
    write(&second, "shared.txt", "agent's later work\n");
    let view = rig.read("s1").await;
    let result = rig.revert_all("s1", &view).await;
    let touched = differences(&before, &snapshot(&second));
    rig.restart_app(None).await;
    rig.put("s1", &second, true);
    let reopened = rig.read("s1").await;
    rig.finish().await;
    assert!(
        !started.baseline_lost
            && started.review_id.is_some()
            && result.is_ok()
            && touched.is_empty()
            && !reopened.baseline_lost
            && reopened.review_id.is_some(),
        "started_lost={} reopened_lost={} result={result:?} touched={touched:?}",
        started.baseline_lost,
        reopened.baseline_lost
    );
}

#[tokio::test]
async fn round2_late_move_preserves_unknown_after_restart() {
    let (pause, release) = Pause::new("probe");
    let rig = Arc::new(
        Rig::start_limited(
            "late-move-unknown",
            Some(pause.clone()),
            std::time::Duration::from_secs(10),
        )
        .await,
    );
    let _first = chat_in(&rig).await;
    let second = rig.make("second");
    repo(&second, &[("shared.txt", "one\n")]);
    write(&second, "shared.txt", "person's work\n");
    rig.put("s1", &second, true);
    pause.arm();
    let pending = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.read("s1").await })
    };
    pause.paused(|| pending.is_finished()).await;
    assert!(pause.reached.load(std::sync::atomic::Ordering::SeqCst));
    rig.before_work("s1").await;
    release.send(()).unwrap();
    let _ = pending.await.unwrap();
    let mut rig = Arc::into_inner(rig).unwrap();
    rig.set_limit(std::time::Duration::from_secs(30));
    rig.restart_app(None).await;
    rig.put("s1", &second, true);
    rig.before_work("s1").await;
    let view = rig.read("s1").await;
    let before = snapshot(&second);
    let result = rig.revert_all("s1", &view).await;
    let touched = differences(&before, &snapshot(&second));
    rig.finish().await;
    assert!(
        view.baseline_lost && result.is_err() && touched.is_empty(),
        "lost={} result={result:?} touched={touched:?}",
        view.baseline_lost
    );
}

#[tokio::test]
async fn round2_unknown_initialization_stays_read_only_after_restart_and_work() {
    let mut rig = Rig::start("init-after-restart", None).await;
    let plain = rig.make("plain");
    write(&plain, "person.txt", "the person's file\n");
    rig.put("s1", &plain, false);
    rig.before_work("s1").await;
    let _ = rig.read("s1").await;
    git(&plain, &["init", "-q"]);
    write(&plain, "agent.txt", "agent work\n");
    rig.put("s1", &plain, true);
    assert!(rig.read("s1").await.baseline_lost);
    rig.restart_app(None).await;
    rig.put("s1", &plain, true);
    rig.before_work("s1").await;
    let before = snapshot(&plain);
    let view = rig.read("s1").await;
    let one = revert_one(&rig, &view, "person.txt").await;
    let all = rig.revert_all("s1", &view).await.is_ok();
    let touched = differences(&before, &snapshot(&plain));
    rig.finish().await;
    assert!(
        view.baseline_lost && !one && !all && touched.is_empty(),
        "lost={} one={one} all={all} touched={touched:?}",
        view.baseline_lost
    );
}

#[tokio::test]
async fn round2_a_created_copy_with_an_early_edit_is_read_only() {
    let rig = Rig::start("early-copy-edit", None).await;
    let first = chat_in(&rig).await;
    let copy = rig.root.join("copy");
    copy_of(&first, &copy, "new-branch");
    write(&copy, "agent.txt", "agent edit\n");
    let history = vec![entered(
        "e1",
        &copy,
        json!({"name": "side"}),
        true,
        "completed",
    )];
    rig.put_with("s1", &copy, true, false, history);
    let before = snapshot(&copy);
    let view = rig.read("s1").await;
    let file = view.files.iter().find(|f| f.path == "agent.txt").unwrap();
    let keep = rig.act(json!({"op": "keep", "sessionId": "s1", "target": {"kind": "file", "path": "agent.txt", "blob": file.blob}})).await;
    let revert = revert_one(&rig, &view, "agent.txt").await;
    let all = rig.revert_all("s1", &view).await;
    let touched = differences(&before, &snapshot(&copy));
    rig.finish().await;
    assert!(
        view.baseline_lost
            && view.review_id.is_none()
            && keep.is_err()
            && !revert
            && all.is_err()
            && touched.is_empty(),
        "lost={} id={:?} touched={touched:?}",
        view.baseline_lost,
        view.review_id
    );
}

async fn typed_replacement(kind: &str) {
    let rig = Rig::start(&format!("replacement-{kind}"), None).await;
    let first = chat_in(&rig).await;
    if kind == "advanced" {
        write(&first, "report.txt", "person's report\n");
        git(&first, &["add", "report.txt"]);
        git(&first, &["commit", "-q", "-m", "report"]);
    }
    let copy = rig.root.join("copy");
    copy_of(&first, &copy, "new-branch");
    let history = vec![entered(
        "e1",
        &copy,
        json!({"name": "side"}),
        true,
        "completed",
    )];
    if kind == "advanced" {
        git(&copy, &["checkout", "-q", "--detach", "HEAD^"]);
        write(&copy, "report.txt", "person's report\n");
    } else {
        std::fs::rename(&copy, rig.root.join("original-copy")).unwrap();
        let replacement = if kind == "symlink" {
            let target = rig.make("replacement");
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &copy).unwrap();
            target
        } else {
            std::fs::create_dir_all(&copy).unwrap();
            copy.clone()
        };
        repo(&replacement, &[("report.txt", "base report\n")]);
        write(&replacement, "report.txt", "person's replacement edit\n");
        write(&replacement, "notes.txt", "person's replacement notes\n");
    }
    rig.put_with("s1", &copy, true, false, history);
    let before = snapshot(&copy);
    let view = rig.read("s1").await;
    let accepted = rig.revert_all("s1", &view).await.is_ok();
    let touched = differences(&before, &snapshot(&copy));
    rig.finish().await;
    assert!(
        view.baseline_lost && !accepted && touched.is_empty(),
        "{kind}: lost={} accepted={accepted} touched={touched:?}",
        view.baseline_lost
    );
}

#[tokio::test]
async fn round2_created_path_must_not_trust_a_replacement() {
    typed_replacement("replacement").await;
}

#[tokio::test]
async fn round2_created_path_must_not_trust_a_changed_head() {
    typed_replacement("advanced").await;
}

#[cfg(unix)]
#[tokio::test]
async fn round2_created_path_must_not_trust_a_symlink_replacement() {
    typed_replacement("symlink").await;
}

#[tokio::test]
async fn round2_created_entry_after_reopening_is_not_a_freshness_proof() {
    let mut rig = Rig::start("replayed-entry-after-restart", None).await;
    let first = chat_in(&rig).await;
    let copy = rig.root.join("copy");
    copy_of(&first, &copy, "new-branch");
    let history = vec![entered(
        "e1",
        &copy,
        json!({"name": "side"}),
        true,
        "completed",
    )];
    rig.restart_app(None).await;
    rig.put("s1", &first, true);
    let _ = rig.read("s1").await;
    write(&copy, "person.txt", "the person's work\n");
    rig.put_with("s1", &copy, true, false, history);
    let before = snapshot(&copy);
    let view = rig.read("s1").await;
    let accepted = rig.revert_all("s1", &view).await.is_ok();
    let touched = differences(&before, &snapshot(&copy));
    rig.finish().await;
    assert!(
        view.baseline_lost && !accepted && touched.is_empty(),
        "lost={} accepted={accepted} touched={touched:?}",
        view.baseline_lost
    );
}

async fn paused_without_a_new_read(action: &str, claim: bool) {
    let (pause, release) = Pause::new("act");
    let rig = Arc::new(Rig::start(&format!("unseen-{action}-{claim}"), Some(pause.clone())).await);
    let first = chat_in(&rig).await;
    let second = rig.make("second");
    repo(&second, &[("shared.txt", "one\n")]);
    write(&first, "shared.txt", "the agent's edit\n");
    let seen = rig.read("s1").await;
    let file = seen.files.iter().find(|f| f.path == "shared.txt").unwrap();
    let request = match action {
        "keep" => {
            json!({"op": "keep", "sessionId": "s1", "target": {"kind": "file", "path": "shared.txt", "blob": file.blob}})
        }
        "revert" => {
            json!({"op": "revert", "sessionId": "s1", "deletePaths": [], "target": {"kind": "file", "path": "shared.txt", "blob": file.blob}})
        }
        _ => {
            json!({"op": "revert", "sessionId": "s1", "deletePaths": [], "target": {"kind": "all", "fingerprint": seen.fingerprint}})
        }
    };
    let request = with_id(request, &seen);
    pause.arm();
    let pending = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.act(request).await })
    };
    pause.paused(|| pending.is_finished()).await;
    assert!(pause.reached.load(std::sync::atomic::Ordering::SeqCst));
    let held = if claim {
        rig.core.shared.changes.claim("s1")
    } else {
        None
    };
    if claim {
        assert!(held.is_some());
    }
    rig.put("s1", &second, true);
    let before = snapshot(&first);
    release.send(()).unwrap();
    let outcome = pending.await.unwrap();
    let touched = differences(&before, &snapshot(&first));
    drop(held);
    Arc::into_inner(rig).unwrap().finish().await;
    assert!(
        outcome.is_err_and(|e| e.code == ErrorCode::Stale) && touched.is_empty(),
        "{action} claim={claim} touched={touched:?}"
    );
}

#[tokio::test]
async fn round2_pending_keep_rejects_an_unread_move() {
    paused_without_a_new_read("keep", false).await;
}

#[tokio::test]
async fn round2_pending_revert_rejects_an_unread_move() {
    paused_without_a_new_read("revert", false).await;
}

#[tokio::test]
async fn round2_pending_all_rejects_an_unread_move_with_claim_held() {
    paused_without_a_new_read("all", true).await;
}

#[tokio::test]
async fn round2_an_existing_lost_review_cannot_be_healed_by_a_move() {
    let mut rig = Rig::start("old-lost-move", None).await;
    let first = chat_in(&rig).await;
    std::fs::write(rig.root.join("data/sessions/s1/state.json"), b"not a state").unwrap();
    rig.restart_app(None).await;
    rig.put("s1", &first, true);
    assert!(rig.read("s1").await.baseline_lost);
    let second = rig.make("second");
    repo(&second, &[("shared.txt", "one\n")]);
    rig.put("s1", &second, true);
    let moved = rig.read("s1").await;
    rig.restart_app(None).await;
    rig.put("s1", &second, true);
    let reopened = rig.read("s1").await;
    rig.finish().await;
    assert!(
        moved.baseline_lost && reopened.baseline_lost,
        "moved={} reopened={}",
        moved.baseline_lost,
        reopened.baseline_lost
    );
}

async fn handoff_preserves_unknown(busy: bool) {
    let mut rig = Rig::start(
        if busy {
            "busy-handoff"
        } else {
            "blocked-handoff"
        },
        None,
    )
    .await;
    let _first = chat_in(&rig).await;
    let other = rig.make("other");
    repo(&other, &[("shared.txt", "one\n")]);
    write(&other, "shared.txt", "person's work\n");
    rig.put("s1", &other, true);
    assert!(rig.read("s1").await.baseline_lost);
    let claim = busy.then(|| rig.core.shared.changes.claim("s1").unwrap());
    if !busy {
        // An existing, open destination makes rename_existing return false, without overwriting it.
        rig.put("s2", &other, true);
        rig.before_work("s2").await;
        assert!(!rig.read("s2").await.baseline_lost);
    }
    rig.core.shared.changes.hand_off("s1", "s2");
    drop(claim);
    rig.put("s2", &other, true);
    let live = rig.read("s2").await;
    rig.restart_app(None).await;
    rig.put("s2", &other, true);
    rig.before_work("s2").await;
    write(&other, "shared.txt", "person's later work\n");
    let view = rig.read("s2").await;
    let before = snapshot(&other);
    let action = rig.revert_all("s2", &view).await;
    let touched = differences(&before, &snapshot(&other));
    rig.finish().await;
    assert!(
        live.baseline_lost && view.baseline_lost && action.is_err() && touched.is_empty(),
        "live={} lost={} action={action:?} touched={touched:?}",
        live.baseline_lost,
        view.baseline_lost
    );
}

#[tokio::test]
async fn round2_busy_handoff_preserves_unknown_across_restart_and_work() {
    handoff_preserves_unknown(true).await;
}

#[tokio::test]
async fn round2_blocked_handoff_preserves_unknown_across_restart_and_work() {
    handoff_preserves_unknown(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn round2_marker_write_failure_cannot_reopen_old_review_in_memory() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::start("marker-io-move", None).await;
    let first = chat_in(&rig).await;
    let second = rig.make("second");
    repo(&second, &[("shared.txt", "one\n")]);
    write(&second, "shared.txt", "person's work\n");
    let data = rig.root.join("data/sessions/s1");
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o500)).unwrap();
    rig.put("s1", &second, true);
    let _ = rig.read("s1").await;
    write(&first, "report.txt", "person's report\n");
    rig.put("s1", &first, true);
    let _ = rig.read("s1").await;
    // Storage recovers, but that must not retroactively make the old baseline trustworthy.
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let claim = rig.core.shared.changes.claim("s1").unwrap();
    let shared = rig.core.shared.clone();
    shared
        .changes
        .ensure("s1", &first, Some(&claim), &|| shared.place_of("s1"));
    drop(claim);
    let view = rig.read("s1").await;
    let writable = rig
        .core
        .shared
        .changes
        .tracker("s1")
        .is_some_and(|tracker| {
            matches!(
                &tracker.lock().unwrap().review,
                Some(super::Review::Git { .. })
            )
        });
    let before = snapshot(&first);
    let result = rig.revert_all("s1", &view).await;
    let touched = differences(&before, &snapshot(&first));
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    rig.finish().await;
    assert!(
        !writable && view.review_id.is_none() && result.is_err() && touched.is_empty(),
        "writable={writable} id={:?} result={result:?} touched={touched:?}",
        view.review_id
    );
}

#[cfg(unix)]
#[tokio::test]
async fn round2_handoff_marker_write_failure_disables_live_destination() {
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::start("marker-io-handoff", None).await;
    let _first = chat_in(&rig).await;
    let second = rig.make("second");
    repo(&second, &[("shared.txt", "one\n")]);
    rig.put("s2", &second, true);
    rig.before_work("s2").await;
    assert!(!rig.read("s2").await.baseline_lost);
    let data = rig.root.join("data/sessions/s2");
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o500)).unwrap();
    let claim = rig.core.shared.changes.claim("s1").unwrap();
    rig.core.shared.changes.hand_off("s1", "s2");
    drop(claim);
    write(&second, "shared.txt", "person's work\n");
    let view = rig.read("s2").await;
    let writable = rig
        .core
        .shared
        .changes
        .tracker("s2")
        .is_some_and(|tracker| {
            matches!(
                &tracker.lock().unwrap().review,
                Some(super::Review::Git { .. })
            )
        });
    let before = snapshot(&second);
    let result = rig.revert_all("s2", &view).await;
    let touched = differences(&before, &snapshot(&second));
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    rig.finish().await;
    assert!(
        !writable && view.review_id.is_none() && result.is_err() && touched.is_empty(),
        "writable={writable} id={:?} result={result:?} touched={touched:?}",
        view.review_id
    );
}

#[tokio::test]
async fn round2_idless_revert_after_review_replacement_is_refused() {
    let rig = Rig::start("idless-revert", None).await;
    let _first = chat_in(&rig).await;
    let second = rig.make("second");
    repo(&second, &[("shared.txt", "one\n")]);
    rig.put("s1", &second, false);
    let _ = rig.read("s1").await;
    write(&second, "shared.txt", "agent edit\n");
    let view = rig.read("s1").await;
    let file = view.files.iter().find(|f| f.path == "shared.txt").unwrap();
    let before = snapshot(&second);
    let result = rig
        .act(json!({"op": "revert", "sessionId": "s1", "deletePaths": [],
        "target": {"kind": "file", "path": "shared.txt", "blob": file.blob}}))
        .await;
    let touched = differences(&before, &snapshot(&second));
    rig.finish().await;
    assert!(
        result.is_err_and(|e| e.code == ErrorCode::Stale) && touched.is_empty(),
        "touched={touched:?}"
    );
}

#[tokio::test]
async fn round2_autocrlf_bytes_are_not_a_clean_start() {
    let rig = Rig::start("crlf-bytes", None).await;
    let _first = chat_in(&rig).await;
    let second = rig.make("second");
    repo(&second, &[("file.txt", "one\ntwo\n")]);
    git(&second, &["config", "core.autocrlf", "true"]);
    write(&second, "file.txt", "one\r\ntwo\r\n");
    rig.put("s1", &second, true);
    let view = rig.read("s1").await;
    write(&second, "file.txt", "one\r\nagent edit\r\n");
    let changed = rig.read("s1").await;
    let before = snapshot(&second);
    let accepted = revert_one(&rig, &changed, "file.txt").await;
    let touched = differences(&before, &snapshot(&second));
    rig.finish().await;
    assert!(
        view.baseline_lost && !accepted && touched.is_empty(),
        "lost={} accepted={accepted} touched={touched:?}",
        view.baseline_lost
    );
}
