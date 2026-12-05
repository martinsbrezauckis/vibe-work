//! A carried person-rule Yes must not approve a native callback after this chat's Stop.
use super::*;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn person_rule_carry_waiting_for_admission_ends_not_run_after_stop() {
    let fixture = crate::feature_test_core::Fixture::new().await;
    let shared = fixture.core.shared.clone();
    let (client, server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("chat", connection, (0, 1));

    let effect = json!({"toolName":"file_system.bash","input":{"command":"printf ran"}});
    let card = json!({"id":"approval-call-12345678","callbackId":"approval-call-12345678","sessionId":"chat",
        "detail":{"kind":"approval","effect":effect,"requiredPermissions":[],
            "choices":["approve","approve_for_session","deny","cancel_turn"]}});
    let ledger = crate::one_ask::of(&shared).expect("fixture has the hook ledger");
    ledger.note_person_ask_yes(&["chat"], "call", &effect);
    shared
        .gate
        .register_callback(&json!({"callback":card}))
        .unwrap();
    let carried = carried_for(&shared, "chat", &card, "approval")
        .expect("the app's exact person-rule Yes is carried");
    assert!(matches!(carried, Carried::PersonRule));
    let checked_generation = crate::stops::generation(&shared, "chat");

    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let request: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["method"], "callback/result");
        assert_eq!(
            request["params"]["result"]["callbackId"],
            "approval-call-12345678"
        );
        let decision = request["params"]["result"]["output"]["decision"]["type"]
            .as_str()
            .unwrap()
            .to_owned();
        let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{}});
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
        decision
    });
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let carry = tokio::spawn({
        let shared = shared.clone();
        async move {
            carry_answer_after_admission(
                &shared,
                "chat",
                "approval-call-12345678",
                carried,
                checked_generation,
                async move {
                    entered_tx.send(()).unwrap();
                    release_rx.await.unwrap();
                },
                std::future::ready(()),
            )
            .await;
        }
    });
    entered_rx.await.unwrap();
    crate::stops::stopped(&shared, "chat");
    assert!(crate::stops::generation(&shared, "chat") > checked_generation);
    release_tx.send(()).unwrap();
    carry.await.unwrap();
    assert!(crate::stop_tree::cancel_cards(&shared, &["chat".into()]).await);
    let decision = tokio::time::timeout(std::time::Duration::from_secs(2), peer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        decision, "cancel_turn",
        "the held bash call must end Not run"
    );
    drop(shared);
    fixture.finish().await;
}

#[tokio::test]
async fn person_rule_carry_checked_before_stop_cannot_claim_after_stop() {
    let fixture = crate::feature_test_core::Fixture::new().await;
    let shared = fixture.core.shared.clone();
    let (client, server) = tokio::io::duplex(4096);
    let (read, write) = tokio::io::split(client);
    let connection =
        vw_rpc::ConnectionBuilder::new(vw_rpc::ConnectionConfig::default()).start(read, write);
    shared.channels.bind_test_peer("chat", connection, (0, 1));

    let effect = json!({"toolName":"file_system.bash","input":{"command":"printf later"}});
    let card = json!({"id":"approval-later-12345678","callbackId":"approval-later-12345678","sessionId":"chat",
        "detail":{"kind":"approval","effect":effect,"requiredPermissions":[],
            "choices":["approve","approve_for_session","deny","cancel_turn"]}});
    let ledger = crate::one_ask::of(&shared).expect("fixture has the hook ledger");
    ledger.note_person_ask_yes(&["chat"], "later", &effect);
    shared
        .gate
        .register_callback(&json!({"callback":card}))
        .unwrap();
    let carried = carried_for(&shared, "chat", &card, "approval")
        .expect("the app's exact person-rule Yes is carried");
    assert!(matches!(carried, Carried::PersonRule));
    let checked_generation = crate::stops::generation(&shared, "chat");

    let peer = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        let request: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(request["method"], "callback/result");
        assert_eq!(
            request["params"]["result"]["callbackId"],
            "approval-later-12345678"
        );
        let decision = request["params"]["result"]["output"]["decision"]["type"]
            .as_str()
            .unwrap()
            .to_owned();
        let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{}});
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
        decision
    });
    let (checked_tx, checked_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let carry = tokio::spawn({
        let shared = shared.clone();
        async move {
            carry_answer_after_admission(
                &shared,
                "chat",
                "approval-later-12345678",
                carried,
                checked_generation,
                std::future::ready(()),
                async move {
                    checked_tx.send(()).unwrap();
                    release_rx.await.unwrap();
                },
            )
            .await;
        }
    });
    checked_rx.await.unwrap();
    crate::stops::stopped(&shared, "chat");
    assert!(crate::stops::generation(&shared, "chat") > checked_generation);
    release_tx.send(()).unwrap();
    carry.await.unwrap();
    let cancelled = crate::stop_tree::cancel_cards(&shared, &["chat".into()]).await;
    let decision = tokio::time::timeout(std::time::Duration::from_secs(2), peer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        decision, "cancel_turn",
        "Stop must win before the native claim"
    );
    assert!(cancelled, "the held bash call must end Not run");
    drop(shared);
    fixture.finish().await;
}
