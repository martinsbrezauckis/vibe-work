//! The forms in which a chat or a folder can reach the registry, and what the check does with each. The core takes a
//! chat only from a string under an exact name (`routing::route`); a request that carries its chat in another form
//! takes the lobby route. Whether Vibe or the gate refuses such a form must not decide whether the project is checked,
//! so each form that the gate lets through is tested to be either checked against the right folders or refused before
//! the write.
//!
//! The default folder is never the one that holds the command server in these tests: it would refuse every form for
//! a reason that has nothing to do with the form. The entry sits in the chat's own folder.
//!
//! Checked against pinned Vibe 3.1.5's own request models using `validate_wire` (`by_alias=True,
//! by_name=False`, `extra="forbid"`) over the generated models of the nine methods. Only the exact camelCase key is
//! accepted; another spelling, a number, `null`, a list, an object, a nested key and a duplicate under another spelling
//! are validation errors; an empty, blank or differently cased string is a valid `str` that names no stored chat.
//! The gate (`vw-gate` `table.rs` `typed`) re-reads the same exact names with serde and refuses any key it does not
//! know; `workspace/trust/decision` is shape-checked with an optional id; `plugin/reload` is denied to every client.
//! The Debug API sends the same `Command::Call` through the same gate.

use serde_json::{Map, Value, json};
use vw_gate::GateError;

use super::admit::READING_METHODS;
use super::test_server::Rig;
use crate::{Command, CoreError, ErrorCode, Origin};

const STDIO_ENTRY: &str = "[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\n";

/// The methods of `READING_METHODS` that name a chat: the key it is read from, and the other fields it needs.
fn named_chat_methods() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("session/resume", "sessionId", json!({})),
        ("session/fork", "sourceSessionId", json!({})),
        ("config/reload", "sessionId", json!({})),
        ("mcp_catalog/refresh", "sessionId", json!({})),
        ("mcp/refresh", "sessionId", json!({})),
        ("plugin/reload", "sessionId", json!({})),
        (
            "workspace/trust/decision",
            "sessionId",
            json!({"decision": "decline"}),
        ),
    ]
}

fn snake(key: &str) -> String {
    let mut out = String::new();
    for ch in key.chars() {
        if ch.is_uppercase() {
            out.push('_');
        }
        out.extend(ch.to_lowercase());
    }
    out
}

fn capitalised(key: &str) -> String {
    let mut chars = key.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

fn with(rest: &Value, entries: &[(String, Value)]) -> Value {
    let mut object: Map<String, Value> = rest.as_object().cloned().unwrap_or_default();
    for (key, value) in entries {
        object.insert(key.clone(), value.clone());
    }
    Value::Object(object)
}

/// Every form of naming the chat `chat`, by name. `exact` is the only one the core reads.
fn forms(key: &str, rest: &Value) -> Vec<(&'static str, Value)> {
    let one = |value: Value| with(rest, &[(key.to_owned(), value)]);
    let other = |spelling: String| with(rest, &[(spelling, json!("chat"))]);
    vec![
        ("exact", one(json!("chat"))),
        ("snake_case key", other(snake(key))),
        ("capitalised key", other(capitalised(key))),
        ("upper case key", other(key.to_uppercase())),
        ("number", one(json!(5))),
        ("null", one(Value::Null)),
        ("list", one(json!(["chat"]))),
        ("object", one(json!({"id": "chat"}))),
        (
            "nested",
            with(rest, &[("params".to_owned(), json!({key: "chat"}))]),
        ),
        (
            "exact and a snake_case duplicate",
            with(
                rest,
                &[(key.to_owned(), json!("chat")), (snake(key), json!("chat"))],
            ),
        ),
        ("empty id", one(json!(""))),
        ("blank id", one(json!("   "))),
        ("other letter case", one(json!("CHAT"))),
        ("no id", rest.clone()),
    ]
}

/// The gate's verdict without sending anything: a request that only waits for a confirmation passed its shape.
fn passes_the_gate(rig: &Rig, method: &str, params: &Value) -> bool {
    match rig.core.shared.gate.check(method, params, None) {
        Ok(()) | Err(GateError::ConfirmationRequired { .. }) => true,
        Err(_) => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The gate refused the form; nothing else ran.
    GateRefuses,
    /// The request was written to Vibe.
    Written,
    /// Refused before the write: a command server in a folder that was checked.
    Blocked,
    /// Refused before the write: the folder cannot be told.
    Uncheckable,
    Other(String),
}

/// One request through the registry for a form, with the count of what reached the fake Vibe.
async fn through_the_registry(rig: &Rig, method: &str, params: &Value) -> Outcome {
    if !passes_the_gate(rig, method, params) {
        return Outcome::GateRefuses;
    }
    let before = rig.sent(method);
    let result = rig
        .core
        .shared
        .channels
        .request(method, params.clone())
        .await;
    match result {
        Ok(_) => {
            assert_eq!(rig.sent(method), before + 1, "{method}: written once");
            Outcome::Written
        }
        Err(error) => {
            assert_eq!(rig.sent(method), before, "{method}: refused yet written");
            let error = CoreError::from_rpc(method, &error);
            match (error.code, error.server_code.as_deref()) {
                (ErrorCode::Denied, Some("projectCommandServerBlocked")) => Outcome::Blocked,
                (ErrorCode::Denied, Some("projectCommandServerUncheckable")) => {
                    Outcome::Uncheckable
                }
                _ => Outcome::Other(format!("{error:?}")),
            }
        }
    }
}

/// A chat `chat` that works in its own folder, which holds a command server; the default folder is clean.
fn chat_folder(rig: &Rig) -> std::path::PathBuf {
    let folder = rig.root.join("chat-project");
    Rig::write_config_at(&folder, STDIO_ENTRY);
    let state = json!({
        "session": {"id": "chat", "harness": "unified", "cwd": folder, "status": {"type": "idle"}},
        "turns": [], "history": [],
    });
    let _ = rig
        .core
        .shared
        .store
        .load(state, vw_session::LoadKind::Replace)
        .unwrap_or_else(|error| panic!("loading the chat failed: {error}"));
    folder
}

async fn open_chat(rig: &Rig) {
    rig.core
        .forward(
            Origin::Ui,
            "turn/start",
            json!({"sessionId": "chat", "message": [{"type": "text", "text": "Continue"}]}),
            None,
        )
        .await
        .unwrap_or_else(|error| panic!("opening the chat failed: {error}"));
    assert!(rig.core.shared.channels.has_channel("chat"));
}

#[tokio::test]
async fn forms_that_serde_names_cannot_read_never_pass_the_gate() {
    let rig = Rig::new("forms-gate").await;
    let mut table = Vec::new();
    for (method, key, rest) in named_chat_methods() {
        for (name, params) in forms(key, &rest) {
            let passes = passes_the_gate(&rig, method, &params);
            table.push(format!(
                "{method:26} {name:34} gate {}",
                if passes { "PASSES" } else { "refuses" }
            ));
            // Another key, a value that is not a string, a nested or duplicate key: the typed rows re-read the exact
            // camelCase names only, and the trust row lists its keys.
            let surely_refused = matches!(
                name,
                "snake_case key"
                    | "capitalised key"
                    | "upper case key"
                    | "number"
                    | "list"
                    | "object"
                    | "nested"
                    | "exact and a snake_case duplicate"
            );
            if surely_refused {
                assert!(!passes, "{method}: the gate let through {name}: {params}");
            }
            if method == "plugin/reload" {
                assert!(!passes, "plugin/reload is denied to every client");
            }
        }
    }
    println!("GATE TABLE\n{}", table.join("\n"));
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_that_is_open_is_checked_whatever_form_the_request_names_it_in() {
    let rig = Rig::new("forms-open").await;
    rig.unknown_reads_fail();
    open_chat(&rig).await;
    chat_folder(&rig);
    let mut table = Vec::new();
    for (method, key, rest) in named_chat_methods() {
        for (name, params) in forms(key, &rest) {
            let outcome = through_the_registry(&rig, method, &params).await;
            table.push(format!("{method:26} {name:34} {outcome:?}"));
            assert!(
                !matches!(outcome, Outcome::Written | Outcome::Other(_)),
                "{method}: {name} was not refused for an open chat: {outcome:?}"
            );
        }
    }
    println!("OPEN CHAT TABLE\n{}", table.join("\n"));
    rig.finish().await;
}

#[tokio::test]
async fn a_chat_that_is_not_open_is_checked_when_named_exactly_and_never_taken_for_another_form() {
    let rig = Rig::new("forms-closed").await;
    rig.unknown_reads_fail();
    chat_folder(&rig);
    let mut table = Vec::new();
    for (method, key, rest) in named_chat_methods() {
        for (name, params) in forms(key, &rest) {
            let outcome = through_the_registry(&rig, method, &params).await;
            table.push(format!("{method:26} {name:34} {outcome:?}"));
            match (name, &outcome) {
                // The chat is found in the store: its folder holds the entry.
                ("exact", Outcome::GateRefuses) => {
                    assert_eq!(
                        method, "plugin/reload",
                        "{method}: exact was refused by the gate"
                    );
                }
                ("exact", outcome) => assert_eq!(*outcome, Outcome::Blocked, "{method}"),
                // An id of no stored chat is read through Vibe, which refuses it: nothing can be told, so nothing is
                // written.
                ("empty id" | "blank id" | "other letter case", Outcome::Written) => {
                    assert_eq!(
                        method, "workspace/trust/decision",
                        "{method}: {name} was written"
                    );
                }
                (_, Outcome::Other(why)) => panic!("{method} {name}: {why}"),
                _ => {}
            }
        }
    }
    println!("CLOSED CHAT TABLE\n{}", table.join("\n"));
    rig.finish().await;
}

#[tokio::test]
async fn no_form_of_any_method_reaches_vibe_through_the_core_for_a_chat_whose_folder_holds_a_command_server()
 {
    for origin in [Origin::DebugApi, Origin::Ui] {
        let rig = Rig::new(&format!("forms-core-{}", origin.as_str())).await;
        rig.unknown_reads_fail();
        open_chat(&rig).await;
        chat_folder(&rig);
        let before: Vec<usize> = named_chat_methods()
            .iter()
            .map(|(method, ..)| rig.sent(method))
            .collect();
        for (method, key, rest) in named_chat_methods() {
            for (name, params) in forms(key, &rest) {
                let command = Command::Call {
                    method: method.to_owned(),
                    params: params.clone(),
                    confirmation_token: None,
                };
                let result = rig.core.execute(origin, command).await;
                assert!(
                    result.is_err(),
                    "{origin:?} {method}: {name} was answered: {params}"
                );
            }
        }
        let after: Vec<usize> = named_chat_methods()
            .iter()
            .map(|(method, ..)| rig.sent(method))
            .collect();
        assert_eq!(before, after, "{origin:?}: a request reached Vibe");
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_request_that_names_no_chat_is_checked_against_the_default_folder_and_every_open_chat() {
    let rig = Rig::new("forms-no-chat").await;
    let shared = &rig.core.shared;
    let clean = json!({});
    let params_for = |method: &str| match method {
        "session/continue" => json!({"agentConfig": {"cwd": rig.root}}),
        _ => clean.clone(),
    };
    // With nothing blocked, a request that names no chat is allowed: it is a check, not a blanket refusal.
    for method in READING_METHODS {
        crate::project_mcp::admit(shared, method, &params_for(method))
            .await
            .unwrap_or_else(|error| panic!("{method}: a clean folder was refused: {error:?}"));
    }
    // A continue that names neither a chat nor a folder cannot be checked: refused, never allowed.
    let error = crate::project_mcp::admit(shared, "session/continue", &clean)
        .await
        .expect_err("a continue without a chat and a folder was allowed");
    assert_eq!(
        error.server_code.as_deref(),
        Some("projectCommandServerUncheckable")
    );
    // The default folder holds a command server: every method that reads the project is refused without a chat.
    rig.write_config(STDIO_ENTRY);
    for method in READING_METHODS {
        let error = crate::project_mcp::admit(shared, method, &params_for(method))
            .await
            .expect_err(&format!("{method}: the default folder was not checked"));
        assert_eq!(
            error.server_code.as_deref(),
            Some("projectCommandServerBlocked"),
            "{method}"
        );
    }
    rig.remove_config();
    // An open chat's folder is checked too: its folder holds the command server, the default folder does not.
    open_chat(&rig).await;
    chat_folder(&rig);
    for method in READING_METHODS {
        let error = crate::project_mcp::admit(shared, method, &params_for(method))
            .await
            .expect_err(&format!("{method}: an open chat's folder was not checked"));
        assert_eq!(
            error.server_code.as_deref(),
            Some("projectCommandServerBlocked"),
            "{method}"
        );
    }
    rig.finish().await;
}

#[tokio::test]
async fn the_folder_forms_that_resolve_to_the_same_place_are_all_checked() {
    let rig = Rig::new("forms-folders").await;
    let project = rig.root.join("project");
    Rig::write_config_at(&project, STDIO_ENTRY);
    let nested = project.join("src/deep");
    std::fs::create_dir_all(&nested).unwrap();
    std::os::unix::fs::symlink(&project, rig.root.join("link")).unwrap();
    let shared = &rig.core.shared;
    let root = rig.root.display();
    for (name, cwd) in [
        ("absolute", format!("{root}/project")),
        (
            "a folder inside the project",
            format!("{root}/project/src/deep"),
        ),
        ("relative to the default folder", "project".to_owned()),
        ("with a dot", format!("{root}/./project")),
        (
            "with a dot-dot through an existing folder",
            format!("{root}/project/src/../src"),
        ),
        ("through a symlink", format!("{root}/link")),
        ("with a trailing slash", format!("{root}/project/")),
    ] {
        for method in ["session/continue", "session/start"] {
            let params = json!({"agentConfig": {"cwd": cwd}});
            let error = crate::project_mcp::admit(shared, method, &params)
                .await
                .expect_err(&format!("{method}: {name} ({cwd}) was not checked"));
            assert_eq!(
                error.server_code.as_deref(),
                Some("projectCommandServerBlocked"),
                "{method} {name}"
            );
        }
    }
    rig.finish().await;
}

// Vibe Work checks folder forms before handing off start, fork, resume or continue requests. A leading `~` is
// refused because its home expansion cannot be checked here. For `missing/../project`, the project check also
// reads the sibling `project` when `missing` does not exist, matching non-strict `Path.resolve()` in the pinned
// Vibe 3.1.5 source. These tests cover direct admission and the Debug API path through the gate.

async fn reaches_vibe(rig: &Rig, method: &str, params: Value) -> bool {
    let before = rig.sent(method);
    let _ = rig
        .core
        .execute(
            Origin::DebugApi,
            Command::Call {
                method: method.to_owned(),
                params,
                confirmation_token: None,
            },
        )
        .await;
    rig.sent(method) > before
}

#[tokio::test]
async fn a_nonexistent_folder_with_a_dot_dot_is_read_where_vibe_reads_it() {
    let rig = Rig::new("route-forms-dotdot").await;
    let project = rig.root.join("project");
    Rig::write_config_at(
        &project,
        "[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\n",
    );
    let cwd = format!("{}/missing/../project", rig.root.display());
    for (method, params) in [
        ("session/continue", json!({"agentConfig": {"cwd": cwd}})),
        (
            "session/resume",
            json!({"sessionId": "chat", "agentConfig": {"cwd": cwd}}),
        ),
    ] {
        assert!(
            crate::project_mcp::admit(&rig.core.shared, method, &params)
                .await
                .is_err(),
            "{method}: the check did not read {cwd}"
        );
        assert!(
            !reaches_vibe(&rig, method, params).await,
            "{method}: reached Vibe for {cwd}"
        );
    }
    rig.finish().await;
}

#[tokio::test]
async fn a_home_relative_folder_is_never_taken_for_a_clean_one() {
    let rig = Rig::new("route-forms-tilde").await;
    for cwd in [
        "~/project",
        "~",
        "~root/project",
        "./~/project",
        ".//~",
        "./~root/project",
    ] {
        for (method, params) in [
            ("session/continue", json!({"agentConfig": {"cwd": cwd}})),
            (
                "session/resume",
                json!({"sessionId": "chat", "agentConfig": {"cwd": cwd}}),
            ),
        ] {
            assert!(
                crate::project_mcp::admit(&rig.core.shared, method, &params)
                    .await
                    .is_err(),
                "{method}: a folder Vibe reads as {cwd} was allowed without being read"
            );
            assert!(
                !reaches_vibe(&rig, method, params).await,
                "{method}: reached Vibe for {cwd}"
            );
        }
    }
    rig.finish().await;
}

#[tokio::test]
async fn a_folder_written_with_a_tilde_is_refused_with_the_sentence_that_says_what_to_do() {
    let rig = Rig::new("route-forms-tilde-sentence").await;
    let error = crate::project_mcp::admit(
        &rig.core.shared,
        "session/resume",
        &json!({"sessionId": "chat", "agentConfig": {"cwd": "~/project"}}),
    )
    .await
    .expect_err("a folder written with a tilde was allowed");
    assert_eq!(error.code, ErrorCode::Denied);
    assert_eq!(
        error.server_code.as_deref(),
        Some("projectCommandServerFolderForm")
    );
    assert!(
        error.message.contains("full path"),
        "the refusal does not say what to do: {}",
        error.message
    );
    rig.finish().await;
}
