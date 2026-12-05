//! Person-set tool rules shared by native hook calls and Vibe Work MCP tools.
use super::{Arc, LockRecover, Shared, Value, approve_inner, explicit_rules, json, mcp_names};

const RULE_CHANGED: &str = "Not run: the user's tool rule changed while approval was pending. Ask the user to approve a new call.";

/// The rule, its governing config keys, and the source context sampled before approval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ToolRule {
    pub(super) rule: explicit_rules::Rule,
    context: explicit_rules::Context,
    keys: Option<Vec<String>>,
    revisions: Vec<explicit_rules::Revision>,
}

impl ToolRule {
    pub(crate) fn is_ask(&self) -> bool {
        self.rule == explicit_rules::Rule::Ask
    }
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
    let agent_of = |id: &str| {
        shared
            .store
            .runtime(id)
            .and_then(|runtime| {
                runtime
                    .pointer("/activeAgent/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .or_else(|| {
                shared.store.view(id).and_then(|view| {
                    view.state
                        .pointer("/session/agent/name")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
            })
    };
    let agent = agent_of(source).or_else(|| (owner != source).then(|| agent_of(owner)).flatten());
    explicit_rules::Context {
        source: source.to_owned(),
        home: shared.instructions.own_home.clone(),
        roots,
        mode,
        agent,
    }
}

pub(super) fn current_tool_rule(
    shared: &Shared,
    owner: &str,
    source: &str,
    tool: &str,
) -> Result<ToolRule, String> {
    let context = person_context(shared, owner, source);
    let rules = if let Some(tools) = &shared.agent_tools {
        let (rules, revisions) = tools.tool_asks.rules.lock_or_recover().read(&context);
        if shared.ask_grants.advance_revisions(&revisions) {
            shared.emit(super::super::grants::event(shared));
        }
        rules?
    } else {
        explicit_rules::Rules::default()
    };
    let revisions = rules.revisions();
    let runtime = shared
        .store
        .runtime(source)
        .or_else(|| shared.store.runtime(owner))
        .unwrap_or(Value::Null);
    let (rule, keys) = match mcp_names::resolve(tool, &runtime) {
        mcp_names::Resolution::Exact { config_key, .. } => {
            let keys = vec![config_key];
            (rules.for_names(&keys), Some(keys))
        }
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
            (rule, None)
        }
        mcp_names::Resolution::NotProvided => {
            let keys = explicit_rules::governing(tool);
            (rules.for_names(&keys), Some(keys))
        }
    };
    Ok(ToolRule {
        rule,
        context,
        keys,
        revisions,
    })
}

async fn person_rule(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    tool: &str,
) -> Result<ToolRule, String> {
    let shared = shared.clone();
    let (owner, source, tool) = (owner.to_owned(), source.to_owned(), tool.to_owned());
    tokio::task::spawn_blocking(move || current_tool_rule(&shared, &owner, &source, &tool))
        .await
        .map_err(|_| "Not run: cannot check this chat's tool rules.".to_owned())?
}

/// Observe the app-owned file before Settings writes it, so an earlier edit cannot be kept as part of this write.
pub(crate) fn settings_before_write(shared: &Shared) -> Option<explicit_rules::SettingsRules> {
    let tools = shared.agent_tools.as_ref()?;
    let before = tools
        .tool_asks
        .rules
        .lock_or_recover()
        .settings_rules(&shared.instructions.own_home)?;
    if shared
        .ask_grants
        .advance_revisions(&[before.file.clone(), before.binding.clone()])
    {
        shared.emit(super::super::grants::event(shared));
    }
    Some(before)
}

pub(crate) async fn settings_after_write(
    shared: &Arc<Shared>,
    before: Option<explicit_rules::SettingsRules>,
) {
    let Some(tools) = shared.agent_tools.clone() else {
        return;
    };
    let core = shared.clone();
    let changed = tokio::task::spawn_blocking(move || {
        let (after, revisions) = {
            let mut cache = tools.tool_asks.rules.lock_or_recover();
            let after = before
                .as_ref()
                .and_then(|_| cache.settings_rules(&core.instructions.own_home));
            (after, cache.observe_sources())
        };
        if let Some((before, after)) = before.zip(after) {
            let mut contexts = core.ask_grants.rule_contexts();
            contexts.retain(|(owner, context)| {
                person_context(&core, owner, &context.source) == *context
            });
            core.ask_grants
                .advance_settings_revisions(&revisions, &before, &after, &contexts)
        } else {
            core.ask_grants.advance_revisions(&revisions)
        }
    })
    .await;
    match changed {
        Ok(true) => {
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
    person_rule(shared, owner, source_override.unwrap_or(source), tool)
        .await
        .ok()
        .map(|sample| crate::ask::grants::RuleSnapshot {
            was_ask: sample.is_ask(),
            context: sample.context,
            keys: sample.keys,
            revisions: sample.revisions,
        })
}

pub(super) fn never_reason(tool: &str, unmapped: bool) -> String {
    if unmapped {
        format!(
            "Not run: your rule says Never; the provided tool name {tool} could not be matched to one config entry."
        )
    } else if let Some(plain) = tool
        .strip_prefix("mcp_vw.")
        .and_then(vw_vocabulary::own_tool)
    {
        format!("Not run: your rule for \"{plain}\" says Never.")
    } else {
        let tool = tool.strip_prefix("file_system.").unwrap_or(tool);
        format!("Not run: your rule for {tool} says Never.")
    }
}

fn check_answer(admitted: &ToolRule, current: &ToolRule, tool: &str) -> Result<(), String> {
    if current.rule == explicit_rules::Rule::Never {
        return Err(never_reason(tool, current.keys.is_none()));
    }
    if admitted != current {
        return Err(RULE_CHANGED.into());
    }
    Ok(())
}

pub(super) async fn check_retained_ask(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    tool: &str,
    admitted: &ToolRule,
) -> Result<(), String> {
    let configured = format!("mcp_vw.{tool}");
    let current = person_rule(shared, owner, source, &configured).await?;
    check_answer(admitted, &current, &configured)
}

/// A native card can precede the hook. Bind its original rule before the card is visible.
pub(crate) fn record_native_card_rule(shared: &Shared, owner: &str, source: &str, entry: &Value) {
    if let Some(ledger) = crate::one_ask::of(shared) {
        let rule = entry["detail"]["effect"]["toolName"]
            .as_str()
            .filter(|_| entry["detail"]["kind"] == "approval")
            .and_then(|tool| current_tool_rule(shared, owner, source, tool).ok());
        ledger.card_opened_with_rule(entry, rule);
    }
}

fn earlier_ask(
    shared: &Shared,
    owner: &str,
    source: &str,
    call: &str,
    tool: &str,
    input: &Value,
    current: &ToolRule,
) -> Result<bool, String> {
    let rule = crate::one_ask::of(shared).and_then(|ledger| {
        ledger
            .card_rule_for_call(source, call, tool, input)
            .or_else(|| {
                (owner != source)
                    .then(|| ledger.card_rule_for_call(owner, call, tool, input))
                    .flatten()
            })
    });
    let Some(rule) = rule.filter(ToolRule::is_ask) else {
        return Ok(false);
    };
    check_answer(&rule, current, tool)?;
    Ok(true)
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
    let (call, tool) = (field("tool_call_id")?, field("tool_name")?);
    let owner = crate::agent_tools::hook_rules::parent_session_id(
        payload,
        "parent_session_id",
        source,
        "Not run: invalid parent_session_id in the tool check.",
    )?;
    let admission = crate::stops::HookAdmission::admit(shared, source, owner, payload).await?;
    let admitted = person_rule(shared, owner, source, tool).await?;
    admission.check(shared)?;
    // The native bash card omits the hook-only timeout. Match the rest of the input exactly.
    let native_effect = person_rule_runtime_effect(tool, &payload["tool_input"]);
    let earlier_card = earlier_ask(
        shared,
        owner,
        source,
        call,
        tool,
        &native_effect["input"],
        &admitted,
    )?;
    let decision = match admitted.rule {
        explicit_rules::Rule::Unset => Ok(()),
        explicit_rules::Rule::Never => Err(never_reason(tool, admitted.keys.is_none())),
        explicit_rules::Rule::Ask => {
            if !earlier_card {
                let detail = json!({"kind":"approval", "vwPersonToolRule":true,
                    "effect":person_rule_effect(tool, &payload["tool_input"]),
                    "requiredPermissions":[]});
                approve_person_rule(shared, owner, source, call, detail).await?;
                admission.check(shared)?;
            }
            let current = person_rule(shared, owner, source, tool).await?;
            admission.check(shared)?;
            check_answer(&admitted, &current, tool)?;
            if !earlier_card && let Some(ledger) = crate::one_ask::of(shared) {
                ledger.note_person_ask_yes(&[source, owner], call, &native_effect);
            }
            Ok(())
        }
    };
    admission.check(shared)?;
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
#[cfg(test)]
pub(super) async fn permission(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    call: &str,
    tool: &str,
    args: &Value,
) -> Result<bool, String> {
    settle_permission(shared, owner, source, call, tool, args)
        .await
        .map(|rule| rule.is_ask())
}

pub(super) async fn settle_permission(
    shared: &Arc<Shared>,
    owner: &str,
    source: &str,
    call: &str,
    tool: &str,
    args: &Value,
) -> Result<ToolRule, String> {
    let configured = format!("mcp_vw.{tool}");
    let admitted = person_rule(shared, owner, source, &configured).await?;
    let earlier_card = earlier_ask(shared, owner, source, call, &configured, args, &admitted)?;
    let explicit = admitted.rule;
    #[cfg(test)]
    if source == "grant-race-fixture" {
        super::race_tests::READY.notify_one();
        super::race_tests::CONTINUE.notified().await;
    }
    let grant_covers = if explicit == explicit_rules::Rule::Unset {
        false
    } else {
        let entry = grant_entry(&configured, args);
        let (covered, removed) =
            shared
                .ask_grants
                .person_rule_match(owner, &entry, explicit, &admitted.context);
        if removed {
            shared.emit(super::super::grants::event(shared));
        }
        covered
    };
    match explicit {
        explicit_rules::Rule::Unset => (),
        explicit_rules::Rule::Never => return Err(never_reason(&configured, false)),
        explicit_rules::Rule::Ask => {
            if !earlier_card && !grant_covers {
                let detail = json!({"kind":"approval", "vwPersonToolRule":true,
                    "effect":{"kind":"tool", "toolName":configured,
                    "input":args}, "requiredPermissions":[]});
                approve_person_rule(shared, owner, source, call, detail).await?;
            }
            let current = person_rule(shared, owner, source, &configured).await?;
            check_answer(&admitted, &current, &configured)?;
        }
    }
    Ok(admitted)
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
