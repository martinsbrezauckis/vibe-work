use super::*;

#[tokio::test]
async fn rule_revision_native_and_app_hooks_reject_a_changed_ask_after_the_answer() {
    let mut checked = Vec::new();
    for (tool, key, input) in [
        ("file_system.bash", "bash", json!({"command":"echo hi"})),
        ("mcp_vw.search", "vw_search", json!({"query":"needle"})),
    ] {
        let fixture = crate::feature_test_core::Fixture::new().await;
        let project = fixture.root.join("project");
        fixture.load("rule-chat", &project, &[], true);
        let config = project.join(".vibe/config.toml");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        let write_rule = |pattern: &str| {
            std::fs::write(
                &config,
                format!("[tools.{key}]\npermission = 'ask'\nallowlist = ['{pattern}']\n"),
            )
            .unwrap();
        };
        write_rule("first");
        let shared = fixture.core.shared.clone();
        let task = tokio::spawn(async move {
            if let Some(app_tool) = tool.strip_prefix("mcp_vw.") {
                super::super::permission(
                    &shared,
                    "rule-chat",
                    "rule-chat",
                    "call",
                    app_tool,
                    &input,
                )
                .await
            } else {
                super::super::person_rule_in_hook(
                    &shared,
                    &json!({"session_id":"rule-chat",
                    "tool_call_id":"call", "tool_name":tool, "tool_input":input}),
                )
                .await
            }
        });
        let ask = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(ask) = fixture.core.asks().into_iter().next() {
                    break ask;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the original Ask opens a card");
        write_rule("second");
        super::super::answer_by(
            &fixture.core.shared,
            crate::Origin::Ui,
            "rule-chat",
            ask.id.strip_prefix("callback:").unwrap(),
            &json!({"decision":{"type":"approve"}}),
            vw_ask::AnsweredBy::Person,
        )
        .unwrap();
        let result = task.await.unwrap();
        fixture.finish().await;
        checked.push((tool, result));
    }
    for (tool, result) in checked {
        assert!(
            result
                .unwrap_err()
                .contains("tool rule changed while approval was pending"),
            "{tool}"
        );
    }
}

#[tokio::test]
async fn rule_revision_project_change_and_cache_refresh_keep_the_other_chat_grant() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let first = f.root.join("project-a");
    f.load("chat-a", &first, &[], false);
    f.load("chat-b", &f.root.join("project-b"), &[], false);
    let project_rule = first.join(".vibe/config.toml");
    std::fs::create_dir_all(project_rule.parent().unwrap()).unwrap();
    std::fs::write(&project_rule, "# project rule\n").unwrap();
    let cache = shared
        .instructions
        .own_home
        .join("managed_config_cache.json");
    let write_cache = |stored_at: u64, payload: &str| {
        std::fs::write(
            &cache,
            json!({"fixture":{"stored_at":stored_at,"payload":payload}}).to_string(),
        )
        .unwrap();
    };
    write_cache(10, "");
    let tool = "mcp_vw.process_start";
    let entry = json!({"detail":{"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":tool,
        "input":{"command":"echo hi", "cwd":"/work"}}}});
    for chat in ["chat-a", "chat-b"] {
        let scope = super::super::super::grants::scope_of(&entry);
        shared.ask_grants.note_callback(chat, chat, chat, scope);
        let mut pending = shared.ask_grants.claim(chat).unwrap();
        super::super::capture_claimed_rule(shared, &mut pending).await;
        shared
            .ask_grants
            .keep_for_answer(pending, vw_ask::AnsweredBy::Person, 1)
            .unwrap();
    }
    std::fs::write(&project_rule, "# project edit\n").unwrap();
    super::super::turn_sources::sample(&f.core, "chat-a")
        .await
        .unwrap();
    assert!(shared.ask_grants.matching("chat-a", &entry).is_none());
    assert!(shared.ask_grants.matching("chat-b", &entry).is_some());

    write_cache(11, "");
    super::super::turn_sources::sample(&f.core, "chat-a")
        .await
        .unwrap();
    let unchanged = shared.ask_grants.matching("chat-b", &entry).is_some();
    write_cache(12, "[tools.vw_process_start]\npermission = 'never'\n");
    super::super::turn_sources::sample(&f.core, "chat-a")
        .await
        .unwrap();
    assert!(shared.ask_grants.matching("chat-b", &entry).is_none());

    f.finish().await;
    assert!(
        unchanged,
        "refreshing the unchanged managed policy revoked chat B's grant"
    );
}

#[tokio::test]
async fn rule_revision_delegated_browser_receipt_checks_the_child_at_dispatch() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let project = f.root.join("child-project");
    f.load("owner", &f.root.join("owner-project"), &[], true);
    f.load("child", &project, &[], true);
    shared
        .agent_tools
        .as_ref()
        .unwrap()
        .table
        .for_session("owner")
        .unwrap();
    let config = project.join(".vibe/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let original = "[tools.vw_browser_act]\npermission = 'ask'\nallowlist = ['first']\n";
    let mut results = Vec::new();
    for mode in ["accept-edits", "auto-approve"] {
        for change in ["unchanged", "different-ask", "never"] {
            for chat in ["owner", "child"] {
                shared
                    .access
                    .observe_runtime(chat, &json!({"activeAgent":{"name":mode}}));
            }
            std::fs::write(&config, original).unwrap();
            let payload = json!({"session_id":"child", "parent_session_id":"owner",
                "tool_call_id":format!("{mode}/{change}"), "tool_name":"mcp_vw.browser_act",
                "tool_input":{"action":"navigate", "url":"http://localhost/"}});
            let shared_clone = shared.clone();
            let task = tokio::spawn(async move { issue(&shared_clone, &payload).await });
            let ask = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(ask) = f.core.asks().into_iter().next() {
                        break ask;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the child Ask opens a card");
            let ask_session = ask.session.as_deref().unwrap();
            super::super::answer_by(
                shared,
                crate::Origin::Ui,
                ask_session,
                ask.id.strip_prefix("callback:").unwrap(),
                &json!({"decision":{"type":"approve"}}),
                vw_ask::AnsweredBy::Person,
            )
            .unwrap();
            let mut args = task.await.unwrap().unwrap();
            let key = args[names::RECEIPT_FIELD].as_str().unwrap();
            let calls = super::super::calls(shared).unwrap();
            assert!(!mark(
                calls,
                key,
                "browser_act",
                Announcement::without_effect("owner", Origin::Fixture)
            ));
            assert!(mark(
                calls,
                key,
                "browser_act",
                Announcement::without_effect("child", Origin::Fixture)
            ));
            match change {
                "different-ask" => {
                    std::fs::write(&config, original.replace("first", "second")).unwrap();
                }
                "never" => std::fs::write(&config, original.replace("ask", "never")).unwrap(),
                _ => {}
            }
            let result = take(shared, "owner", "browser_act", &mut args)
                .unwrap()
                .execution
                .unwrap()
                .await;
            assert!(take(shared, "owner", "browser_act", &mut args).is_err());
            results.push((mode, change, result.unwrap_err()));
        }
    }
    f.finish().await;
    for (mode, change, reason) in results {
        let expected = match change {
            "different-ask" => "rule changed while input was waiting",
            "never" => "rule now says Never",
            _ => "preview is not available",
        };
        assert!(reason.contains(expected), "{mode}/{change}: {reason}");
    }
}

#[tokio::test]
async fn rule_revision_native_card_opened_before_the_hook_retains_its_own_rule() {
    let f = crate::feature_test_core::Fixture::new().await;
    let project = f.root.join("project");
    f.load("chat", &project, &[], true);
    let shared = &f.core.shared;
    let config = project.join(".vibe/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    let (client, _server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let conn =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("chat", conn, (0, 1));
    let slot = Arc::new(std::sync::OnceLock::new());
    assert!(slot.set(Arc::downgrade(shared)).is_ok());
    let open = crate::pump::callback_handler(slot);
    let original = "[tools.bash]\npermission = 'ask'\nallowlist = ['first']\n";
    let mut stale = None;
    for changed in [false, true] {
        std::fs::write(&config, original).unwrap();
        let call = if changed { "changed" } else { "same" };
        let callback = format!("approval-{call}-12345678");
        let entry = json!({"id":callback, "callbackId":callback,"sessionId":"chat","type":"callback",
            "detail":{"kind":"approval","requiredPermissions":[],"choices":["approve","deny"],
                "effect":{"kind":"shell","toolName":"file_system.bash","input":{"command":"echo hi"}}}});
        let request = vw_rpc::ServerRequest {
            id: json!(call),
            method: "callback/call".into(),
            params: json!({"callback":entry}),
            channel_id: Some(1),
        };
        assert_eq!(open(request).await.unwrap()["accepted"], true);
        if changed {
            std::fs::write(&config, original.replace("first", "second")).unwrap();
        }
        crate::one_ask::of(shared).unwrap().card_answered(
            "chat",
            &callback,
            &crate::one_ask::approve_once(),
            crate::Origin::Ui,
        );
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            super::super::person_rule_in_hook(
                shared,
                &json!({"session_id":"chat","tool_call_id":call,"tool_name":"file_system.bash",
                "tool_input":{"command":"echo hi"}}),
            ),
        )
        .await
        .expect("the earlier native card settles the hook without opening a second card");
        if changed {
            stale = Some(result);
        } else {
            assert!(result.is_ok(), "unchanged early card: {result:?}");
        }
    }
    f.finish().await;
    assert!(
        stale
            .unwrap()
            .unwrap_err()
            .contains("tool rule changed while approval was pending")
    );
}

#[tokio::test]
async fn rule_revision_settings_write_retains_only_the_unchanged_governing_rule() {
    let f = crate::feature_test_core::Fixture::new().await;
    f.load("chat", &f.root.join("project"), &[], false);
    let shared = &f.core.shared;
    let config = shared.instructions.own_home.join("config.toml");
    let initial = "active_model = 'old'\n[tools.vw_process_start]\npermission = 'ask'\nallowlist = ['first']\n[tools.other]\npermission = 'always'\n";
    std::fs::write(&config, initial).unwrap();
    let entry = json!({"detail":{"kind":"approval", "requiredPermissions":[],
        "effect":{"kind":"tool", "toolName":"mcp_vw.process_start",
        "input":{"command":"echo hi", "cwd":"/work"}}}});
    let scope = super::super::super::grants::scope_of(&entry);
    shared
        .ask_grants
        .note_callback("settings", "chat", "chat", scope);
    let mut pending = shared.ask_grants.claim("settings").unwrap();
    super::super::capture_claimed_rule(shared, &mut pending).await;
    let grant = shared
        .ask_grants
        .keep_for_answer(pending, vw_ask::AnsweredBy::Person, 1)
        .unwrap();

    let after_model = initial.replace("'old'", "'new'");
    let before = super::super::settings_before_write(shared);
    std::fs::write(&config, &after_model).unwrap();
    super::super::settings_after_write(shared, before).await;
    let after_default = shared.ask_grants.matching("chat", &entry).map(|g| g.id);
    let after_other = after_model.split("[tools.other]").next().unwrap();
    let before = super::super::settings_before_write(shared);
    std::fs::write(&config, after_other).unwrap();
    super::super::settings_after_write(shared, before).await;
    let after_removal = shared.ask_grants.matching("chat", &entry).map(|g| g.id);
    let before = super::super::settings_before_write(shared);
    std::fs::write(&config, after_other.replace("first", "second")).unwrap();
    super::super::settings_after_write(shared, before).await;
    assert!(shared.ask_grants.matching("chat", &entry).is_none());

    f.finish().await;
    assert_eq!(
        after_default.as_deref(),
        Some(grant.id.as_str()),
        "default model write"
    );
    assert_eq!(
        after_removal.as_deref(),
        Some(grant.id.as_str()),
        "unrelated rule removal"
    );
}

/// PREDICT: a report naming another session neither marks the receipt nor blocks Vibe's own later report; a
/// report older than Vibe's tool-call limit no longer lets the receipt run.
#[tokio::test]
async fn only_a_fresh_report_of_the_receipts_own_session_counts() {
    let f = crate::feature_test_core::Fixture::new().await;
    f.load("s", &f.root.join("project"), &[], false);
    let shared = &f.core.shared;
    shared
        .agent_tools
        .as_ref()
        .unwrap()
        .table
        .for_session("s")
        .unwrap();
    shared
        .access
        .observe_runtime("s", &json!({"activeAgent":{"name":"auto-approve"}}));
    let payload = |call: &str| {
        json!({"session_id":"s", "tool_call_id":call,
        "tool_name":"mcp_vw.search", "tool_input":{"query":"needle"}})
    };
    let calls = super::super::calls(shared).unwrap();
    let mut args = issue(shared, &payload("call-1")).await.unwrap();
    let key = args[names::RECEIPT_FIELD].as_str().unwrap().to_owned();
    assert!(!mark(
        calls,
        &key,
        "search",
        Announcement::without_effect("other", Origin::Fixture)
    ));
    assert!(mark(
        calls,
        &key,
        "search",
        Announcement::without_effect("s", Origin::Fixture)
    ));
    assert!(take(shared, "s", "search", &mut args).is_ok());

    let mut stale = issue(shared, &payload("call-2")).await.unwrap();
    let key = stale[names::RECEIPT_FIELD].as_str().unwrap().to_owned();
    for receipt in calls.transports.lock().unwrap().iter_mut() {
        if receipt.key == key {
            let long_ago = std::time::Instant::now()
                .checked_sub(REPORTED_LIFETIME + Duration::from_secs(1))
                .unwrap();
            receipt.announced =
                Some((Announcement::without_effect("s", Origin::Fixture), long_ago));
        }
    }
    assert_eq!(
        take(shared, "s", "search", &mut stale).err().as_deref(),
        Some(NOT_STARTED_BY_VIBE)
    );
    f.finish().await;
}

#[tokio::test]
async fn rule_revision_unexecuted_nonbrowser_receipt_rechecks_the_approved_rule() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let project = f.root.join("project");
    f.load("chat", &project, &[], true);
    let tools = shared.agent_tools.as_ref().unwrap();
    tools.table.for_session("chat").unwrap();
    let config = project.join(".vibe/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(project.join("notes.txt"), "a locally searchable marker\n").unwrap();
    let ask = "[tools.vw_search]\npermission = 'ask'\nallowlist = ['first']\n";
    let mut results = Vec::new();
    for (call, next) in [
        ("same", ask.to_owned()),
        ("changed", ask.replace("first", "second")),
        ("never", ask.replace("ask", "never")),
    ] {
        std::fs::write(&config, ask).unwrap();
        let owner = shared.clone();
        let task = tokio::spawn(async move {
            issue(
                &owner,
                &json!({"session_id":"chat", "tool_call_id":call,
                "tool_name":"mcp_vw.search", "tool_input":{"query":"marker"}}),
            )
            .await
        });
        let open = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(open) = f.core.asks().into_iter().next() {
                    break open;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        super::super::answer_by(
            shared,
            crate::Origin::Ui,
            "chat",
            open.id.strip_prefix("callback:").unwrap(),
            &json!({"decision":{"type":"approve"}}),
            vw_ask::AnsweredBy::Person,
        )
        .unwrap();
        let mut args = task.await.unwrap().unwrap();
        let key = args[names::RECEIPT_FIELD].as_str().unwrap();
        let calls = super::super::calls(shared).unwrap();
        assert!(
            calls
                .transports
                .lock()
                .unwrap()
                .iter()
                .any(|receipt| receipt.key == key && receipt.execution.is_none())
        );
        assert!(announce_for_fixture(shared, key));
        if call != "same" {
            std::fs::write(&config, next).unwrap();
        }
        let prepared = take(shared, "chat", "search", &mut args).unwrap();
        let answer = match prepared.execution {
            Some(execution) => execution.await,
            None => crate::agent_tools::call_prepared(shared, tools, "chat", "search", args).await,
        };
        results.push((call, answer));
    }
    f.finish().await;
    for (call, answer) in results {
        match call {
            "same" => assert!(answer.is_ok(), "unchanged rule: {answer:?}"),
            "changed" => assert!(
                answer.as_ref().is_err_and(
                    |reason| reason.contains("tool rule changed while approval was pending")
                ),
                "changed rule: {answer:?}"
            ),
            _ => assert!(
                answer
                    .as_ref()
                    .is_err_and(|reason| reason.contains("says Never")),
                "Never rule: {answer:?}"
            ),
        }
    }
}

#[tokio::test]
async fn rule_revision_unset_unexecuted_receipt_fails_closed_when_rule_becomes_never_or_ask() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    let project = f.root.join("project");
    f.load("chat", &project, &[], true);
    let tools = shared.agent_tools.as_ref().unwrap();
    let _ = tools.table.for_session("chat").unwrap();
    let config = project.join(".vibe/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(project.join("notes.txt"), "a locally searchable marker\n").unwrap();
    shared.access.observe_request(
        "session/approvalPolicy/update",
        "chat",
        &json!({"approvalPolicy":"auto-approve"}),
    );
    let mut results = Vec::new();
    for (call, next, expected) in [
        (
            "unset-to-never",
            "[tools.vw_search]\npermission = 'never'\n",
            "says Never",
        ),
        (
            "unset-to-ask",
            "[tools.vw_search]\npermission = 'ask'\n",
            "tool rule changed while approval was pending",
        ),
    ] {
        std::fs::write(&config, "# unset\n").unwrap();
        let mut args = issue(
            shared,
            &json!({
                "session_id":"chat",
                "tool_call_id":call,
                "tool_name":"mcp_vw.search",
                "tool_input":{"query":"marker"}
            }),
        )
        .await
        .unwrap();
        let key = args[names::RECEIPT_FIELD].as_str().unwrap();
        assert!(announce_for_fixture(shared, key));
        std::fs::write(&config, next).unwrap();
        let prepared = take(shared, "chat", "search", &mut args).unwrap();
        let answer = match prepared.execution {
            Some(execution) => execution.await,
            None => crate::agent_tools::call_prepared(shared, tools, "chat", "search", args).await,
        };
        results.push((call, expected, answer));
    }
    f.finish().await;
    for (call, expected, answer) in results {
        assert!(
            answer
                .as_ref()
                .is_err_and(|reason| reason.contains(expected)),
            "{call}: expected {expected}, got {answer:?}"
        );
    }
}
