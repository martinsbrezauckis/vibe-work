//! The continuation guard keeps a managed repository copy associated with its session: the session's stored folder
//! determines the project context (hooks and command servers). Before `session/continue`, Vibe Work checks for live
//! or retained managed-copy records and refuses a folder-based continuation for their repository. The person can
//! choose the intended chat from the chat list, so its own copy and project settings stay together. The check covers
//! both current and recoverable copies, including those whose folders are absent. These tests exercise that refusal
//! before handoff against the record layout from the pinned Vibe 3.1.5 source.
//!
//! The copy records are Vibe's: `<VIBE_HOME>/worktrees/.claims/<bucket>/<name>/{record,recovery}.json`, each with the
//! repository's root in `repo_root` (`core/git/worktree/record.py`).

use serde_json::{Value, json};

use super::test_server::Rig;
use crate::{Command, ErrorCode, Origin};

const CODE: &str = "projectCommandServerContinueTarget";

/// Vibe's record of one managed copy of `repo_root`, written the way Vibe writes it.
fn claim(rig: &Rig, name: &str, file: &str, repo_root: &std::path::Path) {
    let dir = rig
        .root
        .join("vibe/worktrees/.claims/bucket-123456789abc")
        .join(name);
    std::fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("fixture: {error:?}"));
    let body = json!({"name": name, "branch": "vw/x", "repo_root": repo_root});
    std::fs::write(dir.join(file), body.to_string())
        .unwrap_or_else(|error| panic!("fixture: {error:?}"));
}

fn continue_in(folder: &std::path::Path) -> Value {
    json!({"agentConfig": {"cwd": folder}})
}

async fn admitted(rig: &Rig, method: &str, params: &Value) -> Result<(), crate::CoreError> {
    crate::project_mcp::admit(&rig.core.shared, method, params).await
}

async fn reaches_vibe(rig: &Rig, params: Value) -> bool {
    let before = rig.sent("session/continue");
    let _ = rig
        .core
        .execute(
            Origin::DebugApi,
            Command::Call {
                method: "session/continue".to_owned(),
                params,
                confirmation_token: None,
            },
        )
        .await;
    rig.sent("session/continue") > before
}

fn assert_refused(error: &crate::CoreError, what: &str) {
    // Keep diagnostics to fixture labels and typed error codes.
    assert_eq!(error.code, ErrorCode::Denied, "{what}");
    assert!(
        error.server_code.as_deref() == Some(CODE),
        "{what}: unexpected server code"
    );
    assert!(
        error.message.contains("chat list"),
        "{what}: the refusal does not say what to do"
    );
}

#[tokio::test]
async fn a_continue_in_a_repository_with_a_retained_or_live_copy_is_refused_before_vibe_is_asked() {
    for file in ["recovery.json", "record.json"] {
        let rig = Rig::new(&format!("continue-target-{}", file.replace('.', "-"))).await;
        let params = continue_in(&rig.root);
        // Control: with no copy of the repository the same request is admitted and reaches Vibe.
        admitted(&rig, "session/continue", &params).await.unwrap();
        assert!(reaches_vibe(&rig, params.clone()).await, "{file}: control");
        claim(&rig, "wt-1", file, &rig.root);
        // The repository's root, and a folder inside it (Vibe matches a chat stored below the asked folder).
        for (case, folder) in [
            ("repository", rig.root.clone()),
            ("nested folder", rig.root.join("sub/deeper")),
        ] {
            let params = continue_in(&folder);
            let error = admitted(&rig, "session/continue", &params)
                .await
                .expect_err(&format!("{file}: a continue in the {case} was admitted"));
            assert_refused(&error, file);
            let before = rig.sent("session/continue");
            assert!(
                !reaches_vibe(&rig, params).await,
                "{file}: {case} reached Vibe"
            );
            assert_eq!(rig.sent("session/continue"), before);
        }
        assert_eq!(rig.core.shared.channels.open_channels().len(), 1);
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_continue_is_refused_through_a_link_to_the_repository_and_with_the_workdir_spelling() {
    let rig = Rig::new("continue-target-forms").await;
    claim(&rig, "wt-1", "recovery.json", &rig.root);
    let link = rig.root.join("link");
    std::os::unix::fs::symlink(&rig.root, &link).unwrap();
    for (case, params) in [
        ("linked folder", continue_in(&link.join("sub"))),
        (
            "workdir spelling",
            json!({"agentConfig": {"workdir": rig.root}}),
        ),
    ] {
        let error = admitted(&rig, "session/continue", &params)
            .await
            .expect_err(&format!("{case} was admitted"));
        assert_refused(&error, case);
    }
    rig.finish().await;
}

/// Pinned Vibe 3.1.5 resolves `..` by name even where the folder does not exist (`_cwd_matcher`, non-strict
/// `Path.resolve()`), while the file system fails the whole path at the missing part. The check reads the folder the
/// way the neighbouring project check does (`project_mcp::views`: as written, canonical, as Vibe resolves it), for the
/// asked folder and for the repository's root in each record.
#[tokio::test]
async fn a_dot_dot_through_a_missing_folder_is_read_where_vibe_reads_it() {
    let rig = Rig::new("continue-target-dotdot").await;
    claim(&rig, "wt-1", "recovery.json", &rig.root);
    let name = rig.root.file_name().unwrap_or_default().to_owned();
    let missing = std::path::Path::new("/missing-vw-continue-target");
    for (case, folder) in [
        // Vibe resolves both to the repository's root or a folder in it; the file system cannot.
        missing
            .join("..")
            .join(rig.root.strip_prefix("/").unwrap_or(&rig.root)),
        missing
            .join("..")
            .join(rig.root.strip_prefix("/").unwrap_or(&rig.root))
            .join("sub"),
        rig.root.join("missing/../sub/missing/.."),
        rig.root.join("missing/../.."),
        // Relative to the default folder, which is the repository's root here.
        std::path::PathBuf::from("missing/../sub"),
        std::path::PathBuf::from(format!("../{}/sub", name.to_string_lossy())),
    ]
    .into_iter()
    .enumerate()
    {
        let params = continue_in(&folder);
        let error = admitted(&rig, "session/continue", &params)
            .await
            .expect_err(&format!("folder case {case}: a continue was admitted"));
        assert_refused(&error, &format!("folder case {case}"));
        assert!(
            !reaches_vibe(&rig, params).await,
            "folder case {case} reached Vibe"
        );
    }
    rig.finish().await;
}

#[tokio::test]
async fn a_record_root_with_a_dot_dot_through_a_missing_folder_is_read_like_vibe() {
    let rig = Rig::new("continue-target-record-dotdot").await;
    let written = rig.root.join("missing/..");
    claim(&rig, "wt-1", "recovery.json", &written);
    for (case, folder) in [
        ("repository", rig.root.clone()),
        ("subfolder", rig.root.join("sub")),
    ] {
        let error = admitted(&rig, "session/continue", &continue_in(&folder))
            .await
            .expect_err(&format!("{case}: a continue was admitted"));
        assert_refused(&error, case);
    }
    rig.finish().await;
}

#[tokio::test]
async fn a_copy_of_another_repository_or_another_request_does_not_change_what_is_admitted() {
    let rig = Rig::new("continue-target-others").await;
    let elsewhere = rig.root.join("elsewhere");
    let outside = rig.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    claim(&rig, "wt-1", "recovery.json", &elsewhere);
    // The copy belongs to another repository: a continue here is admitted as before.
    admitted(&rig, "session/continue", &continue_in(&rig.root))
        .await
        .unwrap();
    // A folder next to the repository's root, not inside it, is not matched by Vibe either.
    claim(&rig, "wt-2", "record.json", &rig.root.join("repo"));
    admitted(
        &rig,
        "session/continue",
        &continue_in(&rig.root.join("repository")),
    )
    .await
    .unwrap();
    admitted(&rig, "session/continue", &continue_in(&outside))
        .await
        .unwrap();
    // The other ways to open a chat name the chat or start a new one: they do not depend on the continue pick.
    claim(&rig, "wt-3", "recovery.json", &rig.root);
    for method in ["session/start", "session/fork"] {
        admitted(&rig, method, &continue_in(&rig.root))
            .await
            .unwrap_or_else(|error| panic!("{method}: {error:?}"));
    }
    rig.finish().await;
}

#[tokio::test]
async fn a_copy_record_that_cannot_be_read_refuses_the_continue_rather_than_guessing() {
    let rig = Rig::new("continue-target-unreadable").await;
    let dir = rig
        .root
        .join("vibe/worktrees/.claims/bucket-123456789abc/wt-1");
    std::fs::create_dir_all(&dir).unwrap();
    for broken in ["not json", r#"{"name": "wt-1"}"#, r#"{"repo_root": 5}"#] {
        std::fs::write(dir.join("recovery.json"), broken).unwrap();
        let error = admitted(&rig, "session/continue", &continue_in(&rig.root))
            .await
            .expect_err(&format!("{broken}: the continue was admitted"));
        assert_refused(&error, broken);
    }
    std::fs::remove_file(dir.join("recovery.json")).unwrap();
    // A directory where the record should be is as unreadable.
    std::fs::create_dir(dir.join("record.json")).unwrap();
    let error = admitted(&rig, "session/continue", &continue_in(&rig.root))
        .await
        .expect_err("an unreadable record was passed over");
    assert_refused(&error, "directory");
    rig.finish().await;
}
