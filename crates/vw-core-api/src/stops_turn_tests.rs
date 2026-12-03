//! A person's Stop belongs to the turn it stopped: a late card of that turn still closes, and a card of any later
//! turn (a scheduled loop's run, a queued message, a turn Vibe starts on its own) is shown once that Stop has ended.
use serde_json::json;

use crate::Command;

fn load(shared: &crate::core::Shared, id: &str, turns: &[(&str, &str)], children: &[&str]) {
    let active = turns
        .iter()
        .rev()
        .find(|(_, s)| *s == "in_progress")
        .map(|(t, _)| *t);
    let state = json!({"session": {"id": id, "harness": "unified", "cwd": "/w",
            "status": match active { Some(t) => json!({"type": "running", "activeTurnId": t}),
                                     None => json!({"type": "idle"}) }},
        "turns": turns.iter().map(|(t, s)| json!({"id": t, "status": s})).collect::<Vec<_>>(),
        "childSessions": children.iter().map(|c| json!({"id": c})).collect::<Vec<_>>(),
        "history": []});
    let _ = shared.store.load(state, vw_session::LoadKind::New);
}

fn upsert(shared: &crate::core::Shared, turn: &str, status: &str) {
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id": turn, "status": status}),
        },
    );
}

#[tokio::test]
async fn accepted_retry_records_its_new_turn_for_a_following_stop() {
    let core = crate::offline_core::start("stops-retry-started").await;
    let shared = &core.shared;
    load(shared, "s", &[("failed", "failed")], &[]);
    let generation = super::generation(shared, "s");
    super::sent(
        shared,
        Some(generation),
        generation,
        "turn/retry",
        &json!({"sessionId":"s", "expectedTurnId":"failed", "idempotencyKey":"click"}),
        &json!({"turn":{"id":"retry-turn", "status":"in_progress"}}),
    );
    let chats = shared.stops.chats();
    let chat = chats.get("s").expect("retry chat must be tracked");
    assert_eq!(
        chat.turn.as_ref().map(|entry| entry.0.as_str()),
        Some("retry-turn")
    );
    assert_eq!(
        chat.started.as_ref().map(|entry| entry.0.as_str()),
        Some("retry-turn")
    );
}

#[tokio::test]
async fn cached_retry_receipt_does_not_reopen_a_completed_turn_or_misname_the_next_stop() {
    let core = crate::offline_core::start("stops-cached-retry").await;
    let shared = &core.shared;
    load(shared, "s", &[("failed", "failed")], &[]);
    let generation = super::generation(shared, "s");
    let params = json!({"sessionId":"s", "expectedTurnId":"failed", "idempotencyKey":"click"});
    let receipt = json!({"turn":{"id":"retry-turn", "status":"in_progress"}});
    super::sent(
        shared,
        Some(generation),
        generation,
        "turn/retry",
        &params,
        &receipt,
    );
    upsert(shared, "retry-turn", "in_progress");
    upsert(shared, "retry-turn", "completed");
    {
        let chats = shared.stops.chats();
        let chat = chats.get("s").expect("retry chat must be tracked");
        assert!(
            chat.turn
                .as_ref()
                .is_some_and(|(id, _, done)| id == "retry-turn" && *done)
        );
        assert!(chat.started.is_none());
    }

    // Vibe returns the original response for a repeated idempotency key without starting a turn.
    super::sent(
        shared,
        Some(generation),
        generation,
        "turn/retry",
        &params,
        &receipt,
    );
    {
        let chats = shared.stops.chats();
        let chat = chats.get("s").expect("retry chat must be tracked");
        assert!(
            chat.turn
                .as_ref()
                .is_some_and(|(id, _, done)| id == "retry-turn" && *done),
            "a cached receipt cannot make a completed turn running again"
        );
        assert!(
            chat.started.is_none(),
            "a cached receipt did not start a turn"
        );
    }

    // A later Vibe-initiated turn must become the turn named by the person's Stop.
    upsert(shared, "next-turn", "in_progress");
    let stopping = interrupt(shared, "s", "next-turn");
    let chats = shared.stops.chats();
    let chat = chats.get("s").expect("next turn must be tracked");
    assert_eq!(
        chat.turn.as_ref().map(|(id, _, _)| id.as_str()),
        Some("next-turn")
    );
    assert!(chat.stopped_turns.iter().any(|id| id == "next-turn"));
    drop(chats);
    super::finished(shared, &stopping, true);
}

/// The window's Stop of `turn` in chat `session`, counted as `Core::execute` counts it.
fn interrupt(shared: &crate::core::Shared, session: &str, turn: &str) -> Vec<String> {
    super::requested(
        shared,
        &Command::InterruptTurn {
            session_id: session.into(),
            expected_turn_id: turn.into(),
        },
    )
}

/// A stale turn id is a conflict, not a Stop of the running turn or its open approval.
#[tokio::test]
async fn a_stale_interrupt_keeps_the_running_turn_and_approval_open() {
    for (name, command) in [
        (
            "stale-raw-interrupt",
            Command::Call {
                method: "turn/interrupt".into(),
                params: json!({"sessionId":"s","expectedTurnId":"older-turn"}),
                confirmation_token: None,
            },
        ),
        (
            "stale-typed-interrupt",
            Command::InterruptTurn {
                session_id: "s".into(),
                expected_turn_id: "older-turn".into(),
            },
        ),
    ] {
        let core = crate::offline_core::start(name).await;
        let shared = &core.shared;
        load(
            shared,
            "s",
            &[("older-turn", "completed"), ("current-turn", "in_progress")],
            &[],
        );
        let ask = shared.asks.open_own(
            "approval",
            Some("s".into()),
            vw_ask::Requester::Agent,
            vec![vw_ask::Choice::Once, vw_ask::Choice::No],
            None,
        );
        let stopping = super::requested(shared, &command);
        assert!(stopping.is_empty(), "a stale interrupt stopped {name}");
        assert_eq!(super::generation(shared, "s"), 0);
        assert!(shared.asks.get(&ask.ask.id).is_some());
        assert!(!super::personally_stopped(shared, "s"));
    }

    // Vibe runs an owned child on the parent's channel. Its live native card can precede
    // any stored child view, but still carries the child's current turn id.
    let core = crate::offline_core::start("stale-child-interrupt").await;
    let shared = &core.shared;
    let ask = shared.asks.open_own(
        "approval",
        Some("child".into()),
        vw_ask::Requester::Agent,
        vec![vw_ask::Choice::Once, vw_ask::Choice::No],
        None,
    );
    super::card(shared, "child", Some("current-turn"));
    let stopping = interrupt(shared, "child", "older-turn");
    assert_eq!(stopping, Vec::<String>::new());
    assert_eq!(super::generation(shared, "child"), 0);
    assert!(shared.asks.get(&ask.ask.id).is_some());

    let app = crate::offline_core::start("stale-child-app-card").await;
    let shared = &app.shared;
    let ask = shared.asks.open_own(
        "approval",
        Some("child".into()),
        vw_ask::Requester::Agent,
        vec![vw_ask::Choice::Once, vw_ask::Choice::No],
        None,
    );
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "child".into(),
            turn: json!({"id":"current-turn","status":"in_progress"}),
        },
    );
    let stopping = interrupt(shared, "child", "older-turn");
    assert_eq!(stopping, Vec::<String>::new());
    assert_eq!(super::generation(shared, "child"), 0);
    assert!(shared.asks.get(&ask.ask.id).is_some());
}

/// A replacement can be admitted before its boundary reaches the Pump. Neither preflight nor
/// counting the Stop may use the superseded record as its first read after admission.
async fn replacement_interrupt_first_reader(first_preflight: bool) {
    {
        let core = crate::offline_core::start(if first_preflight {
            "replacement-preflight"
        } else {
            "replacement-requested"
        })
        .await;
        let shared = &core.shared;
        load(shared, "s", &[], &[]);
        let _ = shared.store.note_accepted_turn_from(
            1,
            "s",
            &json!({"id":"t1", "status":"in_progress"}),
        );
        super::observe_from(
            shared,
            &vw_session::Change::TurnUpserted {
                session_id: "s".into(),
                turn: json!({"id":"t1", "status":"in_progress"}),
            },
            Some(1),
            None,
        );
        let ask = shared.asks.open_own(
            "approval",
            Some("s".into()),
            vw_ask::Requester::Agent,
            vec![vw_ask::Choice::Once, vw_ask::Choice::No],
            None,
        );
        let boundary = shared.store.advance_generation(2).unwrap();
        assert_ne!(boundary.changes.len(), 0); // intentionally not delivered
        let command = Command::InterruptTurn {
            session_id: "s".into(),
            expected_turn_id: "t1".into(),
        };
        if first_preflight {
            let error =
                super::stale_interrupt_error(shared, &command).expect("old turn must conflict");
            assert_eq!(error.server_code.as_deref(), Some("conflict"));
        } else {
            assert!(
                super::requested(shared, &command).is_empty(),
                "old turn must not count a Stop"
            );
        }
        assert!(shared.asks.get(&ask.ask.id).is_some());
        assert!(!super::personally_stopped(shared, "s"));
        core.shutdown().await;
    }
}

#[tokio::test]
async fn replacement_preflight_first_rejects_the_old_turn() {
    replacement_interrupt_first_reader(true).await;
}

#[tokio::test]
async fn replacement_requested_first_does_not_stop_the_old_turn() {
    replacement_interrupt_first_reader(false).await;
}

#[tokio::test]
async fn replacement_preflight_rejects_old_receipt_even_when_snapshot_is_unproven() {
    let core = crate::offline_core::start("replacement-unproven-snapshot").await;
    let shared = &core.shared;
    load(shared, "s", &[("t1", "in_progress")], &[]);
    let _ = shared.store.advance_generation(1).unwrap();
    let ticket = super::generation(shared, "s");
    super::epoch::sent_from(
        shared,
        Some(ticket),
        ticket,
        "turn/start",
        &json!({"sessionId":"s"}),
        &json!({"turn":{"id":"t1", "status":"in_progress"}}),
        Some(1),
    );
    let _boundary = shared.store.advance_generation(2).unwrap();
    assert_eq!(
        shared.store.view("s").unwrap().state["session"]["status"]["activeTurnId"],
        "t1"
    ); // snapshot has no proven origin
    let command = Command::InterruptTurn {
        session_id: "s".into(),
        expected_turn_id: "t1".into(),
    };
    assert!(
        super::stale_interrupt_error(shared, &command).is_some(),
        "superseded receipt must not authorize the old turn"
    );
    assert_eq!(super::requested(shared, &command).len(), 0);
    core.shutdown().await;
}

#[tokio::test]
async fn replacement_cannot_retarget_to_an_unobserved_old_receipt() {
    let core = crate::offline_core::start("replacement-retarget").await;
    let shared = &core.shared;
    load(shared, "s", &[], &[]);
    let _ = shared.store.advance_generation(1).unwrap();
    let ticket = super::generation(shared, "s");
    super::epoch::sent_from(
        shared,
        Some(ticket),
        ticket,
        "turn/start",
        &json!({"sessionId":"s"}),
        &json!({"turn":{"id":"t1", "status":"in_progress"}}),
        Some(1),
    );
    super::stopped(shared, "s");
    let _boundary = shared.store.advance_generation(2).unwrap(); // intentionally undelivered
    let params = json!({"sessionId":"s", "expectedTurnId":"old"});
    assert_eq!(
        super::retarget(shared, "turn/interrupt", params.clone()),
        params
    );
    core.shutdown().await;
}

#[tokio::test]
async fn replacement_current_turn_can_still_be_stopped() {
    let core = crate::offline_core::start("replacement-current-stop").await;
    let shared = &core.shared;
    load(shared, "s", &[], &[]);
    let _ = shared.store.advance_generation(1).unwrap();
    let _ = shared.store.advance_generation(2).unwrap();
    let _ =
        shared
            .store
            .note_accepted_turn_from(2, "s", &json!({"id":"t2", "status":"in_progress"}));
    super::observe_from(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t2", "status":"in_progress"}),
        },
        Some(2),
        None,
    );
    let ask = shared.asks.open_own(
        "approval",
        Some("s".into()),
        vw_ask::Requester::Agent,
        vec![vw_ask::Choice::Once, vw_ask::Choice::No],
        None,
    );
    let command = Command::InterruptTurn {
        session_id: "s".into(),
        expected_turn_id: "t2".into(),
    };
    assert!(super::stale_interrupt_error(shared, &command).is_none());
    let stopping = super::requested(shared, &command);
    assert_eq!(stopping, vec!["s"]);
    assert!(shared.asks.get(&ask.ask.id).is_none());
    assert!(super::personally_stopped(shared, "s"));
    super::finished(shared, &stopping, true);
    core.shutdown().await;
}

/// A checked app send that started the newer turn still needs the person's Stop fence.
#[tokio::test]
async fn a_stop_retargeted_to_a_checked_start_still_closes_its_approval() {
    let core = crate::offline_core::start("stops-retarget-check").await;
    let shared = &core.shared;
    load(
        shared,
        "s",
        &[("old-turn", "completed"), ("new-turn", "in_progress")],
        &[],
    );
    super::sent(
        shared,
        Some(super::generation(shared, "s")),
        0,
        "turn/start",
        &json!({"sessionId":"s"}),
        &json!({"turn":{"id":"new-turn"}}),
    );
    let ask = shared.asks.open_own(
        "approval",
        Some("s".into()),
        vw_ask::Requester::Agent,
        vec![vw_ask::Choice::Once, vw_ask::Choice::No],
        None,
    );
    let stopping = interrupt(shared, "s", "old-turn");
    assert_eq!(stopping, vec!["s"]);
    assert_eq!(super::generation(shared, "s"), 1);
    assert!(shared.asks.get(&ask.ask.id).is_none());
    assert_eq!(
        super::retarget(
            shared,
            "turn/interrupt",
            json!({"sessionId":"s","expectedTurnId":"old-turn"}),
        )["expectedTurnId"],
        "new-turn"
    );
}

/// True when the card closes as a late card.
fn closes(shared: &std::sync::Arc<crate::core::Shared>, turn: Option<&str>) -> bool {
    crate::stop_tree::cancel_late(shared, "s", "s", turn)
}

/// A chat running `t1`, stopped by the person; the Stop has finished (`took`: Vibe took it).
async fn stopped_chat(tag: &str, took: bool) -> crate::Core {
    let core = crate::offline_core::start(tag).await;
    let shared = &core.shared;
    load(shared, "s", &[("t1", "in_progress")], &[]);
    upsert(shared, "t1", "in_progress");
    let stopping = interrupt(shared, "s", "t1");
    super::finished(shared, &stopping, took);
    core
}

/// PREDICT (red before the fix): the person's Stop marked the whole chat, and only the person's own next message
/// lifted the mark, so a scheduled loop's run that came due later had its question cancelled the moment it arrived
/// (`stop_tree::cancel_late`). A Stop now ends only the turn it stopped.
#[tokio::test]
async fn a_loop_run_after_a_finished_stop_shows_its_card() {
    let core = stopped_chat("stops-turn-loop", true).await;
    let shared = &core.shared;
    upsert(shared, "t1", "interrupted");
    // The loop's run: Vibe starts it on its own, no message of the person's.
    upsert(shared, "t2", "in_progress");
    assert!(
        !closes(shared, Some("t2")),
        "the loop run's question stays open"
    );
    assert!(!super::personally_stopped(shared, "s"));
}

/// A card's `callback/call` can reach the core before the pump applies any turn event: the new turn's card itself
/// (its `turnId`) shows that it is not the stopped turn.
#[tokio::test]
async fn a_new_turns_card_before_its_turn_events_is_shown() {
    let core = stopped_chat("stops-turn-card-first", true).await;
    let shared = &core.shared;
    assert!(
        closes(shared, Some("t1")),
        "a late card of the stopped turn"
    );
    assert!(
        closes(shared, None),
        "a card without a turn is not a new turn"
    );
    assert!(
        !closes(shared, Some("t2")),
        "the next turn's card stays open"
    );
    assert!(
        !closes(shared, Some("t1")),
        "the Stop has ended; the chat runs a new turn"
    );
}

/// The safety the Stop keeps: every card of the stopped turn closes, however late, and an event of the stopped turn
/// itself lifts nothing.
#[tokio::test]
async fn late_cards_of_the_stopped_turn_still_close() {
    let core = stopped_chat("stops-turn-late", true).await;
    let shared = &core.shared;
    upsert(shared, "t1", "in_progress");
    for _ in 0..3 {
        assert!(closes(shared, Some("t1")));
    }
    assert!(super::personally_stopped(shared, "s"));
}

/// A restarted runtime may report a different turn id before the person's next message. That
/// event can open the new turn's cards, but it must not admit a pre-tool hook from the stopped work.
#[tokio::test]
async fn a_runtime_turn_event_does_not_reopen_stopped_hooks() {
    let core = stopped_chat("stops-hook-restart", true).await;
    let shared = &core.shared;
    upsert(shared, "t1", "interrupted");
    upsert(shared, "replayed-after-restart", "in_progress");
    assert!(
        super::hook_fenced(shared, "s"),
        "a runtime event alone cannot admit a stopped turn's tool hook"
    );
    let at_send = super::generation(shared, "s");
    super::sent(
        shared,
        None,
        at_send,
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"person-next"}}),
    );
    assert!(!super::hook_fenced(shared, "s"));
}

#[tokio::test]
async fn a_hook_waiting_before_stop_cannot_be_revived_by_the_next_message() {
    let core = crate::offline_core::start("stops-hook-ticket").await;
    let shared = &core.shared;
    load(shared, "s", &[("old", "in_progress")], &[]);
    let ticket = super::hook_ticket(shared, "s", "s").unwrap();
    let stopping = interrupt(shared, "s", "old");
    super::finished(shared, &stopping, true);
    upsert(shared, "old", "interrupted");
    let at_send = super::generation(shared, "s");
    super::sent(
        shared,
        None,
        at_send,
        "turn/start",
        &json!({"sessionId":"s","message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":"next"}}),
    );
    assert!(super::hook_ticket(shared, "s", "s").is_ok());
    assert!(super::hook_ticket_still(shared, "s", "s", ticket).is_err());
}

/// While the Stop still runs (Vibe has not taken it), no card shows, whatever turn it names. Once Vibe took the
/// interrupt (and its subagents were stopped), a turn other than the stopped one is new: a loop that was due during
/// the stopped turn starts as soon as the chat is idle, and its card shows even before the Stop command returns.
#[tokio::test]
async fn a_stop_holds_until_vibe_took_it() {
    let core = crate::offline_core::start("stops-turn-running").await;
    let shared = &core.shared;
    load(shared, "s", &[("t1", "in_progress")], &[]);
    let stopping = interrupt(shared, "s", "t1");
    upsert(shared, "t2", "in_progress");
    assert!(closes(shared, Some("t2")), "before Vibe took the Stop");
    super::taken(shared, "s");
    assert!(
        closes(shared, Some("t1")),
        "a late card of the stopped turn"
    );
    assert!(!closes(shared, Some("t2")), "the due loop's run");
    shared.asks.open_own(
        "approval",
        Some("s".into()),
        vw_ask::Requester::Agent,
        vec![vw_ask::Choice::Once, vw_ask::Choice::No],
        None,
    );
    super::finished(shared, &stopping, true);
    assert_eq!(
        shared.asks.list().len(),
        1,
        "the end of the Stop leaves the new turn's card open"
    );
}

/// A Stop Vibe refused (a stale turn, a transport failure) holds until the person's next message, as before.
#[tokio::test]
async fn a_refused_stop_holds_until_the_persons_message() {
    let core = stopped_chat("stops-turn-refused", false).await;
    let shared = &core.shared;
    upsert(shared, "t2", "in_progress");
    assert!(closes(shared, Some("t2")));
    upsert(shared, "t1", "interrupted");
    let at_send = super::generation(shared, "s");
    super::sent(
        shared,
        None,
        at_send,
        "session/turn/enqueue",
        &json!({"sessionId": "s", "idempotencyKey": "k", "entries": []}),
        &json!({"queueItemId": "q1"}),
    );
    assert!(!closes(shared, Some("t3")));
}

/// The chat's latest card names the turn a Stop without a turn id (a No, a Stop of the whole chat) ends, even when
/// the pump has not seen that turn start.
#[tokio::test]
async fn a_stop_without_a_turn_id_ends_the_turn_of_the_latest_card() {
    let core = crate::offline_core::start("stops-turn-no").await;
    let shared = &core.shared;
    load(shared, "s", &[], &[]);
    assert!(!closes(shared, Some("t1")), "before any Stop");
    let stopping = super::requested(
        shared,
        &Command::StopSession {
            session_id: "s".into(),
        },
    );
    super::finished(shared, &stopping, true);
    assert!(closes(shared, Some("t1")));
    assert!(!closes(shared, Some("t2")));
}

/// The parent's Stop reaches its subagents: a subagent's card closes until a new turn of the parent lifts the Stop
/// (a subagent card alone never does).
#[tokio::test]
async fn subagent_cards_follow_their_parents_stop() {
    let core = crate::offline_core::start("stops-turn-child").await;
    let shared = &core.shared;
    load(shared, "s", &[("t1", "in_progress")], &["c"]);
    let stopping = interrupt(shared, "s", "t1");
    super::finished(shared, &stopping, true);
    assert!(crate::stop_tree::cancel_late(shared, "c", "s", Some("c9")));
    assert!(super::personally_stopped(shared, "s"));
    upsert(shared, "t2", "in_progress");
    assert!(!crate::stop_tree::cancel_late(shared, "c", "s", Some("c9")));
}

/// A Stop of a subagent stays with it: the parent's next message does not show that subagent's late card; the
/// subagent's own next turn does.
#[tokio::test]
async fn a_subagents_stop_is_not_lifted_by_the_parents_message() {
    let core = crate::offline_core::start("stops-turn-child-own").await;
    let shared = &core.shared;
    load(shared, "s", &[("t1", "completed")], &["c"]);
    let stopping = interrupt(shared, "c", "c1");
    super::finished(shared, &stopping, true);
    let at_send = super::generation(shared, "s");
    super::sent(
        shared,
        None,
        at_send,
        "turn/start",
        &json!({"sessionId": "s", "message": []}),
        &json!({"turn": {"id": "t2"}}),
    );
    assert!(crate::stop_tree::cancel_late(shared, "c", "s", Some("c1")));
    assert!(!crate::stop_tree::cancel_late(shared, "c", "s", Some("c2")));
}

/// "No active turn" skips stopping the subagents (`dispatch_forward`): with subagents the Stop is not taken and holds
/// until the person's next message; without them nothing was running, so it is taken.
#[test]
fn no_active_turn_is_taken_only_without_subagents() {
    let rpc = vw_rpc::RpcError::Remote {
        method: "turn/interrupt".to_owned(),
        error: serde_json::from_value(json!({"code": "conflict", "message": "No active turn"}))
            .unwrap(),
    };
    let result: Result<(), _> = Err(crate::CoreError::from_rpc("turn/interrupt", &rpc));
    assert!(super::took(&result, &["s".into()]));
    assert!(!super::took(&result, &["s".into(), "c".into()]));
    let stale: Result<(), _> = Err(crate::CoreError::new(
        crate::ErrorCode::ServerError,
        "stale turn",
    ));
    assert!(!super::took(&stale, &["s".into()]));
}

/// A subagent stopped on its own keeps its Stop when a new turn of its parent lifts the parent's.
#[tokio::test]
async fn a_parents_new_turn_keeps_a_subagents_own_stop() {
    let core = crate::offline_core::start("stops-turn-child-kept").await;
    let shared = &core.shared;
    load(shared, "s", &[("t1", "in_progress")], &["c"]);
    let parent = interrupt(shared, "s", "t1");
    super::finished(shared, &parent, true);
    let child = interrupt(shared, "c", "c1");
    upsert(shared, "t2", "in_progress");
    assert!(!super::personally_stopped(shared, "s"));
    assert!(crate::stop_tree::cancel_late(shared, "c", "s", Some("c1")));
    super::finished(shared, &child, true);
    assert!(crate::stop_tree::cancel_late(shared, "c", "s", Some("c1")));
    assert!(!crate::stop_tree::cancel_late(shared, "c", "s", Some("c2")));
}
