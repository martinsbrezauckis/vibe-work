//! A chat whose folder changed: the Changes tab must never present the person's own uncommitted work as the
//! chat's changes, and Keep or Revert must never act on a review the person did not see.
//! Uses a core without Vibe, real git folders made for each test and a store the test moves between folders.
//! Every test compares every byte of the folders it touches (index, HEAD and refs included), never only the
//! visible result.
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use vw_platform::sync::LockRecover;

use super::move_rig::{
    Pause, Rig, chat_in, copy_of, differences, paths, person_repo, repo, review_id, snapshot,
    with_id, write,
};
use crate::changes_view::{ChangesMode, ChangesView};
use crate::error::{CoreError, ErrorCode};

#[tokio::test]
async fn ignored_files_unhidden_in_a_chat_are_kept_on_both_revert_routes() {
    for rule in ["gitignore", "info", "global"] {
        let rig = Rig::start(&format!("ignored-start-{rule}"), None).await;
        let root = rig.make("repo");
        let initial = if rule == "gitignore" {
            "secret.log\n"
        } else {
            ""
        };
        repo(&root, &[(".gitignore", initial), ("a.txt", "a\n")]);
        let ignore_file = match rule {
            "info" => root.join(".git/info/exclude"),
            "global" => root.join(".git/global-ignore"),
            _ => root.join(".gitignore"),
        };
        if rule != "gitignore" {
            std::fs::write(&ignore_file, "secret.log\n").unwrap();
        }
        if rule == "global" {
            super::move_rig::git(
                &root,
                &[
                    "config",
                    "core.excludesFile",
                    &ignore_file.to_string_lossy(),
                ],
            );
        }
        write(&root, "secret.log", "person\n");
        rig.put("s1", &root, false);
        rig.before_work("s1").await;
        let _ = rig.read("s1").await;
        std::fs::write(&ignore_file, "").unwrap();
        write(&root, "agent.txt", "agent\n");
        let view = rig.read("s1").await;
        let file = view.files.iter().find(|f| f.path == "secret.log").unwrap();
        let marked = serde_json::to_value(file)
            .unwrap()
            .get("keptOnRevert")
            .and_then(serde_json::Value::as_bool)
            == Some(true);
        let one = rig.act(with_id(json!({"op":"revert", "sessionId":"s1", "target":{"kind":"file", "path":"secret.log", "blob":file.blob}, "deletePaths":["secret.log"]}), &view)).await;
        let after_one = std::fs::read(root.join("secret.log")).ok();
        let fresh = rig.read("s1").await;
        let all = rig.act(with_id(json!({"op":"revert", "sessionId":"s1", "target":{"kind":"all", "fingerprint":fresh.fingerprint}, "deletePaths":["agent.txt"]}), &fresh)).await;
        let after_all = std::fs::read(root.join("secret.log")).ok();
        let new_exists = root.join("agent.txt").exists();
        rig.finish().await;
        assert!(marked, "{rule}: protected file must be marked");
        assert!(
            one.is_err(),
            "{rule}: reverting the protected file must be refused"
        );
        assert_eq!(after_one.as_deref(), Some(b"person\n".as_slice()));
        assert!(all.is_ok(), "{rule}: revert all: {all:?}");
        assert_eq!(after_all.as_deref(), Some(b"person\n".as_slice()));
        assert!(!new_exists);
    }
}

/// The person's own work is never the chat's change, and nothing in the tab can undo or delete it.
async fn moved_into_a_persons_repo(name: &str, unborn: bool) {
    let rig = Rig::start(name, None).await;
    let first = rig.make("first");
    repo(&first, &[("a.txt", "a\n")]);
    let theirs = rig.make("theirs");
    person_repo(&theirs, unborn);
    rig.put("s1", &first, false);
    rig.before_work("s1").await;
    assert_eq!(rig.read("s1").await.mode, ChangesMode::Git);
    let before = snapshot(&theirs);

    rig.put("s1", &theirs, false);
    let view = rig.read("s1").await;
    // Whatever the tab offers, press all of it.
    let reverted = rig.revert_all("s1", &view).await;
    let after = snapshot(&theirs);

    let mut problems = differences(&before, &after);
    if !view.files.is_empty() {
        let shown: Vec<&str> = view.files.iter().map(|f| f.path.as_str()).collect();
        problems.push(format!("shown as the chat's changes: {shown:?}"));
    }
    rig.finish().await;
    assert!(
        problems.is_empty(),
        "the person's own work was offered or touched (revert all gave {reverted:?}): {problems:#?}"
    );
}

#[tokio::test]
async fn a1_a_chat_moved_into_a_persons_repository_never_offers_their_work() {
    moved_into_a_persons_repo("a1", false).await;
}

#[tokio::test]
async fn a1_the_same_holds_for_a_repository_without_a_commit() {
    moved_into_a_persons_repo("a1-unborn", true).await;
}

/// A fresh copy the agent edits in: its edits are the chat's, and Revert undoes exactly them.
async fn fresh_copy_shows_the_agents_edit(kind: &str) {
    let rig = Rig::start(&format!("a2-{kind}"), None).await;
    let first = chat_in(&rig).await;
    let copy = rig.root.join("copy");
    copy_of(&first, &copy, kind);
    // The agent's own copy is entered in the middle of its turn.
    rig.put("s1", &copy, kind == "enter-mid-turn");
    let start = rig.read("s1").await;
    let clean = snapshot(&copy);
    write(&copy, "agent.txt", "the agent's new file\n");
    write(&copy, "shared.txt", "two\n");
    let view = rig.read("s1").await;
    let reverted = rig.revert_all("s1", &view).await;
    let after = snapshot(&copy);
    rig.finish().await;
    assert!(
        start.mode == ChangesMode::Git && !start.baseline_lost && start.files.is_empty(),
        "{kind}: a fresh copy must start with a review and no changes: {:?} {:?}",
        start.mode,
        paths(&start)
    );
    assert_eq!(
        paths(&view),
        ["agent.txt", "shared.txt"],
        "{kind}: the agent's edits"
    );
    assert!(reverted.is_ok(), "{kind}: revert all: {reverted:?}");
    assert_eq!(differences(&clean, &after), Vec::<String>::new(), "{kind}");
}

#[tokio::test]
async fn a2_a_fresh_copy_on_a_new_branch_shows_the_agents_edit() {
    fresh_copy_shows_the_agents_edit("new-branch").await;
}

#[tokio::test]
async fn a2_a_fresh_copy_on_an_existing_branch_shows_the_agents_edit() {
    fresh_copy_shows_the_agents_edit("existing-branch").await;
}

#[tokio::test]
async fn a2_an_existing_clean_copy_shows_the_agents_edit() {
    fresh_copy_shows_the_agents_edit("existing-copy").await;
}

#[tokio::test]
async fn a2_a_copy_the_agent_enters_in_its_first_turn_shows_its_edit() {
    fresh_copy_shows_the_agents_edit("enter-mid-turn").await;
}

/// A copy that already holds the person's own work. Before the agent worked, that work is the starting point;
/// after, nobody can tell whose it is, so nothing can be reverted until the person starts reviewing from now.
async fn dirty_copy(worked: bool) {
    let rig = Rig::start(&format!("a2-dirty-{worked}"), None).await;
    let first = chat_in(&rig).await;
    let copy = rig.root.join("copy");
    copy_of(&first, &copy, "existing-branch");
    write(&copy, "README.md", "readme, edited by the person\n");
    write(&copy, "notes.txt", "the person's notes\n");
    rig.put("s1", &copy, worked);
    let view = rig.read("s1").await;
    let theirs = snapshot(&copy);
    let refused = rig.revert_all("s1", &view).await;
    let kept = snapshot(&copy);
    let mut problems = differences(&theirs, &kept);
    if worked {
        if !view.baseline_lost {
            problems.push(format!("not marked unknown, shows {:?}", paths(&view)));
        }
        if refused.is_ok() {
            problems.push("revert all was accepted".into());
        }
        // The person starts reviewing from now: a review of the files as they are.
        let started = rig
            .act(json!({"op": "restart", "sessionId": "s1"}))
            .await
            .unwrap();
        if started.baseline_lost || !started.files.is_empty() {
            problems.push(format!("restart shows {:?}", paths(&started)));
        }
    } else if !view.files.is_empty() {
        problems.push(format!("shows the person's work: {:?}", paths(&view)));
    }
    write(&copy, "agent.txt", "the agent's new file\n");
    let after_edit = rig.read("s1").await;
    let mut shown = paths(&after_edit);
    shown.retain(|p| *p == "agent.txt");
    if shown != ["agent.txt"] {
        problems.push(format!(
            "the agent's edit is not shown: {:?}",
            paths(&after_edit)
        ));
    }
    let reverted = rig.revert_all("s1", &after_edit).await;
    problems.extend(
        differences(&theirs, &snapshot(&copy))
            .into_iter()
            .filter(|p| !p.ends_with("agent.txt")),
    );
    rig.finish().await;
    assert!(
        problems.is_empty(),
        "worked={worked}: (revert all after the agent's edit gave {reverted:?}): {problems:#?}"
    );
}

#[tokio::test]
async fn a2_a_copy_with_the_persons_work_before_any_agent_work_starts_from_it() {
    dirty_copy(false).await;
}

#[tokio::test]
async fn a2_a_copy_with_unattributable_work_offers_no_revert() {
    dirty_copy(true).await;
}

/// The moved chat's pending Keep, Revert and Revert all (paused before they act) are out of date after the move,
/// although the same file, hunk and fingerprint are in the new folder too.
async fn paused_action_after_a_move(action: &str, with_review_id: bool) {
    let (pause, release) = Pause::new("act");
    let rig = Arc::new(
        Rig::start(
            &format!("a3-{action}-{with_review_id}"),
            Some(pause.clone()),
        )
        .await,
    );
    let first = chat_in(&rig).await;
    let other = rig.make("other");
    repo(
        &other,
        &[("shared.txt", "one\n"), ("README.md", "readme\n")],
    );
    write(&first, "shared.txt", "two\n");
    let seen = rig.read("s1").await;
    let file = &seen.files[0];
    let request = match action {
        "keep" => json!({"op": "keep", "sessionId": "s1",
            "target": {"kind": "file", "path": "shared.txt", "blob": file.blob}}),
        "revert" => json!({"op": "revert", "sessionId": "s1", "deletePaths": [],
            "target": {"kind": "file", "path": "shared.txt", "blob": file.blob}}),
        _ => json!({"op": "revert", "sessionId": "s1", "deletePaths": [],
            "target": {"kind": "all", "fingerprint": seen.fingerprint}}),
    };
    let request = if with_review_id {
        with_id(request, &seen)
    } else {
        request
    };
    pause.arm();
    let pending = {
        let rig = rig.clone();
        let request = request.clone();
        tokio::spawn(async move { rig.act(request).await })
    };
    pause.paused(|| pending.is_finished()).await;
    assert!(pause.reached.load(std::sync::atomic::Ordering::SeqCst));
    // Move without first reading the new review: the pending action must not touch the old folder.
    rig.put("s1", &other, false);
    let (before_first, before_other) = (snapshot(&first), snapshot(&other));
    release.send(()).unwrap();
    let outcome = pending.await.unwrap();
    let mut problems = differences(&before_first, &snapshot(&first));
    problems.extend(differences(&before_other, &snapshot(&other)));
    let there = rig.read("s1").await;
    write(&other, "shared.txt", "two\n");
    let same = rig.read("s1").await;
    let (before_first, before_other) = (snapshot(&first), snapshot(&other));
    // A client that reconnects after the move sends the same request again (with the id it had).
    let again = if with_review_id {
        Some(rig.act(request).await)
    } else {
        None
    };
    let (after_first, after_other) = (snapshot(&first), snapshot(&other));
    problems.extend(differences(&before_first, &after_first));
    problems.extend(differences(&before_other, &after_other));
    let out_of_date =
        |r: &Result<ChangesView, CoreError>| r.as_ref().is_err_and(|e| e.code == ErrorCode::Stale);
    if !out_of_date(&outcome) {
        problems.push(format!(
            "the pending action was not refused as out of date: {:?}",
            outcome.as_ref().map(|_| ())
        ));
    }
    if let Some(again) = &again
        && !out_of_date(again)
    {
        problems.push(format!(
            "the old request sent again was not refused: {:?}",
            again.as_ref().map(|_| ())
        ));
    }
    if paths(&same) != paths(&seen) || same.fingerprint != seen.fingerprint {
        problems.push(format!(
            "the new folder does not hold the same change: {:?} / {:?}",
            paths(&same),
            paths(&there)
        ));
    }
    Arc::into_inner(rig).unwrap().finish().await;
    assert!(
        problems.is_empty(),
        "{action} (review id sent: {with_review_id}): {problems:#?}"
    );
}

#[tokio::test]
async fn a3_a_paused_keep_is_out_of_date_after_the_move() {
    paused_action_after_a_move("keep", false).await;
    paused_action_after_a_move("keep", true).await;
}

#[tokio::test]
async fn a3_a_paused_revert_is_out_of_date_after_the_move() {
    paused_action_after_a_move("revert", false).await;
    paused_action_after_a_move("revert", true).await;
}

#[tokio::test]
async fn a3_a_paused_revert_all_is_out_of_date_after_the_move() {
    paused_action_after_a_move("revert-all", false).await;
    paused_action_after_a_move("revert-all", true).await;
}

/// A refresh that read the session before it moved cannot move the review back (and the new review stays).
#[tokio::test]
async fn a4_a_refresh_that_started_before_the_move_does_not_replace_the_new_review() {
    let (pause, release) = Pause::new("refresh");
    let rig = Rig::start("a4-refresh", Some(pause.clone())).await;
    let first = chat_in(&rig).await;
    write(&first, "shared.txt", "two\n");
    let _ = rig.read("s1").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let other = rig.make("other");
    repo(&other, &[("shared.txt", "one\n")]);
    pause.arm();
    let shared = rig.core.shared.clone();
    let stale = tokio::spawn(async move { crate::changes::refresh_and_emit(&shared, "s1").await });
    pause.paused(|| stale.is_finished()).await;
    rig.put("s1", &other, false);
    let moved = rig.read("s1").await;
    release.send(()).unwrap();
    stale.await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    // Looked at before anything reads the session again (a read would put the review right again).
    let tracker = rig.core.shared.changes.tracker("s1").unwrap();
    let folder = tracker.lock_or_recover().folder.clone();
    let now = rig.read("s1").await;
    rig.finish().await;
    assert_eq!(
        folder, other,
        "a refresh of the old folder moved the review back"
    );
    assert_eq!(
        review_id(&moved),
        review_id(&now),
        "the new review was replaced"
    );
}

/// A baseline of the new folder that is still being written when the agent starts to work is not a starting
/// point: the review becomes unknown and read only, and nothing is reverted.
#[tokio::test]
async fn a4_a_late_baseline_after_the_agent_started_cannot_become_the_review() {
    let (pause, release) = Pause::new("install");
    let mut rig = Rig::start("a4-late", Some(pause.clone())).await;
    let _first = chat_in(&rig).await;
    let theirs = rig.make("theirs");
    person_repo(&theirs, false);
    let before = snapshot(&theirs);
    pause.arm();
    rig.put("s1", &theirs, false);
    let reader = rig.core.shared.clone();
    let late = tokio::spawn(async move {
        crate::changes::refresh_and_emit(&reader, "s1").await;
    });
    pause.paused(|| late.is_finished()).await;
    // The agent starts while the baseline waits, and edits a file.
    rig.put("s1", &theirs, true);
    write(&theirs, "agent.txt", "the agent's first edit\n");
    release.send(()).unwrap();
    late.await.unwrap();
    let view = rig.read("s1").await;
    let refused = rig.revert_all("s1", &view).await;
    let mut problems: Vec<String> = Vec::new();
    if !view.baseline_lost {
        problems.push(format!(
            "a late baseline became the review: {:?}",
            paths(&view)
        ));
    }
    if refused.is_ok() {
        problems.push("revert all was accepted".into());
    }
    let after = snapshot(&theirs);
    problems.extend(
        differences(&before, &after)
            .into_iter()
            .filter(|p| !p.ends_with("agent.txt")),
    );
    // Restarting the app twice shows the same: the unknown review is not turned into a Git review.
    for round in 0..2 {
        rig.restart_app(None).await;
        rig.put("s1", &theirs, true);
        let again = rig.read("s1").await;
        if again.mode == ChangesMode::Git && !again.baseline_lost && review_id(&again).is_some() {
            problems.push(format!(
                "after restart {round}: a review that can be reverted: {:?}",
                paths(&again)
            ));
        }
    }
    rig.finish().await;
    assert!(problems.is_empty(), "{problems:#?}");
}

/// The saved review of the new folder is the one the app finds again after restarts.
#[tokio::test]
async fn a4_the_saved_review_of_the_new_folder_survives_two_restarts() {
    let mut rig = Rig::start("a4-restarts", None).await;
    let _first = chat_in(&rig).await;
    let theirs = rig.make("theirs");
    person_repo(&theirs, false);
    rig.put("s1", &theirs, false);
    let view = rig.read("s1").await;
    write(&theirs, "agent.txt", "the agent's edit\n");
    let edited = rig.read("s1").await;
    let mut problems: Vec<String> = Vec::new();
    for round in 0..2 {
        rig.restart_app(None).await;
        rig.put("s1", &theirs, true);
        let again = rig.read("s1").await;
        if again.baseline_at_ms != view.baseline_at_ms
            || paths(&again) != paths(&edited)
            || again.baseline_lost
        {
            problems.push(format!(
                "after restart {round}: {:?} lost={} at {:?} (was {:?})",
                paths(&again),
                again.baseline_lost,
                again.baseline_at_ms,
                view.baseline_at_ms
            ));
        }
    }
    rig.finish().await;
    assert!(problems.is_empty(), "{problems:#?}");
}

/// Keep and Revert name the review they act on: a wrong id is out of date, the right one acts, and a restart
/// makes the old id out of date.
#[tokio::test]
async fn a3_the_review_id_names_the_review_and_a_restart_replaces_it() {
    let rig = Rig::start("a3-id", None).await;
    let first = chat_in(&rig).await;
    write(&first, "shared.txt", "two\n");
    let seen = rig.read("s1").await;
    let Some(id) = review_id(&seen) else {
        rig.finish().await;
        panic!("the view of a review that can be kept names it");
    };
    let keep = |id: &str| {
        json!({"op": "keep", "sessionId": "s1", "reviewId": id,
            "target": {"kind": "all", "fingerprint": seen.fingerprint}})
    };
    let wrong = rig.act(keep("review-not-this-one")).await;
    let right = rig.act(keep(&id)).await;
    let restarted = rig
        .act(json!({"op": "restart", "sessionId": "s1"}))
        .await
        .unwrap();
    let new_id = review_id(&restarted);
    let old = rig.act(keep(&id)).await;
    rig.finish().await;
    assert!(
        wrong.as_ref().is_err_and(|e| e.code == ErrorCode::Stale),
        "a wrong id: {:?}",
        wrong.map(|_| ())
    );
    assert!(right.is_ok(), "the right id: {:?}", right.map(|_| ()));
    assert!(new_id.is_some() && new_id.as_deref() != Some(id.as_str()));
    assert!(
        old.as_ref().is_err_and(|e| e.code == ErrorCode::Stale),
        "the id of a replaced review: {:?}",
        old.map(|_| ())
    );
}

/// A subfolder of the person's repository: only its own work is in the review's scope, and none of it is the
/// chat's.
#[tokio::test]
async fn a5_a_subfolder_of_a_persons_repository_never_offers_their_work() {
    let rig = Rig::start("a5-sub", None).await;
    let _first = chat_in(&rig).await;
    let theirs = rig.make("theirs");
    repo(
        &theirs,
        &[("top.txt", "top\n"), ("sub/inner.txt", "inner\n")],
    );
    write(&theirs, "top.txt", "top, edited\n");
    write(&theirs, "sub/inner.txt", "inner, edited\n");
    write(&theirs, "sub/new.txt", "new in sub\n");
    let sub = theirs.join("sub");
    rig.put("s1", &sub, false);
    let before = snapshot(&theirs);
    let view = rig.read("s1").await;
    let reverted = rig.revert_all("s1", &view).await;
    let after = snapshot(&theirs);
    rig.finish().await;
    let mut problems = differences(&before, &after);
    if !view.files.is_empty() {
        problems.push(format!("shown as the chat's changes: {:?}", paths(&view)));
    }
    assert!(
        problems.is_empty(),
        "(revert all gave {reverted:?}) {problems:#?}"
    );
}

/// A folder without git: no review of the old repository follows, and nothing is reverted anywhere.
#[tokio::test]
async fn a5_a_folder_without_git_has_no_git_review_and_changes_nothing() {
    let rig = Rig::start("a5-plain", None).await;
    let first = chat_in(&rig).await;
    write(&first, "shared.txt", "two\n");
    let seen = rig.read("s1").await;
    let plain = rig.make("plain");
    write(&plain, "mine.txt", "mine\n");
    rig.put("s1", &plain, false);
    let (before_first, before_plain) = (snapshot(&first), snapshot(&plain));
    let view = rig.read("s1").await;
    let reverted = rig.revert_all("s1", &seen).await;
    let mut problems = differences(&before_first, &snapshot(&first));
    problems.extend(differences(&before_plain, &snapshot(&plain)));
    rig.finish().await;
    assert_ne!(
        view.mode,
        ChangesMode::Git,
        "a folder without git has no git review"
    );
    assert!(reverted.is_err(), "the old review's revert was accepted");
    assert!(problems.is_empty(), "{problems:#?}");
}

/// The chat's own data folder cannot be used: the moved chat gets no review and nothing is reverted (never a
/// fallback to HEAD).
#[tokio::test]
async fn a5_unusable_review_data_never_falls_back_to_head() {
    let rig = Rig::start("a5-damaged", None).await;
    std::fs::create_dir_all(rig.root.join("data/sessions")).unwrap();
    std::fs::write(rig.root.join("data/sessions/s1"), "not a folder").unwrap();
    let first = rig.make("first");
    repo(&first, &[("a.txt", "a\n")]);
    let theirs = rig.make("theirs");
    person_repo(&theirs, false);
    rig.put("s1", &first, false);
    rig.before_work("s1").await;
    rig.put("s1", &theirs, false);
    let before = snapshot(&theirs);
    let view = rig.read("s1").await;
    let reverted = rig.revert_all("s1", &view).await;
    let problems = differences(&before, &snapshot(&theirs));
    rig.finish().await;
    assert_eq!(view.mode, ChangesMode::Unavailable);
    assert!(view.files.is_empty() && reverted.is_err());
    assert!(problems.is_empty(), "{problems:#?}");
}

/// After a restart the saved review belongs to the old folder: the moved chat gets the read-only lost review, never
/// one that can be reverted. (This is what a restart always did; the test keeps it so.)
#[tokio::test]
async fn a4_after_a_restart_a_changed_folder_has_no_review_that_can_be_reverted() {
    let mut rig = Rig::start("a4-restart-moved", None).await;
    let _first = chat_in(&rig).await;
    let theirs = rig.make("theirs");
    person_repo(&theirs, false);
    let before = snapshot(&theirs);
    rig.restart_app(None).await;
    rig.put("s1", &theirs, true);
    let view = rig.read("s1").await;
    let reverted = rig.revert_all("s1", &view).await;
    let problems = differences(&before, &snapshot(&theirs));
    rig.finish().await;
    assert!(view.baseline_lost, "shown as {:?}", paths(&view));
    assert!(reverted.is_err());
    assert!(problems.is_empty(), "{problems:#?}");
}

/// The chat's send does not wait for the new folder's baseline for ever: past the limit the review is unavailable, the
/// work starts, and the baseline that ends later is dropped.
#[tokio::test]
async fn a4_a_send_does_not_wait_for_ever_for_the_new_folders_baseline() {
    let (pause, release) = Pause::new("install");
    let mut rig = Rig::start("a4-send-limit", Some(pause.clone())).await;
    let first = chat_in(&rig).await;
    // The chat's own baseline is saved; from here a baseline may take 300 ms before a send goes on without it.
    rig.set_limit(Duration::from_millis(300));
    rig.restart_app(Some(pause.clone())).await;
    rig.put("s1", &first, false);
    assert_eq!(rig.read("s1").await.mode, ChangesMode::Git);
    let theirs = rig.make("theirs");
    person_repo(&theirs, false);
    let before = snapshot(&theirs);
    pause.arm();
    rig.put("s1", &theirs, false);
    let reader = {
        let shared = rig.core.shared.clone();
        tokio::spawn(async move { crate::changes::refresh_and_emit(&shared, "s1").await })
    };
    pause.paused(|| reader.is_finished()).await;
    // The person sends while the baseline is still being written: the send waits the limit, then goes on.
    rig.before_work("s1").await;
    rig.put("s1", &theirs, true);
    write(&theirs, "agent.txt", "the agent's first edit\n");
    release.send(()).unwrap();
    reader.await.unwrap();
    let view = rig.read("s1").await;
    let reverted = rig.revert_all("s1", &view).await;
    let after = snapshot(&theirs);
    let mut problems: Vec<String> = differences(&before, &after)
        .into_iter()
        .filter(|p| !p.ends_with("agent.txt"))
        .collect();
    if view.mode != ChangesMode::Unavailable {
        problems.push(format!(
            "a late baseline became the review: {:?} {:?}",
            view.mode,
            paths(&view)
        ));
    }
    if reverted.is_ok() {
        problems.push("revert all was accepted".into());
    }
    rig.finish().await;
    assert!(problems.is_empty(), "{problems:#?}");
}
