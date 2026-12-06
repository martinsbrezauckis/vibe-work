//! Project instruction saves: the chats the saved file applies to (the project folder, folders below it, and chats
//! whose folder is unknown) are switched, a chat elsewhere is left alone, and a save keeps its number when the caller
//! is cancelled after the file changed.
use std::path::Path;

use super::{Rig, S1, never_sent, refused, sent_before};
use crate::{
    Command, CommandResult, CoreError, Origin, ProjectInstructionsRequest,
    ProjectInstructionsResult, ProjectsRequest, ProjectsResult,
};

const FILE: &str = "AGENTS.md";

/// A chat that works in `folder` (the stand-in server reports it).
fn at(rig: &Rig, id: &str, folder: &Path) {
    std::fs::create_dir_all(folder).unwrap_or_else(|error| panic!("create chat folder: {error}"));
    std::fs::write(
        rig.home.join(format!("cwd-{id}")),
        folder.to_string_lossy().as_bytes(),
    )
    .unwrap_or_else(|error| panic!("write chat folder: {error}"));
}

pub(super) async fn project(rig: &Rig, folder: &Path) -> String {
    std::fs::create_dir_all(folder)
        .unwrap_or_else(|error| panic!("create project folder: {error}"));
    rig.core
        .register_picked_folder(folder)
        .unwrap_or_else(|error| panic!("register project folder: {error}"));
    let request = ProjectsRequest::Create {
        name: "Example".to_owned(),
        main_folder: Some(folder.to_string_lossy().into_owned()),
    };
    match rig
        .core
        .execute(Origin::Ui, Command::Projects { request })
        .await
        .unwrap_or_else(|error| panic!("create project: {error:?}"))
    {
        CommandResult::Projects {
            result: ProjectsResult::Created { project },
        } => project.id,
        other => panic!("{other:?}"),
    }
}

async fn run(
    core: &crate::Core,
    request: ProjectInstructionsRequest,
) -> Result<ProjectInstructionsResult, CoreError> {
    match core
        .execute(Origin::Ui, Command::ProjectInstructions { request })
        .await?
    {
        CommandResult::ProjectInstructions { result } => Ok(result),
        other => panic!("{other:?}"),
    }
}

fn create(id: &str, folder: &Path, text: &str) -> ProjectInstructionsRequest {
    ProjectInstructionsRequest::Create {
        project_id: id.to_owned(),
        name: FILE.to_owned(),
        expected_folder: folder.to_string_lossy().into_owned(),
        text: text.to_owned(),
    }
}

fn write(id: &str, folder: &Path, text: &str, expected: &str) -> ProjectInstructionsRequest {
    ProjectInstructionsRequest::Write {
        project_id: id.to_owned(),
        name: FILE.to_owned(),
        expected_folder: folder.to_string_lossy().into_owned(),
        text: text.to_owned(),
        expected: expected.to_owned(),
    }
}

fn delete(id: &str, folder: &Path, expected: &str) -> ProjectInstructionsRequest {
    ProjectInstructionsRequest::Delete {
        project_id: id.to_owned(),
        name: FILE.to_owned(),
        expected_folder: folder.to_string_lossy().into_owned(),
        expected: expected.to_owned(),
    }
}

#[tokio::test]
async fn a_project_save_switches_chats_in_the_folder_and_below_it_and_leaves_other_chats_alone() {
    let rig = Rig::new("t14-folders").await;
    let folder = rig.root.join("project");
    at(&rig, "used-in-project", &folder);
    at(&rig, "used-nested", &folder.join("app"));
    at(&rig, "busy-in-project", &folder);
    for id in [
        "used-in-project",
        "used-nested",
        "used-elsewhere",
        "busy-in-project",
        "busy-elsewhere",
    ] {
        rig.attach(id).await;
    }
    let id = project(&rig, &folder).await;
    run(&rig.core, create(&id, &folder, "Build safely.\n"))
        .await
        .unwrap();
    rig.expect_count("session/stop", "used-in-project", 1);
    rig.expect_count("session/stop", "used-nested", 1);
    rig.expect_count("session/stop", "used-elsewhere", 0);
    // A busy chat elsewhere is not refused; a busy chat the file applies to is, with the reason.
    rig.send("busy-elsewhere").await.unwrap();
    refused(rig.send("busy-in-project").await, S1);
    never_sent(&rig.methods("busy-in-project"), "turn/start");
    rig.send("used-nested").await.unwrap();
    assert_eq!(
        rig.count("session/stop", "used-nested"),
        1,
        "the switch is done"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_with_an_unknown_folder_counts_as_affected_by_every_project_save() {
    let rig = Rig::new("t14-unknown").await;
    rig.attach("used-unknown").await;
    // The store no longer knows the chat's folder.
    rig.set_state("used-unknown", &serde_json::json!({"cwd": null}), false);
    let folder = rig.root.join("project");
    let id = project(&rig, &folder).await;
    run(&rig.core, create(&id, &folder, "Build safely.\n"))
        .await
        .unwrap();
    rig.expect_count("session/stop", "used-unknown", 1);
    rig.finish().await;
}

#[tokio::test]
async fn saves_in_two_folders_each_reach_only_their_own_chats() {
    let rig = Rig::new("t14-two-folders").await;
    let (a, b) = (rig.root.join("a"), rig.root.join("b"));
    at(&rig, "used-in-a", &a);
    at(&rig, "used-in-b", &b);
    rig.attach("used-in-a").await;
    rig.attach("used-in-b").await;
    let (id_a, id_b) = (project(&rig, &a).await, project(&rig, &b).await);
    run(&rig.core, create(&id_a, &a, "A\n")).await.unwrap();
    rig.expect_count("session/stop", "used-in-a", 1);
    rig.expect_count("session/stop", "used-in-b", 0);
    run(&rig.core, create(&id_b, &b, "B\n")).await.unwrap();
    rig.expect_count("session/stop", "used-in-a", 1);
    rig.expect_count("session/stop", "used-in-b", 1);
    rig.finish().await;
}

#[tokio::test]
async fn a_project_save_reports_when_the_saved_file_could_not_be_applied() {
    let rig = Rig::new("project-save-reports-apply").await;
    let folder = rig.root.join("project");
    at(&rig, "used-in-project", &folder);
    rig.attach("used-in-project").await;
    let id = project(&rig, &folder).await;
    rig.flag("reject-session-stop");
    let result = run(&rig.core, create(&id, &folder, "Build safely.\n"))
        .await
        .expect("write committed");
    let response = serde_json::to_value(result).unwrap();
    assert_eq!(response["type"], "doc");
    assert_eq!(
        response["apply"]["status"], "failed",
        "saved file must carry the apply failure: {response:?}"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join(FILE)).unwrap(),
        "Build safely.\n"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_rejected_project_write_preserves_the_existing_file() {
    let rig = Rig::new("project-write-rejected").await;
    let folder = rig.root.join("project");
    let id = project(&rig, &folder).await;
    run(&rig.core, create(&id, &folder, "Original\n"))
        .await
        .unwrap();
    let rejected = run(
        &rig.core,
        write(&id, &folder, "Replacement\n", "wrong expected\n"),
    )
    .await;
    assert!(rejected.is_err(), "an outdated review must be refused");
    assert_eq!(
        std::fs::read_to_string(folder.join(FILE)).unwrap(),
        "Original\n"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_project_save_is_returned_as_saved_when_switching_a_chat_fails() {
    let rig = Rig::new("project-switch-fails").await;
    let folder = rig.root.join("project");
    at(&rig, "used-in-project", &folder);
    rig.attach("used-in-project").await;
    let id = project(&rig, &folder).await;
    rig.flag("reject-session-stop");
    let saved = run(&rig.core, create(&id, &folder, "Build safely.\n"))
        .await
        .expect("the file was saved, so the command did not fail");
    assert!(matches!(saved, ProjectInstructionsResult::Doc { .. }));
    assert_eq!(
        std::fs::read_to_string(folder.join(FILE)).unwrap(),
        "Build safely.\n"
    );
    // The chat keeps its older number: its next message switches it.
    rig.unflag("reject-session-stop");
    rig.send("used-in-project").await.unwrap();
    sent_before(
        &rig.methods("used-in-project"),
        "session/stop",
        "turn/start",
    );
    rig.finish().await;
}

fn cancelled_after_the_change(kind: &str) {
    // Keep the save's blocking closure from finishing inside its first poll.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap_or_else(|error| panic!("start cancellation test runtime: {error}"))
        .block_on(check_cancelled_save(kind));
}

async fn check_cancelled_save(kind: &str) {
    let rig = Rig::new(&format!("t15-{kind}")).await;
    let folder = rig.root.join("project");
    at(&rig, "used-in-project", &folder);
    let id = project(&rig, &folder).await;
    if kind != "create" {
        // The file to write or delete exists; with no chat open this save needs no switch.
        run(&rig.core, create(&id, &folder, "Build safely.\n"))
            .await
            .unwrap_or_else(|error| panic!("create instructions: {error:?}"));
    }
    rig.attach("used-in-project").await;
    // The save is cancelled right after its file changed, before Apply did anything: the future is driven by hand and
    // dropped at the wake that follows the change. The chat's send lock is held too, so a late Apply could not switch.
    let held = rig.core.shared.plugin_refresh.lock("used-in-project").await;
    let request = match kind {
        "create" => create(&id, &folder, "Build safely.\n"),
        "write" => write(&id, &folder, "Build very safely.\n", "Build safely.\n"),
        _ => delete(&id, &folder, "Build safely.\n"),
    };
    let (release, wait_for_poll) = tokio::sync::oneshot::channel::<()>();
    let (entered, wait_for_worker) = tokio::sync::oneshot::channel();
    let worker = tokio::task::spawn_blocking(move || {
        assert!(entered.send(()).is_ok(), "the test stopped before polling");
        let _ = wait_for_poll.blocking_recv();
    });
    assert!(
        wait_for_worker.await.is_ok(),
        "the blocking worker must start"
    );
    let before = rig.core.shared.channels.instruction_last();
    let file = folder.join(FILE);
    super::cancelled_after(
        run(&rig.core, request),
        || drop(release),
        || {
            rig.core.shared.channels.instruction_last() > before
                && match kind {
                    "create" => file.exists(),
                    "write" => std::fs::read_to_string(&file)
                        .is_ok_and(|text| text == "Build very safely.\n"),
                    _ => !file.exists(),
                }
        },
    )
    .await;
    worker
        .await
        .unwrap_or_else(|error| panic!("the blocking worker failed: {error}"));
    assert_eq!(
        rig.core.shared.channels.instruction_last(),
        before + 1,
        "the file mutation must take its number before Apply"
    );
    drop(held);
    rig.expect_count("session/stop", "used-in-project", 0);
    // The caller is gone and Apply never ran, but the save has its number: the next message switches the chat.
    rig.send("used-in-project")
        .await
        .unwrap_or_else(|error| panic!("send after cancellation: {error:?}"));
    let methods = rig.methods("used-in-project");
    sent_before(&methods, "session/stop", "turn/start");
    rig.expect_count("session/stop", "used-in-project", 1);
    rig.finish().await;
}

#[test]
fn a_cancelled_create_keeps_its_number() {
    cancelled_after_the_change("create");
}

#[test]
fn a_cancelled_write_keeps_its_number() {
    cancelled_after_the_change("write");
}

#[test]
fn a_cancelled_delete_keeps_its_number() {
    cancelled_after_the_change("delete");
}

#[tokio::test]
async fn a_personal_save_without_apply_still_switches_the_chat_before_its_next_message() {
    let rig = Rig::new("t15-personal").await;
    rig.attach("used-open").await;
    rig.save().await;
    rig.send("used-open").await.unwrap();
    sent_before(&rig.methods("used-open"), "session/stop", "turn/start");
    rig.finish().await;
}

#[tokio::test]
async fn linked_main_folder_create_saves_the_real_folder() {
    let rig = Rig::new("linked-create").await;
    let real = rig.root.canonicalize().unwrap().join("real");
    std::fs::create_dir(&real).unwrap();
    let alias = rig.root.join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();

    let id = project(&rig, &alias).await;
    assert_instruction_folder(&rig, &id, &real).await;
    rig.finish().await;
}

#[tokio::test]
async fn linked_main_folder_set_saves_the_real_folder() {
    let rig = Rig::new("linked-set").await;
    let real = rig.root.canonicalize().unwrap().join("real");
    let id = project(&rig, &real).await;
    let other = real.join("second");
    std::fs::create_dir(&other).unwrap();
    let alias = rig.root.join("alias");
    std::os::unix::fs::symlink(&other, &alias).unwrap();

    let request = ProjectsRequest::SetFolder {
        project_id: id.clone(),
        folder: Some(alias.to_str().unwrap().to_owned()),
    };
    rig.core
        .execute(Origin::DebugApi, Command::Projects { request })
        .await
        .unwrap();
    assert_instruction_folder(&rig, &id, &other).await;
    rig.finish().await;
}

#[tokio::test]
async fn linked_main_folder_refuses_a_target_known_only_by_its_alias() {
    let rig = Rig::new("linked-refused").await;
    let outside = tempfile::tempdir().unwrap();
    let alias = rig.root.join("alias");
    std::os::unix::fs::symlink(outside.path(), &alias).unwrap();
    rig.core.shared.names.note_listing(&[serde_json::json!({
        "id": "known-chat",
        "cwd": alias,
    })]);

    let request = ProjectsRequest::Create {
        name: "Outside".to_owned(),
        main_folder: Some(alias.to_str().unwrap().to_owned()),
    };
    let error = rig
        .core
        .execute(Origin::Ui, Command::Projects { request })
        .await
        .unwrap_err();
    assert_eq!(error.code, crate::ErrorCode::Denied);
    rig.finish().await;
}

#[tokio::test]
async fn linked_main_folder_load_only_resolves_admitted_targets() {
    let outside = tempfile::tempdir().unwrap();
    let rig = Rig::with_setup("linked-load", None, |root| {
        let real = root.canonicalize().unwrap().join("allowed");
        std::fs::create_dir(&real).unwrap();
        let alias = root.join("alias");
        let escape = root.join("escape");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        std::os::unix::fs::symlink(outside.path(), &escape).unwrap();
        let store = vw_projects::ProjectStore::open(Some(root.join("projects")));
        store
            .update(|state| {
                for (name, folder) in [("Direct", real), ("Alias", alias), ("Escape", escape)] {
                    state.create(name, folder.to_str(), vw_projects::now_ms())?;
                }
                Ok(())
            })
            .unwrap();
    })
    .await;

    let saved = vw_projects::ProjectStore::open(Some(rig.root.join("projects")));
    let real = rig.root.canonicalize().unwrap().join("allowed");
    let escape = rig.root.join("escape");
    let (alias_id, refused_id) = saved.read(|state| {
        let projects = state.projects();
        let allowed = projects.iter().find(|p| p.name == "Alias").unwrap();
        let refused = projects.iter().find(|p| p.name == "Escape").unwrap();
        assert_eq!(allowed.main_folder.as_deref(), real.to_str());
        assert_eq!(refused.main_folder.as_deref(), escape.to_str());
        (allowed.id.clone(), refused.id.clone())
    });
    assert_instruction_folder(&rig, &alias_id, &real).await;
    assert_unavailable_folder(&rig, &refused_id).await;
    rig.finish().await;
}

#[tokio::test]
async fn linked_main_folder_migrates_when_the_real_folder_is_picked() {
    let outside = tempfile::tempdir().unwrap();
    let real = outside.path().canonicalize().unwrap();
    let (rig, id) = rig_with_legacy_alias("linked-picked-later", &real).await;
    assert_unavailable_folder(&rig, &id).await;
    rig.core.register_picked_folder(&real).unwrap();
    assert_migrated_folder(&rig, &id, &real).await;
    rig.finish().await;
}

#[tokio::test]
async fn linked_main_folder_migrates_when_a_chat_in_the_real_folder_is_known() {
    let outside = tempfile::tempdir().unwrap();
    let real = outside.path().canonicalize().unwrap();
    let (rig, id) = rig_with_legacy_alias("linked-chat-later", &real).await;
    assert_unavailable_folder(&rig, &id).await;
    at(&rig, "known-chat", &real);
    rig.attach("known-chat").await;
    assert!(rig.core.is_session_folder(real.to_str().unwrap()));
    assert_migrated_folder(&rig, &id, &real).await;
    rig.finish().await;
}

async fn rig_with_legacy_alias(name: &str, real: &Path) -> (Rig, String) {
    let mut id = String::new();
    let rig = Rig::with_setup(name, None, |root| {
        let alias = root.join("alias");
        std::os::unix::fs::symlink(real, &alias)
            .unwrap_or_else(|error| panic!("link the legacy main folder: {error}"));
        let store = vw_projects::ProjectStore::open(Some(root.join("projects")));
        id = store
            .update(|state| {
                let project = state.create("Legacy", alias.to_str(), vw_projects::now_ms())?;
                state.move_sessions(&["known-chat".to_owned()], Some(&project.id), |_| true)?;
                Ok(project)
            })
            .unwrap_or_else(|error| panic!("seed the legacy main folder: {error}"))
            .0
            .id;
    })
    .await;
    (rig, id)
}

async fn assert_unavailable_folder(rig: &Rig, project_id: &str) {
    let result = run(
        &rig.core,
        ProjectInstructionsRequest::List {
            project_id: project_id.to_owned(),
        },
    )
    .await;
    let Err(error) = result else {
        panic!("expected the linked folder to be refused, got {result:?}");
    };
    assert_eq!(error.server_code.as_deref(), Some("folderUnavailable"));
}

async fn assert_migrated_folder(rig: &Rig, project_id: &str, real: &Path) {
    let saved = vw_projects::ProjectStore::open(Some(rig.root.join("projects")));
    saved.read(|state| {
        let Some(project) = state.project(project_id) else {
            panic!("saved project {project_id} is missing");
        };
        assert_eq!(project.main_folder.as_deref(), real.to_str());
    });
    assert_instruction_folder(rig, project_id, real).await;
}

async fn assert_instruction_folder(rig: &Rig, project_id: &str, real: &Path) {
    let list = run(
        &rig.core,
        ProjectInstructionsRequest::List {
            project_id: project_id.to_owned(),
        },
    )
    .await;
    assert!(
        matches!(&list, Ok(ProjectInstructionsResult::List { folder, .. }) if real.to_str() == Some(folder.as_str())),
        "expected the saved folder {}, got {list:?}",
        real.display()
    );
}
