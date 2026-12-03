//! Person-set tool rules shared by native hook calls and Vibe Work MCP tools.
use super::{Arc, LockRecover, Shared, Value, approve_inner, explicit_rules, json, mcp_names};

async fn person_rules(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
) -> Result<(explicit_rules::Rules, explicit_rules::Context), String> {
    let context = person_context(shared, owner, source);
    let Some(tools) = shared.agent_tools.clone() else {
        // No hook or MCP bridge exists in this core (offline fixtures and unavailable tools).
        return Ok((explicit_rules::Rules::default(), context));
    };
    let lookup = context.clone();
    let (rules, revisions) =
        tokio::task::spawn_blocking(move || tools.tool_asks.rules.lock_or_recover().read(&lookup))
            .await
            .map_err(|_| "Not run: cannot check this chat's tool rules.".to_owned())?;
    if shared.ask_grants.advance_revisions(&revisions) {
        shared.emit(super::super::grants::event(shared));
    }
    Ok((rules?, context))
}

pub(super) fn person_context(
    shared: &Shared,
    owner: &str,
    source: &str,
) -> explicit_rules::Context {
    let mode = shared
        .access
        .remembered(source)
        .or_else(|| shared.access.remembered(owner))
        .unwrap_or_else(|| explicit_rules::UNKNOWN_POLICY.to_owned());
    let roots = crate::processes::contexts(&shared.store)
        .into_iter()
        .find(|c| c.session_id == source)
        .or_else(|| {
            crate::processes::contexts(&shared.store)
                .into_iter()
                .find(|c| c.session_id == owner)
        })
        .map(|c| c.folders)
        .unwrap_or_default();
    let agent = shared
        .store
        .runtime(source)
        .or_else(|| shared.store.runtime(owner))
        .and_then(|runtime| {
            runtime
                .pointer("/activeAgent/name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| {
            shared
                .store
                .view(source)
                .or_else(|| shared.store.view(owner))
                .and_then(|view| {
                    view.state
                        .pointer("/session/agent/name")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
        });
    explicit_rules::Context {
        source: source.to_owned(),
        home: shared.instructions.own_home.clone(),
        roots,
        mode,
        agent,
    }
}

async fn person_rule_with_context(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    tool: &str,
) -> Result<
    (
        explicit_rules::Rule,
        bool,
        explicit_rules::Context,
        Vec<explicit_rules::Revision>,
    ),
    String,
> {
    let (rules, context) = person_rules(shared, owner, source).await?;
    let revisions = rules.revisions();
    let runtime = shared
        .store
        .runtime(source)
        .or_else(|| shared.store.runtime(owner))
        .unwrap_or(Value::Null);
    let (rule, unmapped) = match mcp_names::resolve(tool, &runtime) {
        mcp_names::Resolution::Exact { config_key, .. } => (rules.for_names(&[config_key]), false),
        mcp_names::Resolution::Unmapped { servers } => {
            // A provided route without a unique raw config key cannot bypass a person's rule.
            // If Vibe has not published the source catalogue, every explicit rule is a candidate.
            let rule = if servers.is_empty() {
                rules.for_any_mcp()
            } else {
                servers
                    .iter()
                    .fold(explicit_rules::Rule::Unset, |decision, server| {
                        decision.stricter(rules.for_server(server))
                    })
            };
            (rule, true)
        }
        mcp_names::Resolution::NotProvided => {
            (rules.for_names(&explicit_rules::governing(tool)), false)
        }
    };
    Ok((rule, unmapped, context, revisions))
}

async fn person_rule(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    tool: &str,
) -> Result<(explicit_rules::Rule, bool), String> {
    person_rule_with_context(shared, owner, source, tool)
        .await
        .map(|(rule, unmapped, _, _)| (rule, unmapped))
}

/// Observe previously sampled sources after a Vibe-owned settings write.
pub(crate) async fn observe_sources(shared: &Arc<Shared>) {
    let Some(tools) = shared.agent_tools.clone() else {
        return;
    };
    let revisions = tokio::task::spawn_blocking(move || {
        tools.tool_asks.rules.lock_or_recover().observe_sources()
    })
    .await;
    match revisions {
        Ok(revisions) if shared.ask_grants.advance_revisions(&revisions) => {
            shared.emit(super::super::grants::event(shared));
        }
        Err(error) => {
            tracing::warn!(%error, "could not observe rule sources after settings write");
            if shared.ask_grants.end_tools(|_| true) {
                shared.emit(super::super::grants::event(shared));
            }
        }
        _ => {}
    }
}

/// Remember the effective rule at the person's Session choice; an unreadable rule fails closed later.
pub(super) async fn grant_rule(
    shared: &Arc<Shared>,
    pending: &crate::ask::grants::Pending,
    source_override: Option<&str>,
) -> Option<crate::ask::grants::RuleSnapshot> {
    let (owner, source, tool) = pending.rule_target()?;
    person_rule_with_context(shared, owner, source_override.unwrap_or(source), tool)
        .await
        .ok()
        .map(
            |(rule, _, context, revisions)| crate::ask::grants::RuleSnapshot {
                was_ask: rule == explicit_rules::Rule::Ask,
                context,
                revisions,
            },
        )
}

fn never_reason(tool: &str, unmapped: bool) -> String {
    if unmapped {
        format!(
            "Not run: your rule says Never; the provided tool name {tool} could not be matched to one config entry."
        )
    } else {
        let tool = tool.strip_prefix("file_system.").unwrap_or(tool);
        format!("Not run: your rule for {tool} says Never.")
    }
}

/// Display Vibe's own Never refusal with the same sentence as the app hook. The upstream
/// approval source and exact denial identify this rule; status, code and decision stay refused.
pub(crate) fn project_never(value: &mut Value) {
    fn state(value: &mut Value, tool: Option<&str>) {
        let Some(upstream) = value["error"]["message"].as_str() else {
            return;
        };
        let Some(name) = upstream
            .strip_prefix("Tool 'vw_")
            .and_then(|text| text.strip_suffix("' is permanently disabled"))
            .filter(|name| vw_agent_tools::wire::tools::SESSION_TOOLS.contains(name))
        else {
            return;
        };
        let configured = format!("mcp_vw.{name}");
        if value["approvalSource"] != "never"
            || value["error"]["code"] != "tool_denied"
            || tool.is_some_and(|tool| tool != configured)
        {
            return;
        }
        let upstream = upstream.to_owned();
        let reason = never_reason(&configured, false);
        for pointer in [
            "/error/message",
            "/output/error/message",
            "/display/message",
        ] {
            if let Some(message) = value.pointer_mut(pointer)
                && message.as_str() == Some(upstream.as_str())
            {
                *message = json!(reason);
            }
        }
        value["outputText"] = json!(reason);
    }
    if value["type"] == "effect" {
        let tool = value["detail"]["toolName"].as_str().map(str::to_owned);
        if let Some(tool) = tool.filter(|tool| tool.starts_with("mcp_vw."))
            && let Some(body) = value.get_mut("state")
        {
            state(body, Some(&tool));
        }
        return;
    }
    if value["path"] == "/state" {
        if let Some(body) = value.get_mut("value") {
            state(body, None);
        }
        return;
    }
    match value {
        Value::Array(items) => items.iter_mut().for_each(project_never),
        Value::Object(fields) => {
            // Only protocol containers: a tool's inputs and outputs remain verbatim.
            for key in ["state", "history", "entries", "items", "entry", "patch"] {
                if let Some(body) = fields.get_mut(key) {
                    project_never(body);
                }
            }
        }
        _ => {}
    }
}

fn person_rule_effect(tool: &str, input: &Value) -> Value {
    let text = |key| input.get(key).and_then(Value::as_str);
    if tool == "file_system.write_file"
        && let (Some(path), Some(content)) = (text("file_path"), text("content"))
    {
        return json!({"kind":"file_write", "toolName":tool,
            "input":{"filePath":path, "content":content}});
    }
    if tool == "file_system.edit"
        && let (Some(path), Some(old), Some(new)) =
            (text("file_path"), text("old_string"), text("new_string"))
        && input.get("replace_all").is_none_or(Value::is_boolean)
    {
        return json!({"kind":"file_edit", "toolName":tool,
            "input":{"filePath":path, "oldString":old, "newString":new,
                "replaceAll":input["replace_all"].as_bool().unwrap_or(false)}});
    }
    json!({"kind":"tool", "toolName":tool, "input":input})
}

fn person_rule_runtime_effect(tool: &str, input: &Value) -> Value {
    // Vibe's bash approval shows only the command, even when the hook also received a timeout.
    if tool == "file_system.bash"
        && let Some(command) = input.get("command").and_then(Value::as_str)
    {
        return json!({"kind":"shell", "toolName":tool, "input":{"command":command}});
    }
    let mut native = input.clone();
    if let Some(map) = native.as_object_mut() {
        match tool {
            "file_system.read_file" | "file_system.write_file" => {
                if let Some(path) = map.remove("file_path") {
                    map.insert("path".into(), path);
                }
            }
            _ => {}
        }
    }
    json!({"kind":"tool", "toolName":tool, "input":native})
}

#[cfg(test)]
fn native_grant_covers_person_ask(
    shared: &Shared,
    session: &str,
    tool: &str,
    args: &Value,
) -> bool {
    let entry = json!({"detail":{"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":tool, "input":args}}});
    shared.ask_grants.matching(session, &entry).is_some()
}

/// The hook credential calls this before Vibe executes a native or provided tool.
pub(crate) async fn person_rule_in_hook(
    shared: &Arc<Shared>,
    payload: &Value,
) -> Result<(), String> {
    let field = |key: &str| {
        payload[key]
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= 256)
            .ok_or_else(|| format!("Not run: missing {key} in the tool check."))
    };
    let source = field("session_id")?;
    let call = field("tool_call_id")?;
    let tool = field("tool_name")?;
    let owner = payload["parent_session_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or(source);
    let ticket = crate::stops::hook_ticket(shared, source, owner)?;
    let (rule, unmapped) = person_rule(shared, owner, source, tool).await?;
    let decision = match rule {
        explicit_rules::Rule::Unset => Ok(()),
        explicit_rules::Rule::Never => Err(never_reason(tool, unmapped)),
        explicit_rules::Rule::Ask => {
            // Vibe's native card can arrive before the hook on Windows. Match the
            // complete input on that card, whose bash shape omits hook-only timeout.
            let native_effect = person_rule_runtime_effect(tool, &payload["tool_input"]);
            let earlier_card = crate::one_ask::of(shared).is_some_and(|ledger| {
                ledger.card_yes_for_call(source, call, tool, &native_effect["input"])
                    || ledger.card_yes_for_call(owner, call, tool, &native_effect["input"])
            });
            if !earlier_card {
                let detail = json!({"kind":"approval", "vwPersonToolRule":true,
                    "effect":person_rule_effect(tool, &payload["tool_input"]),
                    "requiredPermissions":[]});
                approve_person_rule(shared, owner, source, call, detail).await?;
            }
            let (rule, unmapped) = person_rule(shared, owner, source, tool).await?;
            if rule == explicit_rules::Rule::Never {
                return Err(never_reason(tool, unmapped));
            }
            if !earlier_card && let Some(ledger) = crate::one_ask::of(shared) {
                ledger.note_person_ask_yes(&[source, owner], call, &native_effect);
            }
            Ok(())
        }
    };
    crate::stops::hook_ticket_still(shared, source, owner, ticket)?;
    decision
}
/// Match the same browser package scope as an ordinary app card, when one applies.
fn grant_entry(tool: &str, args: &Value) -> Value {
    let mut entry = json!({"detail":{"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":tool, "input":args}}});
    let tier = match tool {
        "mcp_vw.browser_act" => crate::chrome_control::builtin_required(args),
        "mcp_vw.chrome_execute" if args.get("steps").is_some() => {
            crate::chrome_control::batch_steps(args)
                .ok()
                .and_then(|steps| {
                    steps
                        .iter()
                        .map(|step| vw_ask::chrome::actions::required("chrome_execute", step))
                        .collect::<Option<Vec<_>>>()
                })
                .and_then(|tiers| tiers.into_iter().max())
        }
        "mcp_vw.chrome_execute" => vw_ask::chrome::actions::required("chrome_execute", args),
        _ => None,
    };
    if let Some(tier) = tier {
        let mut package = entry.clone();
        package["vwToolAsk"] = json!(true);
        package["detail"]["vwBrowserTier"] = json!(tier as u8);
        if super::super::grants::scope_of(&package).keeps() {
            entry = package;
        }
    }
    entry
}

/// Applies the person-set rule before the ordinary access-mode card.
pub(super) async fn permission(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    call: &str,
    tool: &str,
    args: &Value,
) -> Result<bool, String> {
    let configured = format!("mcp_vw.{tool}");
    let (explicit, _, context, _) =
        person_rule_with_context(shared, owner, source, &configured).await?;
    #[cfg(test)]
    if source == "grant-race-fixture" {
        super::race_tests::READY.notify_one();
        super::race_tests::CONTINUE.notified().await;
    }
    let grant_covers = if explicit == explicit_rules::Rule::Unset {
        false
    } else {
        let entry = grant_entry(&configured, args);
        let (covered, removed) = shared
            .ask_grants
            .person_rule_match(owner, &entry, explicit, &context);
        if removed {
            shared.emit(super::super::grants::event(shared));
        }
        covered
    };
    let explicit_approved = match explicit {
        explicit_rules::Rule::Unset => false,
        explicit_rules::Rule::Never => return Err(never_reason(&configured, false)),
        explicit_rules::Rule::Ask => {
            let earlier_card = crate::one_ask::of(shared).is_some_and(|ledger| {
                ledger.card_yes_for_call(source, call, &configured, args)
                    || ledger.card_yes_for_call(owner, call, &configured, args)
            });
            if !earlier_card && !grant_covers {
                let detail = json!({"kind":"approval", "vwPersonToolRule":true,
                    "effect":{"kind":"tool", "toolName":configured,
                    "input":args}, "requiredPermissions":[]});
                approve_person_rule(shared, owner, source, call, detail).await?;
            }
            if person_rule(shared, owner, source, &configured).await?.0
                == explicit_rules::Rule::Never
            {
                return Err(never_reason(&configured, false));
            }
            true
        }
    };
    Ok(explicit_approved)
}

async fn approve_person_rule(
    shared: &Arc<Shared>,
    session: &str,
    source: &str,
    call: &str,
    detail: Value,
) -> Result<(), String> {
    // A per-tool Ask always asks for this call, even if an earlier mode-level session grant exists.
    approve_inner(shared, session, source, call, detail, false, true)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit_preview::Previews;
    use crate::files_scope::{RealFs, Scope};

    #[test]
    fn native_person_rule_file_cards_attach_the_regular_diff_preview() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("calc.py"), "value = 1\n").unwrap();
        let scope = Scope {
            session: dir.path().to_path_buf(),
            cwd: None,
            picked: Vec::new(),
            home: None,
            hidden: true,
        };
        for (id, tool, args, kind) in [
            (
                "write",
                "file_system.write_file",
                json!({"file_path":"calc.py", "content":"value = 2\n"}),
                "file_write",
            ),
            (
                "edit",
                "file_system.edit",
                json!({"file_path":"calc.py", "old_string":"value = 1", "new_string":"value = 2", "replace_all":false}),
                "file_edit",
            ),
        ] {
            let mut card = json!({"type":"callback", "sessionId":"chat", "callbackId":id,
                "state":{"status":"open"}, "detail":{"kind":"approval", "vwPersonToolRule":true,
                "effect":person_rule_effect(tool, &args)}});
            Previews::default().project(&mut card, &|_, effect| {
                crate::edit_preview::preview(effect, &scope, &RealFs, &str::to_owned)
            });
            assert_eq!(card["detail"]["effect"]["kind"], kind);
            assert_eq!(card["detail"]["effect"]["input"]["filePath"], "calc.py");
            assert!(
                card.pointer("/detail/effect/vwPreview/lines")
                    .and_then(Value::as_array)
                    .is_some_and(|lines| !lines.is_empty()),
                "{card}"
            );
        }
        assert_eq!(
            person_rule_effect("file_system.bash", &json!({"command":"pwd"})),
            json!({"kind":"tool", "toolName":"file_system.bash", "input":{"command":"pwd"}})
        );
        assert_eq!(
            person_rule_effect("file_system.write_file", &json!({"content":"x"})),
            json!({"kind":"tool", "toolName":"file_system.write_file", "input":{"content":"x"}})
        );
    }

    #[test]
    fn person_rule_yes_carries_to_only_the_same_native_call() {
        for (tool, hook_args, native_args) in [
            (
                "file_system.read_file",
                json!({"file_path":"x.txt", "offset":2, "limit":4}),
                json!({"path":"x.txt", "offset":2, "limit":4}),
            ),
            (
                "file_system.bash",
                json!({"command":"echo hi", "timeout":15}),
                json!({"command":"echo hi"}),
            ),
            (
                "file_system.write_file",
                json!({"file_path":"x.txt", "content":"hi"}),
                json!({"path":"x.txt", "content":"hi"}),
            ),
            (
                "file_system.edit",
                json!({"file_path":"x.txt", "old_string":"a", "new_string":"b", "replace_all":false}),
                json!({"file_path":"x.txt", "old_string":"a", "new_string":"b", "replace_all":false}),
            ),
        ] {
            let ledger = crate::one_ask::Ledger::default();
            let effect = person_rule_runtime_effect(tool, &hook_args);
            if tool == "file_system.bash" {
                assert_eq!(effect["kind"], "shell");
            }
            ledger.note_person_ask_yes(&["chat-a"], "call123", &effect);
            let native = json!({"type":"callback", "sessionId":"chat-a", "callbackId":"approval-call123-1234abcd",
                "detail":{"kind":"approval", "effect":{"kind":"tool", "toolName":tool, "input":native_args}}});
            assert!(
                !ledger.answer_for_card(&json!({"type":"callback", "sessionId":"chat-b",
                "callbackId":"approval-call123-1234abcd", "detail":native["detail"]})),
                "{tool}"
            );
            assert!(ledger.answer_for_card(&native), "{tool}");
            assert!(!ledger.answer_for_card(&native), "{tool}");
        }
    }

    #[test]
    fn native_first_bash_card_matches_the_full_native_input_once() {
        let ledger = crate::one_ask::Ledger::default();
        let hook = json!({"command":"echo hi", "timeout":10});
        let native = person_rule_runtime_effect("file_system.bash", &hook);
        assert_eq!(native["input"], json!({"command":"echo hi"}));
        let card = json!({"type":"callback", "sessionId":"chat-a",
            "callbackId":"approval-call123-1234abcd",
            "detail":{"kind":"approval", "effect":native}});
        ledger.card_opened(&card);
        ledger.card_answered(
            "chat-a",
            "approval-call123-1234abcd",
            &crate::one_ask::approve_once(),
            crate::Origin::Ui,
        );
        assert!(!ledger.card_yes_for_call("chat-a", "call123", "file_system.bash", &hook));
        assert!(!ledger.card_yes_for_call(
            "chat-b",
            "call123",
            "file_system.bash",
            &card["detail"]["effect"]["input"]
        ));
        assert!(!ledger.card_yes_for_call(
            "chat-a",
            "call124",
            "file_system.bash",
            &card["detail"]["effect"]["input"]
        ));
        assert!(!ledger.card_yes_for_call(
            "chat-a",
            "call123",
            "file_system.read_file",
            &card["detail"]["effect"]["input"]
        ));
        assert!(!ledger.card_yes_for_call(
            "chat-a",
            "call123",
            "file_system.bash",
            &json!({"command":"echo bye"})
        ));
        assert!(ledger.card_yes_for_call(
            "chat-a",
            "call123",
            "file_system.bash",
            &card["detail"]["effect"]["input"]
        ));
        assert!(!ledger.card_yes_for_call(
            "chat-a",
            "call123",
            "file_system.bash",
            &card["detail"]["effect"]["input"]
        ));
        assert!(ledger.card_said_yes(
            "chat-a",
            "file_system.bash",
            &card["detail"]["effect"]["input"]
        ));
        ledger.card_answer_failed("chat-a", "approval-call123-1234abcd");
        assert!(!ledger.card_yes_for_call(
            "chat-a",
            "call123",
            "file_system.bash",
            &card["detail"]["effect"]["input"]
        ));

        let refused = json!({"type":"callback", "sessionId":"chat-a",
            "callbackId":"approval-call124-1234abcd",
            "detail":{"kind":"approval", "effect":{"kind":"shell",
                "toolName":"file_system.bash", "input":{"command":"echo hi"}}}});
        ledger.card_opened(&refused);
        ledger.card_answered(
            "chat-a",
            "approval-call124-1234abcd",
            &json!({"type":"approval", "decision":{"type":"deny"}}),
            crate::Origin::Ui,
        );
        assert!(!ledger.card_yes_for_call(
            "chat-a",
            "call124",
            "file_system.bash",
            &refused["detail"]["effect"]["input"]
        ));
    }

    #[test]
    fn child_person_rule_preview_reads_the_child_folder() {
        let mut card = json!({"type":"callback", "sessionId":"parent", "vwSourceSession":"child",
            "callbackId":"child-write", "state":{"status":"open"},
            "detail":{"effect":{"kind":"file_write", "input":{"filePath":"x.txt", "content":"hi"}}}});
        Previews::default().project(&mut card, &|session, _| {
            assert_eq!(session, "child");
            Some(json!({"lines":[]}))
        });
        assert_eq!(card["detail"]["effect"]["vwPreview"]["lines"], json!([]));
    }

    #[tokio::test]
    async fn native_session_grant_covers_person_ask_only_in_that_chat() {
        let core = crate::offline_core::start("person-rule-native-session").await;
        let shared = &core.shared;
        let tool = "mcp_vw.process_start";
        let args = json!({"command":"echo hi", "cwd":"/work"});
        let entry = json!({"type":"callback", "sessionId":"first", "callbackId":"approval-call-a-1234abcd",
            "detail":{"kind":"approval", "effect":{"kind":"tool", "toolName":tool,
                "input":args}, "requiredPermissions":[]}});
        let scope = crate::ask::grants::scope_of(&entry);
        assert!(scope.keeps(), "native card must offer Session");
        shared
            .ask_grants
            .note_callback("native-card", "first", "first", scope);
        shared
            .ask_grants
            .keep(
                shared.ask_grants.claim("native-card").unwrap(),
                vw_ask::AnsweredBy::Person,
                1,
            )
            .unwrap();
        assert!(native_grant_covers_person_ask(shared, "first", tool, &args));
        assert!(!native_grant_covers_person_ask(
            shared, "second", tool, &args
        ));
        assert!(!native_grant_covers_person_ask(
            shared,
            "first",
            tool,
            &json!({"command":"echo elsewhere", "cwd":"/work"}),
        ));
    }
}

#[cfg(test)]
#[path = "person_policy_copy_tests.rs"]
mod copy_tests;
