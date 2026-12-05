//! Browser package matching under person-set rules.
use super::*;
use crate::feature_test_core::Fixture;

fn card(tool: &str, input: &Value) -> Value {
    json!({"vwToolAsk":true,"detail":{"kind":"approval", "vwBrowserTier":1,
        "effect":{"kind":"tool", "toolName":tool, "input":input}, "requiredPermissions":[]}})
}

async fn keep_package(f: &Fixture, entry: &Value) {
    let scope = super::super::grants::scope_of(entry);
    assert!(scope.keeps());
    f.core
        .shared
        .ask_grants
        .note_callback("browser", "chat", "chat", scope);
    let mut pending = f.core.shared.ask_grants.claim("browser").unwrap();
    capture_claimed_rule(&f.core.shared, &mut pending).await;
    f.core
        .shared
        .ask_grants
        .keep(pending, AnsweredBy::Person, 1)
        .unwrap();
}

#[tokio::test]
async fn restrictive_browser_rule_ends_package_before_rule_is_unset() {
    let f = Fixture::new().await;
    f.load("chat", &f.root.join("project"), &[], true);
    let config = f.core.shared.instructions.own_home.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let input = json!({"action":"type", "text":"first"});
    let entry = card("mcp_vw.browser_act", &input);
    keep_package(&f, &entry).await;
    assert!(f.core.shared.ask_grants.matching("chat", &entry).is_some());
    std::fs::write(&config, "[tools.vw_browser_act]\npermission='never'\n").unwrap();
    assert_eq!(
        person_policy::permission(
            &f.core.shared,
            "chat",
            "chat",
            "call",
            "browser_act",
            &input
        )
        .await,
        Err(format!(
            "Not run: your rule for \"{}\" says Never.",
            vw_vocabulary::own_tools::BROWSER_ACT
        ))
    );
    std::fs::write(&config, "").unwrap();
    assert!(
        f.core.shared.ask_grants.matching("chat", &entry).is_none(),
        "unset must not restore an old package"
    );
    f.finish().await;
}

#[tokio::test]
async fn package_chosen_after_ask_covers_same_tool() {
    let f = Fixture::new().await;
    f.load("chat", &f.root.join("project"), &[], true);
    let config = f.core.shared.instructions.own_home.join("config.toml");
    std::fs::write(&config, "[tools.vw_browser_act]\npermission='ask'\n").unwrap();
    let input = json!({"action":"type", "text":"first"});
    let entry = card("mcp_vw.browser_act", &input);
    keep_package(&f, &entry).await;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        person_policy::permission(
            &f.core.shared,
            "chat",
            "chat",
            "call",
            "browser_act",
            &input,
        ),
    )
    .await;
    assert_eq!(result.unwrap(), Ok(true));
    f.finish().await;
}

#[tokio::test]
async fn mixed_batch_must_not_waive_person_ask() {
    let f = Fixture::new().await;
    f.load("chat", &f.root.join("project"), &[], true);
    let config = f.core.shared.instructions.own_home.join("config.toml");
    std::fs::write(config, "[tools.vw_chrome_execute]\npermission='ask'\n").unwrap();
    let source = card(
        "mcp_vw.chrome_execute",
        &json!({"sessionId":"browser-a", "action":"page.type", "args":{"text":"first"}}),
    );
    keep_package(&f, &source).await;
    let covered = json!({"sessionId":"browser-a", "steps":[{"action":"page.type", "args":{"text":"one"}}, {"action":"page.type", "args":{"text":"two"}}]});
    assert_eq!(
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            person_policy::permission(
                &f.core.shared,
                "chat",
                "chat",
                "covered",
                "chrome_execute",
                &covered
            )
        )
        .await
        .unwrap(),
        Ok(true)
    );
    let mixed = json!({"sessionId":"browser-a", "steps":[{"action":"page.type", "args":{"text":"one"}}, {"action":"page.read", "args":{}}]});
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move {
        person_policy::permission(&shared, "chat", "chat", "mixed", "chrome_execute", &mixed).await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while f.core.asks().is_empty() && !task.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !f.core.asks().is_empty(),
        "an uncovered read must require the person card"
    );
    task.abort();
    let _ = task.await;
    f.finish().await;
}

#[tokio::test]
async fn package_for_another_tool_does_not_waive_person_ask() {
    let f = Fixture::new().await;
    f.load("chat", &f.root.join("project"), &[], true);
    let config = f.core.shared.instructions.own_home.join("config.toml");
    std::fs::write(
        &config,
        "[tools.vw_chrome_execute]\npermission='ask'\n[tools.vw_browser_act]\npermission='ask'\n",
    )
    .unwrap();
    let source = card(
        "mcp_vw.chrome_execute",
        &json!({"sessionId":"browser-a", "action":"page.type", "args":{"text":"first"}}),
    );
    keep_package(&f, &source).await;
    let input = json!({"action":"type", "text":"first"});
    let wanted = card("mcp_vw.browser_act", &input);
    assert!(f.core.shared.ask_grants.matching("chat", &wanted).is_some());
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move {
        person_policy::permission(&shared, "chat", "chat", "call", "browser_act", &input).await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while f.core.asks().is_empty() && !task.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        !f.core.asks().is_empty(),
        "the other tool's Session choice cannot waive this rule"
    );
    task.abort();
    let _ = task.await;
    f.finish().await;
}
