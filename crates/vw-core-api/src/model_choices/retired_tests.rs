//! A chat that picked Vibe Work's retired `large-4` alias reopens and sends on the catalog Large 4 with its own
//! thinking level, whatever the Settings default is, without a notice; a model that is really gone still tells the
//! person. Uses a Python stdio stand-in for Vibe (config/read, runtime/read, config/model/write) and real private
//! record files; no network, desktop or model.
//!
//! PREDICT (written before the change): Vibe resumes the chat on the Settings default (Medium here) and keeps its own
//! "Model 'large-4' is not available" warning. Core then reads the saved `large-4` choice as unavailable, applies the
//! Settings default (Medium) and raises the "unavailable right now, so this chat now uses your default model" alert;
//! the saved choice becomes `mistral-medium-latest`, so the next plain Send runs on Medium too.

// Test fixtures: a failed setup step is a failed test.
#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use vw_gate::{Confirmation, ConfirmationRequest, Confirmer};

struct NoPrompt;
impl Confirmer for NoPrompt {
    async fn confirm(&self, _: &ConfirmationRequest) -> Confirmation {
        panic!("restoring a chat's model must not prompt");
    }
}

/// Vibe's side: one chat whose runtime starts on `state.json` and follows each session-only model write; the model
/// list is read from `models.json` at each call.
const VIBE: &str = include_str!("retired_vibe_fixture.py");

const CHAT: &str = "chat-large-4";

#[path = "retired_fixture_launch.rs"]
mod fixture_launch;
#[path = "retired_retry_browser_tests.rs"]
mod retry_browser_tests;
#[path = "retired_retry_tests.rs"]
mod retry_tests;

fn models() -> Value {
    json!([
        {"alias":"mistral-large-4-0","name":"mistral-large-4-0","source":"catalog","provider":"mistral",
         "displayName":"Mistral Large 4","thinking":"high","thinkingLevels":["low","medium","high"]},
        {"alias":"mistral-medium-latest","name":"mistral-medium-latest","source":"catalog","provider":"mistral",
         "displayName":"Mistral Medium 3.5","thinking":"high","thinkingLevels":["off","high"]}
    ])
}

struct Run {
    core: crate::Core,
    root: PathBuf,
    home: PathBuf,
    sessions: PathBuf,
}

/// A core whose saved record for [`CHAT`] is `saved` and whose Vibe resumed the chat on the Settings default
/// (Medium), warning that `pin` is not available.
async fn start(name: &str, saved: &Value, pin: &str) -> Run {
    start_with_config(name, saved, pin, None).await
}

async fn start_with_config(name: &str, saved: &Value, pin: &str, config: Option<&str>) -> Run {
    Box::pin(start_with_marker(name, saved, pin, config, false)).await
}

/// As [`start_with_config`]; `kept_marker` also leaves the marker file that Vibe Work 0.1.16 and 0.1.17 wrote
/// into the app's sessions folder when they kept the built-in Medium 3.5 row.
async fn start_with_marker(
    name: &str,
    saved: &Value,
    pin: &str,
    config: Option<&str>,
    kept_marker: bool,
) -> Run {
    Box::pin(start_with_key_state(
        name,
        saved,
        pin,
        config,
        kept_marker,
        None,
    ))
    .await
}

/// A real disposable key service proves the list is unavailable, with or without a vault lock.
async fn start_with_key_state(
    name: &str,
    saved: &Value,
    pin: &str,
    config: Option<&str>,
    kept_marker: bool,
    locked: Option<bool>,
) -> Run {
    let base = std::env::var_os("VW_TEST_ROOT").map_or_else(std::env::temp_dir, PathBuf::from);
    let root = base.join(format!("vw-retired-choice-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("vibe");
    let sessions = root.join("app-sessions");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&sessions).unwrap();
    if kept_marker {
        std::fs::write(sessions.join("built-in-medium-choice-v1"), "retained\n").unwrap();
    }
    if let Some(config) = config {
        std::fs::write(home.join("config.toml"), config).unwrap();
    }
    std::fs::write(home.join("models.json"), models().to_string()).unwrap();
    let warning = format!(
        "Model '{pin}' is not available — running 'Mistral Medium 3.5'. Pick another model to stop this notice."
    );
    std::fs::write(
        home.join("state.json"),
        json!({"active":"mistral-medium-latest","default":"mistral-medium-latest","thinking":"high",
            "warnings":[warning],"writes":[]})
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        sessions.join(super::records::FILE),
        json!({"version":1,"chats":{CHAT: saved}}).to_string(),
    )
    .unwrap();
    let program = root.join("vibe.py");
    std::fs::write(&program, VIBE).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    // Boxed (clippy large_futures): the start future exceeds 16 KiB on aarch64.
    let keys = if let Some(locked) = locked {
        let keys = crate::refresh_notice_tests::memory_keys(&root).await;
        if locked {
            keys.store_key(vw_vault::SecretString::new(
                "lockedgone-chat-test-000000000000000",
            ))
            .await
            .unwrap();
            keys.lock();
        }
        assert!(!keys.speech_available());
        Some(keys)
    } else {
        None
    };
    let core = Box::pin(crate::Core::start(
        fixture_launch::supervisor(program, home.clone(), root.clone()),
        Arc::new(vw_supervisor::NoSecret),
        NoPrompt,
        crate::CoreConfig {
            instructions: crate::InstructionsConfig {
                cli_home: Some(root.join("cli")),
            },
            sessions_dir: Some(sessions.clone()),
            keys,
            preview: name
                .starts_with("retry-browser-")
                .then(|| crate::PreviewSetup {
                    engine: Arc::new(retry_browser_tests::Engine),
                    config: vw_preview::PreviewConfig::new(root.join("preview")),
                    guard: None,
                }),
            ..crate::CoreConfig::default()
        },
    ))
    .await
    .unwrap();
    Run {
        core,
        root,
        home,
        sessions,
    }
}

impl Run {
    fn state(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.home.join("state.json")).unwrap()).unwrap()
    }

    fn saved(&self) -> Value {
        let file = std::fs::read(self.sessions.join(super::records::FILE)).unwrap();
        serde_json::from_slice::<Value>(&file).unwrap()["chats"][CHAT].clone()
    }

    /// What Vibe's resume left: the chat's runtime before Core restores the choice.
    async fn resumed(&self) -> Value {
        super::restore::read(&self.core.shared, CHAT).await.unwrap()
    }

    async fn finish(self) {
        self.core.shutdown().await;
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

async fn alerts(events: &mut crate::CoreSubscription) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(Some(event)) =
        tokio::time::timeout(Duration::from_millis(300), events.next()).await
    {
        if let crate::CoreEvent::Alert { message, .. } = event {
            seen.push(message);
        }
    }
    seen
}

fn active(runtime: &Value) -> (String, String) {
    let model = &runtime["config"]["activeModel"];
    (
        model["alias"].as_str().unwrap_or_default().into(),
        model["thinking"].as_str().unwrap_or_default().into(),
    )
}

fn large_4(effort: &str) -> (String, String) {
    ("mistral-large-4-0".into(), effort.into())
}

fn saved_large_4(effort: &str) -> Value {
    json!({"remembered":{"alias":"large-4","effort":effort,"display_name":"Mistral Large 4","name":"mistral-large-4","provider":"mistral"}})
}

/// Captured 3.1.4 wire omits provider from both activeModel and models. The separate
/// config/fields/read model row carries it. A project edit can change that field
/// without changing any visible model row or the saved session alias.
#[tokio::test]
async fn a_new_choice_notices_a_same_alias_backend_change_on_reopen() {
    backend_change_case(false).await;
}

#[tokio::test]
async fn a_new_choice_notices_a_same_alias_backend_change_before_send() {
    backend_change_case(true).await;
}

async fn backend_change_case(send: bool) {
    let run = Box::pin(start(
        if send {
            "same-alias-send"
        } else {
            "same-alias-reopen"
        },
        &json!({}),
        "large-4",
    ))
    .await;
    let mut rows = models();
    let private = json!({"alias":"large-4","name":"mistral-large-4","source":"project",
        "provider":"llamacpp","displayName":"My Large 4","thinking":"high",
        "thinkingLevels":["off","high"]});
    rows.as_array_mut().unwrap().push(private);
    std::fs::write(run.home.join("project-models.json"), rows.to_string()).unwrap();
    let mut state = run.state();
    state["project"] = json!(true);
    state["active"] = json!("large-4");
    state["thinking"] = json!("high");
    state["warnings"] = json!([]);
    std::fs::write(run.home.join("state.json"), state.to_string()).unwrap();

    let chosen = run.resumed().await;
    assert!(chosen["config"]["activeModel"].get("provider").is_none());
    let picked = super::pick(
        &run.core.shared,
        &json!({"sessionId":CHAT,"sessionOnly":true,"modelAlias":"large-4","reasoningEffort":"high"}),
        None,
    )
    .await
    .unwrap();
    assert_eq!(picked.result["modelChoiceFallback"], Value::Null);
    let saved = run.saved();
    assert_eq!(saved["remembered"]["provider"], "llamacpp", "{saved}");

    let mut changed = rows;
    changed.as_array_mut().unwrap().last_mut().unwrap()["provider"] = json!("mistral");
    std::fs::write(run.home.join("project-models.json"), changed.to_string()).unwrap();
    let mut events = run.core.subscribe(Some(CHAT.into()));
    let reopened = if send {
        let _ = super::before(&run.core.shared, "turn/start", &json!({"sessionId":CHAT})).await;
        run.resumed().await
    } else {
        let pin = super::recorded(&json!({"model":"large-4","reasoningEffort":"high"}));
        super::restore(&run.core.shared, CHAT, run.resumed().await, pin).await
    };
    assert_eq!(active(&reopened).0, "mistral-medium-latest", "{reopened}");
    let seen = alerts(&mut events).await;
    assert_eq!(
        seen.len(),
        1,
        "the backend switch needs one notice: {seen:?}"
    );
    run.finish().await;
}

#[path = "retired_cold_catalog_tests.rs"]
mod cold_catalog_tests;
#[path = "retired_cold_configured_tests.rs"]
mod cold_configured_tests;
#[path = "retired_kept_medium_tests.rs"]
mod kept_medium_tests;
#[path = "retired_locked_account_tests.rs"]
mod locked_account_tests;

/// A 0.1.15 record has no provider. If the project's same-name row vanished, its old identity is ambiguous:
/// reopening must tell the person and keep the Settings fallback instead of silently selecting catalog Mistral.
#[tokio::test]
async fn an_0115_same_name_choice_requires_a_notice_after_its_project_row_disappears() {
    let legacy = json!({"remembered":{"alias":"large-4","effort":"high",
        "display_name":"My Large 4","name":"mistral-large-4"}});
    let run = Box::pin(start("legacy-same-name", &legacy, "large-4")).await;
    let shared = run.core.shared.clone();
    let mut events = run.core.subscribe(Some(CHAT.into()));
    let pin = super::recorded(&json!({"model":"large-4","reasoningEffort":"high"}));
    let reopened = super::restore(&shared, CHAT, run.resumed().await, pin).await;
    assert_eq!(active(&reopened).0, "mistral-medium-latest", "{reopened}");
    assert!(
        !run.state()["writes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|write| write[0] == "mistral-large-4-0")
    );
    let seen = alerts(&mut events).await;
    assert_eq!(
        seen.len(),
        1,
        "a missing chosen model needs one notice: {seen:?}"
    );
    assert!(seen[0].contains("My Large 4"), "{seen:?}");
    run.finish().await;
}

#[tokio::test]
async fn a_saved_private_provider_gets_a_notice_when_its_same_name_row_disappears() {
    let private = json!({"remembered":{"alias":"large-4","effort":"high",
        "display_name":"My Large 4","name":"mistral-large-4","provider":"llamacpp"}});
    let run = Box::pin(start("private-same-name-gone", &private, "large-4")).await;
    let shared = run.core.shared.clone();
    let mut events = run.core.subscribe(Some(CHAT.into()));
    let pin = super::recorded(&json!({"model":"large-4","reasoningEffort":"high"}));
    let reopened = super::restore(&shared, CHAT, run.resumed().await, pin).await;
    assert_eq!(active(&reopened).0, "mistral-medium-latest", "{reopened}");
    assert!(
        !run.state()["writes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|write| write[0] == "mistral-large-4-0")
    );
    let seen = alerts(&mut events).await;
    assert_eq!(
        seen.len(),
        1,
        "a missing chosen model needs one notice: {seen:?}"
    );
    assert!(seen[0].contains("My Large 4"), "{seen:?}");
    run.finish().await;
}

/// A chat that picked Large 4 by the retired alias (medium thinking here, so its own level is told apart from the
/// default's high) while the Settings default is Medium: reopen and a plain Send keep Large 4.
#[tokio::test]
async fn a_chat_pinned_to_retired_large_4_keeps_catalog_large_4_over_a_different_default() {
    let run = Box::pin(start("discriminator", &saved_large_4("medium"), "large-4")).await;
    let shared = run.core.shared.clone();
    let mut events = run.core.subscribe(Some(CHAT.into()));
    let pin = super::recorded(&json!({"model":"large-4","reasoningEffort":"medium"}));

    let last = run.resumed().await;
    let reopened = super::restore(&shared, CHAT, last, pin).await;
    assert_eq!(active(&reopened), large_4("medium"), "{reopened}");
    assert_eq!(
        reopened["config"]["validationWarnings"],
        json!([]),
        "Vibe's own missing-model warning is cleared by the resolved pin"
    );
    let reopen_alerts = alerts(&mut events).await;
    assert!(
        reopen_alerts.is_empty(),
        "no notice at reopen: {reopen_alerts:?}"
    );
    let saved = run.saved();
    assert_eq!(saved["remembered"]["alias"], "mistral-large-4-0", "{saved}");
    assert_eq!(saved["remembered"]["effort"], "medium", "{saved}");
    assert_eq!(
        saved["remembered"]["display_name"], "Mistral Large 4",
        "{saved}"
    );

    // A plain Send without touching the picker.
    let _ = super::before(&shared, "turn/start", &json!({"sessionId":CHAT})).await;
    let state = run.state();
    assert_eq!(state["active"], "mistral-large-4-0", "{state}");
    assert_eq!(state["thinking"], "medium", "{state}");
    assert_eq!(
        state["writes"],
        json!([["mistral-large-4-0", "medium"]]),
        "one session-only write, never the Settings default: {state}"
    );
    let send_alerts = alerts(&mut events).await;
    assert!(send_alerts.is_empty(), "no notice at Send: {send_alerts:?}");
    let resaved = run.saved();
    assert_eq!(resaved, saved, "the record is rewritten once");
    run.finish().await;
}

/// The Settings default is the catalog Large 4 itself (high) and the chat's own level is high too. Vibe already runs the same model, but its warning and Core's "could not restore" notice must not appear.
#[tokio::test]
async fn a_retired_large_4_pin_on_the_same_default_model_is_silent_and_rewritten() {
    let run = Box::pin(start("same-default", &saved_large_4("high"), "large-4")).await;
    // Vibe resumed on the default, which is the same Large 4 here.
    let mut state = run.state();
    state["active"] = json!("mistral-large-4-0");
    state["default"] = json!("mistral-large-4-0");
    std::fs::write(run.home.join("state.json"), state.to_string()).unwrap();
    let shared = run.core.shared.clone();
    let mut events = run.core.subscribe(Some(CHAT.into()));
    let pin = super::recorded(&json!({"model":"large-4","reasoningEffort":"high"}));

    let last = run.resumed().await;
    let reopened = super::restore(&shared, CHAT, last, pin).await;
    assert_eq!(active(&reopened), large_4("high"), "{reopened}");
    assert_eq!(
        reopened["config"]["validationWarnings"],
        json!([]),
        "{reopened}"
    );
    let seen = alerts(&mut events).await;
    assert!(seen.is_empty(), "{seen:?}");
    assert_eq!(run.saved()["remembered"]["alias"], "mistral-large-4-0");
    run.finish().await;
}

/// Control: a saved model that is really gone keeps the existing notice and Settings fallback.
#[tokio::test]
async fn a_really_removed_model_still_takes_the_settings_fallback_with_its_notice() {
    let saved =
        json!({"remembered":{"alias":"retired-flash","effort":"high","display_name":"Old Flash"}});
    let run = Box::pin(start("removed", &saved, "retired-flash")).await;
    let shared = run.core.shared.clone();
    let mut events = run.core.subscribe(Some(CHAT.into()));
    let pin = super::recorded(&json!({"model":"retired-flash","reasoningEffort":"high"}));

    let last = run.resumed().await;
    let reopened = super::restore(&shared, CHAT, last, pin).await;
    assert_eq!(
        active(&reopened),
        ("mistral-medium-latest".into(), "high".into()),
        "{reopened}"
    );
    let seen = alerts(&mut events).await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(
        seen[0].starts_with("Old Flash with high thinking"),
        "{seen:?}"
    );
    assert_eq!(run.saved()["remembered"]["alias"], "mistral-medium-latest");
    run.finish().await;
}

/// A Send in a chat whose saved choice still names the retired alias (no reopen in between) runs it as Large 4: the
/// record is rewritten and nothing falls back to the Settings default.
#[tokio::test]
async fn a_send_with_a_saved_retired_choice_rewrites_it_without_a_notice() {
    let run = Box::pin(start("send-only", &saved_large_4("high"), "large-4")).await;
    let mut state = run.state();
    state["active"] = json!("mistral-large-4-0");
    state["warnings"] = json!([]);
    std::fs::write(run.home.join("state.json"), state.to_string()).unwrap();
    let shared = run.core.shared.clone();
    let mut events = run.core.subscribe(Some(CHAT.into()));

    let _ = super::before(&shared, "turn/start", &json!({"sessionId":CHAT})).await;
    let seen = alerts(&mut events).await;
    assert!(seen.is_empty(), "{seen:?}");
    let state = run.state();
    assert_eq!(state["active"], "mistral-large-4-0", "{state}");
    assert_eq!(state["writes"], json!([]), "{state}");
    assert_eq!(run.saved()["remembered"]["alias"], "mistral-large-4-0");
    run.finish().await;
}

/// A project can use the retired alias and wire name for its own provider. The lobby does not read the project's
/// model row; the chat's own list does. A legacy record without a provider cannot prove the old
/// backend. It stays on its same-alias row without an alert on every open; the next confirmed
/// turn records the backend for later checks.
/// PREDICT: the launch check rewrites the saved choice to the catalog row before the project list is read.
#[tokio::test]
async fn project_provider_same_wire_name_must_not_migrate_at_lobby_launch() {
    let private = json!({"remembered":{"alias":"large-4","effort":"medium",
        "display_name":"My Private Large 4","name":"mistral-large-4"}});
    let run = Box::pin(start("same-wire-name", &private, "large-4")).await;
    std::fs::write(
        run.home.join("config.toml"),
        "active_model = \"mistral-medium-latest\"\nexperimental_enable_model_catalog = true\n",
    )
    .unwrap();

    let checked = run
        .core
        .execute(crate::Origin::Ui, crate::Command::CheckDefaultModel {})
        .await
        .unwrap();
    assert!(matches!(checked, crate::CommandResult::Reply { .. }));
    assert_eq!(
        run.saved(),
        private,
        "a lobby read cannot identify this chat's provider"
    );

    let project_dir = run.root.join("project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mut project_models = models();
    project_models.as_array_mut().unwrap().push(json!({
        "alias":"large-4","name":"mistral-large-4","source":"project",
        "provider":"llamacpp",
        "displayName":"My Private Large 4","thinking":"medium",
        "thinkingLevels":["off","medium","high"]
    }));
    std::fs::write(
        run.home.join("project-models.json"),
        project_models.to_string(),
    )
    .unwrap();
    let mut state = run.state();
    state["project"] = json!(true);
    state["active"] = json!("large-4");
    state["thinking"] = json!("medium");
    state["warnings"] = json!([]);
    std::fs::write(run.home.join("state.json"), state.to_string()).unwrap();

    let detached = crate::detached_runtime::config(
        &run.core.shared,
        &json!({"session":{"id":CHAT,"cwd":project_dir,"model":"large-4",
            "reasoningEffort":"medium"}}),
    )
    .await
    .unwrap();
    assert_eq!(detached["activeModel"]["displayName"], "large-4");
    let shared = run.core.shared.clone();
    let mut events = run.core.subscribe(Some(CHAT.into()));
    let pin = super::recorded(&json!({"model":"large-4","reasoningEffort":"medium"}));
    let last = run.resumed().await;
    let reopened = super::restore(&shared, CHAT, last, pin).await;
    assert_eq!(active(&reopened).0, "large-4");
    assert!(
        !run.state()["writes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|write| write[0] == "large-4")
    );
    let seen = alerts(&mut events).await;
    assert!(
        seen.is_empty(),
        "an unproven legacy choice must not nag on each open: {seen:?}"
    );
    let _ = shared
        .store
        .load(
            json!({"session":{"id":CHAT,"status":{"type":"idle"}},
        "history":[],"turns":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let _ = shared.store.apply(vw_session::Notification::new(
        "runtime/updated",
        json!({"sessionId":CHAT,"runtime":reopened}),
    ));
    super::turn_started(&shared, &json!({"sessionId":CHAT})).await;
    let confirmed = run.saved();
    assert_eq!(
        confirmed["remembered"]["provider"], "llamacpp",
        "{confirmed}"
    );
    assert!(
        confirmed["remembered"]["provider_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty())
    );
    run.finish().await;
}

/// The launch check leaves all saved chat choices alone until each chat's own model list can settle them. This also
/// keeps damaged entries and other chats untouched; no chat's model is written.
/// PREDICT (written before the correction): launch moves the seed and pending records to the catalog Large 4.
#[tokio::test]
async fn the_launch_check_leaves_saved_choices_until_each_chat_opens() {
    let run = Box::pin(start("launch", &saved_large_4("high"), "large-4")).await;
    std::fs::write(
        run.home.join("config.toml"),
        "active_model = \"mistral-large-4-0\"\nexperimental_enable_model_catalog = true\n",
    )
    .unwrap();
    let mut state = run.state();
    state["default"] = json!("mistral-large-4-0");
    std::fs::write(run.home.join("state.json"), state.to_string()).unwrap();
    let medium = json!({"remembered":{"alias":"mistral-medium-latest","effort":"high",
        "display_name":"Mistral Medium 3.5","name":"mistral-medium-latest"}});
    // The app records the model name of every accepted pick (`accepted`), but the lobby cannot settle even that
    // name because a project provider can use the same wire name.
    let pending = json!({
        "pending":{"alias":"large-4","effort":"off","name":"mistral-large-4"},
        "remembered":{"alias":"large-4","effort":"off","display_name":"Mistral Large 4",
            "name":"mistral-large-4"}});
    let damaged = json!({"remembered":{"alias":"large-4","effort":42}});
    std::fs::write(
        run.sessions.join(super::records::FILE),
        json!({"version":1,"chats":{CHAT: saved_large_4("high"), "chat-medium": medium,
            "chat-pending": pending, "chat-damaged": damaged}})
        .to_string(),
    )
    .unwrap();

    let result = run
        .core
        .execute(crate::Origin::Ui, crate::Command::CheckDefaultModel {})
        .await
        .unwrap();
    let crate::CommandResult::Reply { result, .. } = result else {
        panic!("launch check must reply")
    };
    assert!(result["gone"].is_null(), "{result}");

    let file: Value =
        serde_json::from_slice(&std::fs::read(run.sessions.join(super::records::FILE)).unwrap())
            .unwrap();
    let chats = &file["chats"];
    assert_eq!(chats[CHAT], saved_large_4("high"), "{file}");
    assert_eq!(chats["chat-pending"], pending, "{file}");
    assert_eq!(chats["chat-medium"], medium, "{file}");
    assert_eq!(chats["chat-damaged"], damaged, "{file}");
    let detached = crate::detached_runtime::config(
        &run.core.shared,
        &json!({"session":{"id":CHAT,"model":"large-4","reasoningEffort":"high"}}),
    )
    .await
    .unwrap();
    assert_eq!(detached["activeModel"]["alias"], "mistral-large-4-0");
    assert_eq!(detached["activeModel"]["thinking"], "high");
    assert_eq!(detached["activeModel"]["displayName"], "Mistral Large 4");
    assert_eq!(
        run.saved(),
        saved_large_4("high"),
        "view reads do not rewrite records"
    );
    assert_eq!(
        run.state()["writes"],
        json!([]),
        "no chat's model is written"
    );
    run.finish().await;
}

/// Control: while Vibe has not loaded Mistral's catalog (no catalog Large 4 yet) the launch check leaves every saved
/// choice alone, so a later check (or reopen) can still settle it.
#[tokio::test]
async fn the_launch_check_without_the_catalog_leaves_saved_choices_alone() {
    let run = Box::pin(start("launch-offline", &saved_large_4("high"), "large-4")).await;
    std::fs::write(
        run.home.join("config.toml"),
        "active_model = \"mistral-medium-latest\"\nexperimental_enable_model_catalog = true\n",
    )
    .unwrap();
    let local: Vec<Value> = models()
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let mut row = row.clone();
            row["source"] = json!("local");
            row
        })
        .collect();
    std::fs::write(run.home.join("models.json"), json!(local).to_string()).unwrap();
    let before = std::fs::read(run.sessions.join(super::records::FILE)).unwrap();
    let result = run
        .core
        .execute(crate::Origin::Ui, crate::Command::CheckDefaultModel {})
        .await
        .unwrap();
    assert!(matches!(result, crate::CommandResult::Reply { .. }));
    assert_eq!(
        std::fs::read(run.sessions.join(super::records::FILE)).unwrap(),
        before
    );
    run.finish().await;
}

/// The launch check has no chat folder, so neither the old seed nor a project's own `large-4` nor an unnamed pin is
/// settled there. A chat list read later decides each one.
/// PREDICT (written before the correction): the launch check moves the named old seed alone.
#[tokio::test]
async fn the_launch_check_leaves_seed_project_and_unnamed_alias_choices_alone() {
    let run = Box::pin(start("launch-private", &saved_large_4("high"), "large-4")).await;
    std::fs::write(
        run.home.join("config.toml"),
        "active_model = \"mistral-large-4-0\"\nexperimental_enable_model_catalog = true\n",
    )
    .unwrap();
    let mut state = run.state();
    state["default"] = json!("mistral-large-4-0");
    std::fs::write(run.home.join("state.json"), state.to_string()).unwrap();
    let private = json!({"remembered":{"alias":"large-4","effort":"high",
        "display_name":"My Local Model","name":"private-local-model"}});
    let alias_only = json!({"remembered":{"alias":"large-4","effort":"high"}});
    let all_slots = |mut saved: Value| {
        saved["pending"] = saved["remembered"].clone();
        saved["fallback"] = saved["remembered"].clone();
        saved
    };
    let private = all_slots(private);
    let alias_only = all_slots(alias_only);
    let seed = all_slots(saved_large_4("high"));
    std::fs::write(
        run.sessions.join(super::records::FILE),
        json!({"version":1,"chats":{CHAT: seed, "chat-private": private,
            "chat-unnamed": alias_only}})
        .to_string(),
    )
    .unwrap();

    let result = run
        .core
        .execute(crate::Origin::Ui, crate::Command::CheckDefaultModel {})
        .await
        .unwrap();
    assert!(matches!(result, crate::CommandResult::Reply { .. }));
    let file: Value =
        serde_json::from_slice(&std::fs::read(run.sessions.join(super::records::FILE)).unwrap())
            .unwrap();
    let chats = &file["chats"];
    assert_eq!(chats[CHAT], seed, "{file}");
    assert_eq!(chats["chat-private"], private, "{file}");
    assert_eq!(chats["chat-unnamed"], alias_only, "{file}");
    run.finish().await;
}

/// Reopening the project chat where its own `large-4` row is no longer offered (the project's settings are not
/// loaded): Vibe's pin names only the alias, but the saved choice names the private model, so the chat is not
/// silently moved to the catalog Large 4; it takes the usual Settings fallback with its notice.
///
/// PREDICT (written before the change): Vibe's bare `large-4` pin resolves to the catalog Large 4 and is applied
/// without a notice (`writes == [["mistral-large-4-0","high"]]`, no alert).
#[tokio::test]
async fn reopening_a_project_large_4_chat_never_silently_switches_it_to_catalog_large_4() {
    let private = json!({"remembered":{"alias":"large-4","effort":"high",
        "display_name":"My Local Model","name":"private-local-model"}});
    let run = Box::pin(start("reopen-private", &private, "large-4")).await;
    let shared = run.core.shared.clone();
    let mut events = run.core.subscribe(Some(CHAT.into()));
    let pin = super::recorded(&json!({"model":"large-4","reasoningEffort":"high"}));

    let last = run.resumed().await;
    let reopened = super::restore(&shared, CHAT, last, pin).await;
    assert_ne!(active(&reopened).0, "mistral-large-4-0", "{reopened}");
    let state = run.state();
    assert!(
        !state["writes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|write| write[0] == "mistral-large-4-0"),
        "{state}"
    );
    let seen = alerts(&mut events).await;
    assert_eq!(seen.len(), 1, "the person is told: {seen:?}");
    assert!(seen[0].starts_with("My Local Model"), "{seen:?}");
    run.finish().await;
}

/// A stored chat's display uses the choice that reopening restores: fallback, then pending, then remembered.
/// PREDICT: reading only remembered gives the old seed identity when a private choice is pending or a fallback.
#[tokio::test]
async fn a_detached_choice_uses_the_same_saved_identity_as_reopen() {
    let private = json!({"alias":"large-4","effort":"high",
        "display_name":"My Local Model","name":"private-local-model"});
    for slot in ["pending", "fallback"] {
        let mut saved = saved_large_4("high");
        saved[slot] = private.clone();
        let run = Box::pin(start(&format!("detached-{slot}"), &saved, "large-4")).await;
        assert_eq!(
            run.core.shared.model_choices.saved_name(CHAT, "large-4"),
            "private-local-model",
            "{slot} is the choice reopening restores"
        );
        let config = crate::detached_runtime::config(
            &run.core.shared,
            &json!({"session":{"id":CHAT,"model":"large-4","reasoningEffort":"high"}}),
        )
        .await
        .unwrap();
        assert_eq!(config["activeModel"]["alias"], "large-4", "{config}");
        run.finish().await;
    }
}
