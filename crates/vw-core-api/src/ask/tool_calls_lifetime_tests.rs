//! Claimed grant candidates cannot outlive their session or owner.
use super::*;
use crate::feature_test_core::Fixture;

pub(super) static READY: tokio::sync::Notify = tokio::sync::Notify::const_new();
pub(super) static CONTINUE: tokio::sync::Notify = tokio::sync::Notify::const_new();

fn no_permission_warning(events: &mut tokio::sync::broadcast::Receiver<CoreEvent>) {
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(event,
        CoreEvent::Change { change: crate::event::SessionChange::Notice { params, .. }, .. }
        if params["warning"]["code"] == "session_permission_not_kept"))
    );
}

#[tokio::test]
async fn ended_session_during_app_answer_cannot_resurrect_grant() {
    let f = Fixture::new().await;
    f.load("lifetime-app", &f.root.join("project"), &[], true);
    let mut events = f.core.shared.events.subscribe();
    std::fs::write(f.core.shared.instructions.own_home.join("config.toml"), "").unwrap();
    let detail = json!({"kind":"approval", "requiredPermissions":[], "effect":{
        "kind":"tool", "toolName":"mcp_vw.process_start", "input":{"command":"echo hi", "cwd":"/work"}}});
    let shared = f.core.shared.clone();
    let task = tokio::spawn(async move {
        approve(&shared, "lifetime-app", "lifetime-app", "call", detail).await
    });
    let id = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Some(card) = open(&f.core.shared).first() {
                break card.callback_id.clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let shared = f.core.shared.clone();
    let answer_id = id.clone();
    let answer = tokio::spawn(async move {
        super::super::cards::answer_by(
            &shared,
            Origin::Ui,
            "lifetime-app".into(),
            answer_id,
            json!({"type":"approval", "decision":{"type":"approve_for_session"}}),
            AnsweredBy::Person,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), READY.notified())
        .await
        .unwrap();
    f.core.shared.ask_grants.end_session("lifetime-app");
    CONTINUE.notify_one();
    answer.await.unwrap().unwrap();
    task.await.unwrap().unwrap();
    no_permission_warning(&mut events);
    assert_eq!(f.core.shared.ask_grants.list(), []);
    assert_eq!(
        f.core
            .shared
            .asks
            .outcome(&format!("callback:{id}"))
            .unwrap()
            .outcome,
        super::super::allowed(AnsweredBy::Person, Scope::Once)
    );
    f.finish().await;
}

#[tokio::test]
async fn ended_owner_during_native_ack_cannot_resurrect_grant() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let f = Fixture::new().await;
    f.load("native-child", &f.root.join("project"), &[], true);
    f.load("native-owner", &f.root.join("project"), &[], true);
    let mut events = f.core.shared.events.subscribe();
    std::fs::write(f.core.shared.instructions.own_home.join("config.toml"), "").unwrap();
    let (client, server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    f.core
        .shared
        .channels
        .bind_test_peer("native-child", connection, (0, 1));
    let id = "native-lifetime-card";
    let entry = json!({"id":id, "callbackId":id, "sessionId":"native-child", "type":"callback",
        "detail":{"kind":"approval", "requiredPermissions":[], "choices":["approve","approve_for_session","deny"],
        "effect":{"kind":"tool", "toolName":"mcp_vw.process_start", "input":{"command":"echo hi", "cwd":"/work"}}}, "state":{"status":"open"}});
    f.core
        .shared
        .gate
        .register_callback(&json!({"callback":entry}))
        .unwrap();
    super::super::callback_opened(&f.core.shared, &entry, "approval", "native-owner");
    let shared = f.core.shared.clone();
    let answer = tokio::spawn(async move {
        super::super::cards::answer_by(
            &shared,
            Origin::Ui,
            "native-child".into(),
            id.into(),
            json!({"type":"approval", "decision":{"type":"approve_for_session"}}),
            AnsweredBy::Person,
        )
        .await
    });
    let (read, mut write) = tokio::io::split(server);
    let mut lines = BufReader::new(read).lines();
    let line = tokio::time::timeout(std::time::Duration::from_secs(3), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["method"], "callback/result");
    assert_eq!(
        request["params"]["result"]["output"]["decision"]["type"],
        "approve"
    );
    f.core.shared.ask_grants.end_session("native-owner");
    let reply = json!({"jsonrpc":"2.0", "id":request["id"], "result":{}});
    write
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    answer.await.unwrap().unwrap();
    no_permission_warning(&mut events);
    assert_eq!(f.core.shared.ask_grants.list(), []);
    assert_eq!(
        f.core
            .shared
            .asks
            .outcome(&format!("callback:{id}"))
            .unwrap()
            .outcome,
        super::super::allowed(AnsweredBy::Person, Scope::Once)
    );
    f.finish().await;
}

#[tokio::test]
async fn ended_session_or_owner_cannot_publish_claimed_native_or_app_grants() {
    let f = Fixture::new().await;
    f.load("child", &f.root.join("project"), &[], true);
    f.load("owner", &f.root.join("project"), &[], true);
    std::fs::write(f.core.shared.instructions.own_home.join("config.toml"), "").unwrap();
    for app in [false, true] {
        for ended in ["child", "owner"] {
            let entry = json!({"vwToolAsk":app, "detail":{"kind":"approval", "requiredPermissions":[],
                "effect":{"kind":"tool", "toolName":"mcp_vw.process_start", "input":{"command":"echo hi", "cwd":"/work"}}}});
            f.core.shared.ask_grants.note_callback(
                "claimed-end",
                "child",
                "owner",
                super::super::grants::scope_of(&entry),
            );
            let mut pending = f.core.shared.ask_grants.claim("claimed-end").unwrap();
            capture_claimed_rule(&f.core.shared, &mut pending).await;
            f.core.shared.ask_grants.end_session(ended);
            let outcome = super::super::grant_answer::finish(
                &f.core.shared,
                "child",
                Some(pending),
                AnsweredBy::Person,
            );
            assert_eq!(
                outcome,
                super::super::allowed(AnsweredBy::Person, Scope::Once),
                "app={app} ended={ended}"
            );
            assert_eq!(f.core.shared.ask_grants.list(), []);
        }
    }
    f.finish().await;
}
