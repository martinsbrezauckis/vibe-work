//! The review of a moved chat, case by case: what "exactly the last commit" must mean (no uncommitted work that
//! Revert could change), what happens to an edit arriving during discovery, why a tool result alone cannot
//! make an edited copy writable, and what the banner and "Start reviewing from now" do. Uses the rig of
//! `changes_move_tests`; every test compares every byte before and after.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use super::move_rig::{
    Pause, Rig, chat_in, copy_of, differences, entered, git, paths, repo, snapshot, write,
};
use crate::changes_view::{ChangesMode, ChangesView};

/// Why the review of a moved chat is not known: the reason the banner shows.
const UNKNOWN: &str = "this folder already had changes that may not be this chat's";

/// The chat (it has a turn) moves into `folder`; everything the tab then offers is pressed. Returns what the tab
/// showed, whether "Revert all" was accepted, and what changed on disk.
async fn press(rig: &Rig, folder: &Path) -> (ChangesView, bool, Vec<String>) {
    rig.put("s1", folder, true);
    let before = snapshot(folder);
    let view = rig.read("s1").await;
    let accepted = rig.revert_all("s1", &view).await.is_ok();
    (view, accepted, differences(&before, &snapshot(folder)))
}

fn plain(rig: &Rig, name: &str) -> PathBuf {
    let theirs = rig.make(name);
    repo(
        &theirs,
        &[
            ("keep.txt", "keep\n"),
            ("edit.txt", "one\ntwo\n"),
            ("run.sh", "#!/bin/sh\necho hi\n"),
            ("keepdir/a.txt", "a\n"),
            ("other/b.txt", "b\n"),
        ],
    );
    theirs
}

type Setup = fn(&Path);

fn case(name: &'static str, visible: bool, setup: Setup) -> (&'static str, Setup, bool) {
    (name, setup, visible)
}

/// Each way a folder can hold work, with whether git (or the review's own scan) can see it. A folder with visible
/// work is never offered for Revert; whatever its state, no byte of it may change.
fn cases() -> Vec<(&'static str, Setup, bool)> {
    let all = vec![
        case("staged only", true, |d| {
            write(d, "edit.txt", "one\ntwo\nthree\n");
            git(d, &["add", "edit.txt"]);
        }),
        case("assume-unchanged", true, |d| {
            write(d, "edit.txt", "one\ntwo\nedited\n");
            git(d, &["update-index", "--assume-unchanged", "edit.txt"]);
        }),
        case("skip-worktree", true, |d| {
            write(d, "edit.txt", "one\ntwo\nedited\n");
            git(d, &["update-index", "--skip-worktree", "edit.txt"]);
        }),
        case("intent-to-add", true, |d| {
            write(d, "new.txt", "new\n");
            git(d, &["add", "-N", "new.txt"]);
        }),
        case("line endings", true, |d| {
            write(d, "edit.txt", "one\r\ntwo\r\n");
        }),
        case("rename", true, |d| {
            git(d, &["mv", "keep.txt", "kept.txt"]);
        }),
        case("untracked", true, |d| write(d, "notes.txt", "mine\n")),
        case("deleted", true, |d| {
            std::fs::remove_file(d.join("keep.txt")).unwrap();
        }),
        // Git itself treats these as unchanged or hides them: the review must still change no byte of them.
        case("line endings git converts", false, |d| {
            git(d, &["config", "core.autocrlf", "true"]);
            write(d, "edit.txt", "one\r\ntwo\r\n");
        }),
        case("submodule with work inside", false, |d| {
            let sub = d
                .parent()
                .unwrap()
                .join(format!("sub-{}", d.file_name().unwrap().to_string_lossy()));
            std::fs::create_dir_all(&sub).unwrap();
            repo(&sub, &[("s.txt", "s\n")]);
            git(
                d,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "submodule",
                    "add",
                    "-q",
                    sub.to_str().unwrap(),
                    "subm",
                ],
            );
            git(d, &["commit", "-q", "-m", "submodule"]);
            write(&d.join("subm"), "s.txt", "edited inside the submodule\n");
        }),
        case("nested repository with work", false, |d| {
            let inner = d.join("inner");
            std::fs::create_dir_all(&inner).unwrap();
            repo(&inner, &[("i.txt", "i\n")]);
            write(&inner, "i.txt", "edited in the nested repository\n");
        }),
        case("sparse checkout", false, |d| {
            git(d, &["sparse-checkout", "init", "--cone"]);
            git(d, &["sparse-checkout", "set", "keepdir"]);
        }),
        case("ignored files only", false, |d| {
            write(d, ".gitignore", "ignored.log\nbuild/\n");
            git(d, &["add", ".gitignore"]);
            git(d, &["commit", "-q", "-m", "ignore"]);
            write(d, "ignored.log", "ignored\n");
            write(d, "build/out.bin", "built\n");
        }),
    ];
    #[cfg(unix)]
    let mut all = all;
    #[cfg(unix)]
    {
        all.push(case("mode only", true, |d| {
            set_mode(&d.join("run.sh"), 0o755);
        }));
        all.push(case("a file git cannot read", true, |d| {
            set_mode(&d.join("edit.txt"), 0o000);
        }));
    }
    all
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    permissions.set_mode(mode);
    std::fs::set_permissions(path, permissions).unwrap();
}

#[tokio::test]
async fn a1_exactly_the_last_commit_means_no_work_that_revert_could_change() {
    let mut problems: Vec<String> = Vec::new();
    for (index, (name, setup, visible)) in cases().into_iter().enumerate() {
        let rig = Rig::start(&format!("a1-case-{index}"), None).await;
        let _first = chat_in(&rig).await;
        let theirs = plain(&rig, "theirs");
        setup(&theirs);
        let (view, accepted, touched) = press(&rig, &theirs).await;
        rig.finish().await;
        if !touched.is_empty() {
            problems.push(format!("{name}: Revert all changed bytes: {touched:?}"));
        }
        let offered = view.mode == ChangesMode::Git && !view.baseline_lost;
        if visible && (offered || accepted) {
            problems.push(format!(
                "{name}: offered as the chat's own ({:?}, lost={}, revert accepted={accepted})",
                paths(&view),
                view.baseline_lost
            ));
        }
        eprintln!(
            "CASE {name}: mode={:?} lost={} files={:?} revert-all accepted={accepted}",
            view.mode,
            view.baseline_lost,
            paths(&view)
        );
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// A broken repository is never an unproven fresh one: nothing is offered and nothing changes.
#[tokio::test]
async fn a1_a_repository_that_cannot_be_read_is_never_offered() {
    let rig = Rig::start("a1-broken", None).await;
    let _first = chat_in(&rig).await;
    let theirs = plain(&rig, "theirs");
    std::fs::write(theirs.join(".git/HEAD"), "this is not a reference\n").unwrap();
    let (view, accepted, touched) = press(&rig, &theirs).await;
    rig.finish().await;
    assert_ne!(view.mode, ChangesMode::Git, "{:?}", paths(&view));
    assert!(!accepted && touched.is_empty(), "{touched:?}");
}

/// A change between the comparison with the last commit (`probe`) or the saving of the starting point (`save`) and the
/// looking again: the person's edit becomes part of the starting point and can never be reverted; the agent's
/// edit leaves the starting point unknown (read only); neither is ever a Revert target.
async fn changed_between(point: &'static str, agent: bool) {
    let (pause, release) = Pause::new(point);
    let rig =
        Arc::new(Rig::start(&format!("a1-barrier-{point}-{agent}"), Some(pause.clone())).await);
    let _first = chat_in(&rig).await;
    let other = rig.make("other");
    repo(
        &other,
        &[("shared.txt", "one\n"), ("README.md", "readme\n")],
    );
    pause.arm();
    rig.put("s1", &other, agent);
    let reading = {
        let rig = rig.clone();
        tokio::spawn(async move { rig.read("s1").await })
    };
    pause.paused(|| reading.is_finished()).await;
    write(
        &other,
        "shared.txt",
        "edited between the check and the saved start\n",
    );
    release.send(()).unwrap();
    let during = reading.await.unwrap();
    let view = rig.read("s1").await;
    let before = snapshot(&other);
    let reverted = rig.revert_all("s1", &view).await;
    let touched = differences(&before, &snapshot(&other));
    let mut problems: Vec<String> = Vec::new();
    if agent {
        if !view.baseline_lost {
            problems.push(format!(
                "the agent's edit is revertable: {:?}",
                paths(&view)
            ));
        }
    } else if !view.files.is_empty() || view.baseline_lost {
        problems.push(format!(
            "the person's edit is not part of the starting point: lost={} {:?}",
            view.baseline_lost,
            paths(&view)
        ));
    }
    if !touched.is_empty() {
        problems.push(format!("Revert all changed bytes: {touched:?}"));
    }
    Arc::into_inner(rig).unwrap().finish().await;
    assert!(
        problems.is_empty(),
        "{point}/agent={agent}: (during: lost={} {:?}; revert all gave {reverted:?}) {problems:#?}",
        during.baseline_lost,
        paths(&during)
    );
}

#[tokio::test]
async fn a1_an_edit_between_the_check_and_the_saved_start_is_never_revertable() {
    changed_between("probe", false).await;
    changed_between("probe", true).await;
}

#[tokio::test]
async fn a1_an_edit_between_the_saved_start_and_the_second_look_is_never_revertable() {
    changed_between("save", false).await;
    changed_between("save", true).await;
}

/// The chat has made a copy with its own `enter_worktree` call (or says it has): `history` is what Vibe recorded.
async fn made_a_copy(
    name: &str,
    input: serde_json::Value,
    created: bool,
    status: &str,
    elsewhere: bool,
) -> (ChangesView, bool, Vec<String>) {
    let rig = Rig::start(name, None).await;
    let first = chat_in(&rig).await;
    let copy = rig.root.join("copy");
    copy_of(&first, &copy, "new-branch");
    // The agent already edited in the copy before the app looked at it.
    write(&copy, "agent.txt", "the agent's first edit\n");
    let named = if elsewhere {
        first.clone()
    } else {
        copy.clone()
    };
    let history = vec![entered("e1", &named, input, created, status)];
    rig.put_with("s1", &copy, true, false, history);
    let before = snapshot(&copy);
    let view = rig.read("s1").await;
    let accepted = rig.revert_all("s1", &view).await.is_ok();
    let touched = differences(&before, &snapshot(&copy));
    rig.finish().await;
    (view, accepted, touched)
}

/// A copy already edited when first observed has an unknown starting point; its edit remains visible read-only.
#[tokio::test]
async fn a2_an_already_edited_copy_shows_the_agents_edit_read_only() {
    let (view, accepted, touched) = made_a_copy(
        "a2-typed",
        json!({"name": "side task"}),
        true,
        "completed",
        false,
    )
    .await;
    assert!(view.baseline_lost, "{:?}", paths(&view));
    assert!(view.review_id.is_none());
    assert_eq!(paths(&view), ["agent.txt"]);
    assert!(!accepted);
    assert_eq!(touched, Vec::<String>::new());
}

/// Tool results cannot make already-edited copies writable, including entered or existing copies and failures.
#[tokio::test]
async fn a2_tool_results_do_not_make_an_edited_copy_revertable() {
    let none = json!({});
    let named_path = |at: &Path| json!({"path": at});
    let rows: Vec<(&str, serde_json::Value, bool, &str, bool)> = vec![
        (
            "entered again",
            named_path(Path::new("x")),
            false,
            "completed",
            false,
        ),
        (
            "entered again, created says true",
            named_path(Path::new("x")),
            true,
            "completed",
            false,
        ),
        (
            "existing branch",
            json!({"branch": "topic"}),
            true,
            "completed",
            false,
        ),
        ("did not complete", none.clone(), true, "failed", false),
        (
            "names another folder",
            none.clone(),
            true,
            "completed",
            true,
        ),
        ("created is false", none, false, "completed", false),
    ];
    let mut problems: Vec<String> = Vec::new();
    for (index, (name, input, created, status, elsewhere)) in rows.into_iter().enumerate() {
        let (view, accepted, touched) = made_a_copy(
            &format!("a2-untyped-{index}"),
            input,
            created,
            status,
            elsewhere,
        )
        .await;
        if !view.baseline_lost || accepted || !touched.is_empty() {
            problems.push(format!(
                "{name}: lost={} accepted={accepted} touched={touched:?} shows {:?}",
                view.baseline_lost,
                paths(&view)
            ));
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// One call proves one move: the same entry cannot vouch for a later move back into the copy.
#[tokio::test]
async fn a2_a_replayed_entry_never_counts_twice() {
    let rig = Rig::start("a2-replay", None).await;
    let first = chat_in(&rig).await;
    let copy = rig.root.join("copy");
    copy_of(&first, &copy, "new-branch");
    let other = rig.make("other");
    repo(&other, &[("shared.txt", "one\n")]);
    let history = vec![entered(
        "e1",
        &copy,
        json!({"name": "side task"}),
        true,
        "completed",
    )];
    rig.put_with("s1", &copy, true, false, history.clone());
    let there = rig.read("s1").await;
    rig.put_with("s1", &other, true, false, history.clone());
    let _ = rig.read("s1").await;
    // Back in the copy, now holding work, with the very same history.
    write(&copy, "work.txt", "work that is not the chat's\n");
    rig.put_with("s1", &copy, true, false, history);
    let view = rig.read("s1").await;
    let before = snapshot(&copy);
    let accepted = rig.revert_all("s1", &view).await.is_ok();
    let touched = differences(&before, &snapshot(&copy));
    rig.finish().await;
    assert!(!there.baseline_lost);
    assert!(
        view.baseline_lost && !accepted && touched.is_empty(),
        "{:?}",
        paths(&view)
    );
}

/// The banner's reason is the sentence a restart already gives, and "Start reviewing from now" works while the agent
/// is working: it takes the files as they are and the agent's later edits are the review.
#[tokio::test]
async fn a4_the_unknown_start_can_be_replaced_from_now_while_the_agent_works() {
    let rig = Rig::start("a4-from-now", None).await;
    let first = chat_in(&rig).await;
    let copy = rig.root.join("copy");
    copy_of(&first, &copy, "existing-branch");
    write(&copy, "README.md", "readme, edited by the person\n");
    rig.put_with("s1", &copy, true, true, Vec::new());
    let unknown = rig.read("s1").await;
    let started = rig
        .act(json!({"op": "restart", "sessionId": "s1"}))
        .await
        .unwrap();
    write(&copy, "agent.txt", "the agent's later edit\n");
    let later = rig.read("s1").await;
    let reverted = rig.revert_all("s1", &later).await;
    let kept = std::fs::read_to_string(copy.join("README.md")).unwrap();
    rig.finish().await;
    assert!(unknown.baseline_lost, "{:?}", paths(&unknown));
    assert_eq!(unknown.reason.as_deref(), Some(UNKNOWN));
    assert!(!started.baseline_lost && started.files.is_empty());
    assert_eq!(paths(&later), ["agent.txt"]);
    assert!(reverted.is_ok());
    assert_eq!(kept, "readme, edited by the person\n");
}

/// A file above the review's size limit that the person had before the move: never offered for Revert, never touched.
#[tokio::test]
async fn a5_a_large_untracked_file_in_the_new_folder_is_never_touched() {
    let rig = Rig::start("a5-large", None).await;
    let _first = chat_in(&rig).await;
    let theirs = plain(&rig, "theirs");
    let big = theirs.join("big.bin");
    let size = usize::try_from(vw_changes::LARGE_UNTRACKED).unwrap() + 1024;
    std::fs::write(&big, vec![b'x'; size]).unwrap();
    let (view, accepted, touched) = press(&rig, &theirs).await;
    let kept = std::fs::metadata(&big).map(|m| m.len()).ok();
    rig.finish().await;
    assert!(view.baseline_lost, "{:?}", paths(&view));
    assert!(!accepted && touched.is_empty(), "{touched:?}");
    assert_eq!(kept, Some(size as u64));
}

/// A folder without git that holds the person's `precious.txt`; the chat starts there, the agent writes `agent.txt` and
/// runs `git init` (committing `commit`, when given). Returns what the tab shows after it and what "Revert all" did.
async fn became_a_repository(
    name: &str,
    commit: Option<&[&str]>,
) -> (ChangesView, bool, Vec<String>) {
    let rig = Rig::start(name, None).await;
    let folder = rig.make("plain");
    write(
        &folder,
        "precious.txt",
        "written by the person before the chat\n",
    );
    rig.put("s1", &folder, false);
    rig.before_work("s1").await;
    assert_ne!(rig.read("s1").await.mode, ChangesMode::Git);
    write(&folder, "agent.txt", "the agent's file\n");
    git(&folder, &["init", "-q"]);
    git(&folder, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    if let Some(files) = commit {
        let mut add = vec!["add"];
        add.extend_from_slice(files);
        git(&folder, &add);
        git(&folder, &["commit", "-q", "-m", "first"]);
    }
    rig.put("s1", &folder, true);
    let before = snapshot(&folder);
    let view = rig.read("s1").await;
    let accepted = rig.revert_all("s1", &view).await.is_ok();
    let touched = differences(&before, &snapshot(&folder));
    rig.finish().await;
    (view, accepted, touched)
}

/// The existing "existing edits stay visible" rule, without the loss: the files are listed (read only) and Revert is
/// not offered until the person starts reviewing from now.
#[tokio::test]
async fn a6_a_folder_that_became_a_repository_keeps_the_persons_files_visible_and_safe() {
    for (name, commit) in [("a6-unborn", None), ("a6-some", Some(&["agent.txt"][..]))] {
        let (view, accepted, touched) = became_a_repository(name, commit).await;
        assert!(view.baseline_lost, "{name}: {:?}", paths(&view));
        assert!(
            paths(&view).contains(&"precious.txt"),
            "{name}: not visible: {:?}",
            paths(&view)
        );
        assert!(!accepted && touched.is_empty(), "{name}: {touched:?}");
    }
}

/// The common good case stays usable: the agent commits everything with its `git init`, so the folder is exactly its
/// last commit, the review starts there and the agent's later edit can be reverted.
#[tokio::test]
async fn a6_a_folder_committed_whole_after_git_init_still_reviews_the_agents_edits() {
    let rig = Rig::start("a6-whole", None).await;
    let folder = rig.make("plain");
    write(
        &folder,
        "precious.txt",
        "written by the person before the chat\n",
    );
    rig.put("s1", &folder, false);
    rig.before_work("s1").await;
    git(&folder, &["init", "-q"]);
    git(&folder, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    git(&folder, &["add", "-A"]);
    git(&folder, &["commit", "-q", "-m", "first"]);
    rig.put("s1", &folder, true);
    let start = rig.read("s1").await;
    write(&folder, "agent.txt", "the agent's file\n");
    let view = rig.read("s1").await;
    let reverted = rig.revert_all("s1", &view).await;
    let precious = std::fs::read_to_string(folder.join("precious.txt")).ok();
    let agent_left = folder.join("agent.txt").exists();
    rig.finish().await;
    assert!(
        !start.baseline_lost && start.files.is_empty(),
        "{:?}",
        paths(&start)
    );
    assert_eq!(paths(&view), ["agent.txt"]);
    assert!(reverted.is_ok());
    assert!(!agent_left);
    assert_eq!(
        precious.as_deref(),
        Some("written by the person before the chat\n")
    );
}

#[tokio::test]
async fn large_revert_confirmation_is_bound_to_the_chat_and_consumed_on_failure() {
    use crate::changes_view::{ChangesResult, RevertPrompt};
    use crate::error::ErrorCode;
    use std::io::Write as _;

    let rig = Rig::start("large-confirm", None).await;
    let root = rig.make("repo");
    repo(&root, &[("tracked", "before\n")]);
    for id in ["s1", "s2"] {
        rig.put(id, &root, false);
        rig.before_work(id).await;
    }
    let path = root.join("output.bin");
    std::fs::File::create(&path)
        .unwrap()
        .set_len(21 << 20)
        .unwrap();
    let view = rig.read("s1").await;
    let second = rig.read("s2").await;
    let target = json!({"kind": "file", "path": "output.bin", "blob": view.files[0].blob});
    let prepare = || async {
        let request = serde_json::from_value(super::move_rig::with_id(
            json!({"op": "prepareRevert", "sessionId": "s1", "target": target}),
            &view,
        ))
        .unwrap();
        let ChangesResult::ConfirmDeletes { prompt } =
            rig.core.changes(crate::Origin::Ui, request).await.unwrap()
        else {
            panic!("expected a Revert confirmation");
        };
        prompt
    };
    let request = |session: &str, view: &ChangesView, prompt: &RevertPrompt| {
        super::move_rig::with_id(
            json!({"op": "revert", "sessionId": session, "target": target,
            "deletePaths": prompt.delete_paths, "confirmationId": prompt.confirmation_id}),
            view,
        )
    };

    let wrong_chat = prepare().await;
    assert_eq!(
        rig.act(request("s2", &second, &wrong_chat))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Stale
    );
    assert_eq!(
        rig.act(request("s1", &view, &wrong_chat))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Stale
    );

    let previous = prepare().await;
    let stamp = path.metadata().unwrap().modified().unwrap();
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.write_all(&[1]).unwrap();
    file.set_modified(stamp).unwrap();
    drop(file);
    let current = prepare().await;
    assert_eq!(
        rig.act(request("s1", &view, &previous))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Stale
    );
    assert!(path.exists());
    rig.act(request("s1", &view, &current)).await.unwrap();
    assert!(!path.exists());
    assert_eq!(
        rig.act(request("s1", &view, &current))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Stale
    );
    rig.finish().await;
}

#[tokio::test]
async fn explorer_large_revert_uses_the_folder_confirmation() {
    use crate::error::ErrorCode;
    use crate::{ExplorerRequest as Request, ExplorerResult as Result};
    use std::io::Write as _;

    let rig = Rig::start("explorer-large-confirm", None).await;
    let root = rig.make("repo").canonicalize().unwrap();
    repo(&root, &[("tracked", "before\n")]);
    rig.core.register_picked_folder(&root).unwrap();
    let path = root.join("output.bin");
    let output = std::fs::File::create(&path).unwrap();
    output.set_len(21 << 20).unwrap();
    // Revert keeps a new file whose modified time is more than two seconds older than the review start (it
    // may not be the chat's). A review on a loaded machine can take that long, so the file's age must not
    // depend on the wall clock: a modified time ahead of now is never older than the review.
    output
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(600))
        .unwrap();
    drop(output);
    let folder = root.to_string_lossy().into_owned();
    let Result::Review { head, view } = rig
        .core
        .explore(folder.clone(), Request::Review {})
        .await
        .unwrap()
    else {
        panic!("expected a folder review");
    };
    let prepare = || async {
        let Result::ConfirmDeletes { prompt } = rig
            .core
            .explore(
                folder.clone(),
                Request::PrepareRevert {
                    head: head.clone(),
                    fingerprint: view.fingerprint.clone(),
                },
            )
            .await
            .unwrap()
        else {
            panic!("expected a folder Revert confirmation");
        };
        // An empty list means Revert kept the file as older than the review, which would turn the stale
        // check below into a bare `unwrap_err` on `Ok(Done)`.
        assert!(
            prompt.delete_paths.iter().any(|path| path == "output.bin"),
            "the large file must be offered for deletion: {:?}",
            prompt.delete_paths
        );
        prompt
    };
    let request = |prompt: crate::RevertPrompt| Request::Revert {
        head: head.clone(),
        fingerprint: view.fingerprint.clone(),
        delete_paths: prompt.delete_paths,
        confirmation_id: Some(prompt.confirmation_id),
    };
    let old = prepare().await;
    let stamp = path.metadata().unwrap().modified().unwrap();
    let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.write_all(&[1]).unwrap();
    file.set_modified(stamp).unwrap();
    drop(file);
    let error = rig
        .core
        .explore(folder.clone(), request(old))
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Stale);
    assert!(path.exists());
    let fresh = prepare().await;
    rig.core.explore(folder, request(fresh)).await.unwrap();
    assert!(!path.exists());
    rig.finish().await;
}
