//! Project Settings reads through its real command, with the disposable core and Vibe stand-in.
use std::fmt::Debug;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use vw_agent_tools::hook::Guard;

use super::Rig;
use super::project::project;
use crate::{Command, CoreError, ErrorCode, Origin};

fn checked<T, E: Debug>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|error| panic!("{error:?}"))
}

fn hook(name: &str, command: &str) -> String {
    format!(
        "[[hooks]]\nname = {name:?}\ntype = \"pre_agent\"\ncommand = {}\n",
        checked(serde_json::to_string(command))
    )
}

fn registered_guard(guard: Guard, command: &str) -> String {
    format!(
        "[[hooks]]\nname = {:?}\ntype = {:?}\ncommand = {}\nmatch = \"*\"\nstrict = {}\n",
        guard.hook_name(),
        guard.event(),
        checked(serde_json::to_string(command)),
        guard.event() == "pre_tool"
    )
}

async fn read(
    rig: &Rig,
    origin: Origin,
    id: &str,
    folder: &Path,
    trusted: bool,
) -> Result<Value, CoreError> {
    let command = checked(serde_json::from_value::<Command>(json!({
        "type": "projects",
        "request": {
            "op": "listHooks",
            "projectId": id,
            "expectedFolder": folder,
            "trusted": trusted
        }
    })));
    let reply = rig.core.execute(origin, command).await?;
    Ok(checked(serde_json::to_value(reply))["result"].take())
}

fn commands(reply: &Value, scope: &str) -> Vec<(String, bool)> {
    reply[scope]
        .as_array()
        .unwrap_or_else(|| panic!("missing scope {scope}"))
        .iter()
        .map(|row| {
            assert_eq!(row["event"], "pre_agent");
            assert!(
                row["source"]
                    .as_str()
                    .is_some_and(|path| path.ends_with("hooks.toml"))
            );
            (
                row["command"].as_str().unwrap_or_default().to_owned(),
                row["shadowed"]
                    .as_bool()
                    .unwrap_or_else(|| panic!("missing duplicate state")),
            )
        })
        .collect()
}

#[tokio::test]
async fn hook_inventory_scopes_and_dedup_follow_the_folder_trust_snapshot() {
    let rig = Rig::new("hook-inventory-scopes").await;
    let folder = rig.root.join("project");
    let id = project(&rig, &folder).await;
    let user_config = rig.home.join("hooks.toml");
    let config_dir = folder.join(".vibe");
    let project_config = config_dir.join("hooks.toml");

    let none = checked(read(&rig, Origin::Ui, &id, &folder, false).await);
    assert_eq!(none["type"], "hooks");
    assert_eq!(none["project"], json!([]));
    assert_eq!(none["user"], json!([]));
    assert_eq!(none["managed"], false);

    let user_hooks = hook("same", "sh user-shared.sh") + &hook("other", "sh user-only.sh");
    checked(fs::write(&user_config, &user_hooks));
    let user_only = checked(read(&rig, Origin::Ui, &id, &folder, true).await);
    assert_eq!(user_only["project"], json!([]));
    assert_eq!(
        commands(&user_only, "user"),
        [
            ("sh user-shared.sh".into(), false),
            ("sh user-only.sh".into(), false)
        ]
    );

    let project_hooks =
        hook("project", "sh project-first.sh") + &hook("same", "sh project-shared.sh");
    checked(fs::remove_file(&user_config));
    checked(fs::create_dir(config_dir));
    checked(fs::write(&project_config, &project_hooks));
    let project_only = checked(read(&rig, Origin::Ui, &id, &folder, true).await);
    assert_eq!(project_only["user"], json!([]));
    let project_rows = [
        ("sh project-first.sh".into(), false),
        ("sh project-shared.sh".into(), false),
    ];
    assert_eq!(commands(&project_only, "project"), project_rows);

    checked(fs::write(&user_config, &user_hooks));
    let untrusted = checked(read(&rig, Origin::Ui, &id, &folder, false).await);
    assert_eq!(commands(&untrusted, "project"), project_rows);
    assert_eq!(commands(&untrusted, "user"), commands(&user_only, "user"));
    let trusted = checked(read(&rig, Origin::Ui, &id, &folder, true).await);
    assert_eq!(commands(&trusted, "project"), project_rows);
    assert_eq!(
        commands(&trusted, "user"),
        [
            ("sh user-shared.sh".into(), true),
            ("sh user-only.sh".into(), false)
        ]
    );
    assert!(matches!(
        read(&rig, Origin::Ui, &id, &rig.home, true).await,
        Err(error) if error.code == ErrorCode::Denied
    ));
    assert!(matches!(
        read(&rig, Origin::DebugApi, &id, &folder, true).await,
        Err(error) if error.code == ErrorCode::Denied
    ));
    rig.finish().await;
}

#[tokio::test]
async fn hook_inventory_projects_plain_text_without_execution_or_writes() {
    let managed = registered_guard(Guard::Safety, "/private/managed-binary guard")
        + &registered_guard(Guard::Allowed, "/private/managed-binary managed-after");
    let rig = Rig::with_managed_hooks("hook-inventory-effect", Some(&managed)).await;
    let folder = rig.root.join("project");
    let id = project(&rig, &folder).await;
    let config_dir = folder.join(".vibe");
    checked(fs::create_dir(&config_dir));
    let user_config = rig.home.join("hooks.toml");
    let project_config = config_dir.join("hooks.toml");
    let effect = folder.join("ran-during-read");
    let secret = "sk-proj-abc1234567890abcdef1234";
    let env_value = "fixture-env-value";
    let hostile = format!("sh {secret} <tag> {}\u{202e}", "x".repeat(400));
    let document = hook("hostile", &hostile)
        + &hook("assignment", &format!("UNRELATED={env_value} sh audit.sh"))
        + &hook("would-write", &format!("touch {}", effect.display()))
        + &hook("styled", "./<tag>\u{202e}script.sh")
        + &hook("long", &format!("./{}.sh", "a".repeat(280)));
    // The host mirrors its exact registrations in the personal file.
    checked(fs::write(&user_config, &managed));
    checked(fs::write(&project_config, &document));
    let before_user = checked(checked(fs::metadata(&user_config)).modified());
    let before_project = checked(checked(fs::metadata(&project_config)).modified());
    let reply = checked(read(&rig, Origin::Ui, &id, &folder, false).await);
    assert_eq!(reply["managed"], true);
    assert_eq!(reply["user"], json!([]));
    let shown = commands(&reply, "project");
    assert_eq!(shown.len(), 5);
    assert!(
        shown
            .iter()
            .all(|(command, _)| command.chars().count() <= 160)
    );
    let payload = reply.to_string();
    for hidden in [
        "managed-binary",
        "managed-after",
        secret,
        env_value,
        "<tag>",
        "\u{202e}",
    ] {
        assert!(!payload.contains(hidden));
    }
    assert!(!effect.exists());
    assert_eq!(checked(fs::read_to_string(&user_config)), managed);
    assert_eq!(checked(fs::read_to_string(&project_config)), document);
    assert_eq!(
        checked(checked(fs::metadata(user_config)).modified()),
        before_user
    );
    assert_eq!(
        checked(checked(fs::metadata(project_config)).modified()),
        before_project
    );
    rig.finish().await;
}

#[tokio::test]
async fn hook_inventory_reports_invalid_or_unreadable_inputs() {
    let rig = Rig::new("hook-inventory-errors").await;
    let folder = rig.root.join("project");
    let id = project(&rig, &folder).await;
    let config_dir = folder.join(".vibe");
    checked(fs::create_dir(&config_dir));
    let file = config_dir.join("hooks.toml");
    checked(fs::create_dir(&file));
    assert!(read(&rig, Origin::Ui, &id, &folder, false).await.is_err());
    checked(fs::remove_dir(&file));
    checked(fs::write(&file, "[[hooks]"));
    assert!(read(&rig, Origin::Ui, &id, &folder, true).await.is_err());
    #[cfg(unix)]
    {
        checked(fs::remove_file(&file));
        let other = rig.root.join("elsewhere.toml");
        checked(fs::write(&other, hook("other", "sh other.sh")));
        checked(std::os::unix::fs::symlink(other, file));
        assert!(read(&rig, Origin::Ui, &id, &folder, false).await.is_err());
    }
    rig.finish().await;
}

#[tokio::test]
async fn hook_inventory_keeps_a_project_row_with_a_managed_name_visible() {
    // This is a projection fixture. Neither of the configured text values is executed.
    let rig = Rig::new("hook-inventory-colliding-row").await;
    let folder = rig.root.join("project");
    let id = project(&rig, &folder).await;
    let config_dir = folder.join(".vibe");
    checked(fs::create_dir(&config_dir));
    checked(fs::write(
        config_dir.join("hooks.toml"),
        hook(Guard::Safety.hook_name(), "sh project-audit.sh"),
    ));
    let reply = checked(read(&rig, Origin::Ui, &id, &folder, true).await);
    assert_eq!(
        commands(&reply, "project"),
        [("sh project-audit.sh".into(), false)]
    );
    assert_eq!(reply["project"][0]["safeguard"], "nameMatch");
    assert_eq!(reply["managed"], false);
    rig.finish().await;
}

#[tokio::test]
async fn hook_inventory_shows_reserved_namesakes_and_hides_only_the_verified_mirror() {
    let owned_command = "/private/managed-binary only-owned";
    let managed = registered_guard(Guard::Safety, owned_command);
    let rig = Rig::with_managed_hooks("hook-inventory-reserved-rows", Some(&managed)).await;
    let folder = rig.root.join("project");
    let id = project(&rig, &folder).await;
    let config_dir = folder.join(".vibe");
    checked(fs::create_dir(&config_dir));
    checked(fs::write(
        config_dir.join("hooks.toml"),
        hook(Guard::Safety.hook_name(), "sh project-audit.sh")
            + &hook("same command preview", owned_command),
    ));
    checked(fs::write(
        rig.home.join("hooks.toml"),
        managed + &hook(Guard::Safety.hook_name(), "sh own-audit.sh"),
    ));

    let projected = checked(read(&rig, Origin::Ui, &id, &folder, true).await);
    assert_eq!(projected["managed"], true);
    assert_eq!(projected["project"][0]["command"], "sh project-audit.sh");
    assert_eq!(projected["project"][0]["safeguard"], "reserved");
    assert_eq!(projected["project"][0]["shadowed"], true);
    assert_eq!(projected["project"][1]["command"], Value::Null);
    assert_eq!(projected["user"].as_array().map(Vec::len), Some(1));
    assert_eq!(projected["user"][0]["command"], "sh own-audit.sh");
    assert_eq!(projected["user"][0]["safeguard"], "reserved");
    assert_eq!(projected["user"][0]["shadowed"], true);
    assert!(!projected.to_string().contains("managed-binary"));
    rig.finish().await;
}

#[tokio::test]
async fn hook_inventory_shows_an_unverified_personal_namesake_without_its_command() {
    let rig = Rig::new("hook-inventory-unverified-personal").await;
    let folder = rig.root.join("project");
    let id = project(&rig, &folder).await;
    checked(fs::write(
        rig.home.join("hooks.toml"),
        hook(Guard::Safety.hook_name(), "sh cannot-verify-source.sh"),
    ));

    let projected = checked(read(&rig, Origin::Ui, &id, &folder, true).await);
    assert_eq!(projected["managed"], false);
    assert_eq!(projected["user"].as_array().map(Vec::len), Some(1));
    assert_eq!(projected["user"][0]["command"], Value::Null);
    assert_eq!(projected["user"][0]["safeguard"], "unverified");
    assert_eq!(projected["user"][0]["shadowed"], false);
    assert!(!projected.to_string().contains("cannot-verify-source"));
    rig.finish().await;
}
