//! A late pre-tool hook of a turn the person's Stop ended is refused for every tool, built-in browser included,
//! however many Stops and messages came after it. The hook fence lifts with the person's next message and
//! `stopped_turns` forgets the turns of an earlier Stop, so the refusal rests on a denied-turn history that later
//! Stops do not clear and the 16-turn cap does not evict (`Denied`), and on the hook's Vibe turn, proven by the
//! process that produced the payload (`vw_hook_turn`). A hook that cannot prove its turn is refused only while a Stop of
//! its chat is remembered. This adds protection only: nothing here lifts or restores any authority.
//!
//! The system is scripted (`script_processes`): the server is a synthetic process, and what the system says about a
//! recorded process is a function the test names.
use super::{HookAdmission, STOPPED_HOOK, script_processes};
use serde_json::{Value, json};
use vw_procmon::{ProcessRef, ProcessState, StartToken};

const TOOLS: [&str; 4] = [
    "mcp_vw.process_start",
    "file_system.bash",
    "mcp_vw.secret_run",
    "mcp_vw.browser_act",
];

/// The Vibe server of these tests.
const SERVER: ProcessRef = ProcessRef {
    pid: 4242,
    start: StartToken(777),
};
/// A producer the system confirms exited, one whose pid another process holds, one it cannot read.
const EXITED: ProcessRef = ProcessRef {
    pid: 4300,
    start: StartToken(1),
};
const REUSED: ProcessRef = ProcessRef {
    pid: 4301,
    start: StartToken(1),
};
const UNREADABLE: ProcessRef = ProcessRef {
    pid: 4302,
    start: StartToken(1),
};

fn by_pid(process: ProcessRef) -> ProcessState {
    match process.pid {
        4300 => ProcessState::Exited,
        4301 => ProcessState::Replaced,
        4302 => ProcessState::Unreadable,
        _ => ProcessState::Running,
    }
}

fn unreadable(_: ProcessRef) -> ProcessState {
    ProcessState::Unreadable
}

fn exited(_: ProcessRef) -> ProcessState {
    ProcessState::Exited
}

fn load(shared: &crate::core::Shared, id: &str, turn: &str, children: &[&str]) {
    let _ = shared.store.load(
        json!({"session":{"id":id,"harness":"unified","cwd":"/w",
                "status":{"type":"running","activeTurnId":turn}},
            "turns":[{"id":turn,"status":"in_progress"}],
            "childSessions":children.iter().map(|c| json!({"id":c})).collect::<Vec<_>>(),
            "history":[]}),
        vw_session::LoadKind::New,
    );
}

/// The person's Stop of `chats` (the first is the chat the Stop names), then Vibe accepts the person's next message,
/// which starts `next` for the chat.
fn stop_then_accept(shared: &crate::core::Shared, chats: &[&str], ended: &str, next: &str) {
    let scope: Vec<String> = chats.iter().map(|c| (*c).to_owned()).collect();
    for chat in chats {
        super::stopped(shared, chat);
    }
    super::aim(shared, chats[0], Some(ended));
    super::finished(shared, &scope, true);
    let at_send = super::generation(shared, chats[0]);
    super::sent(
        shared,
        None,
        at_send,
        "turn/start",
        &json!({"sessionId":chats[0],"message":[{"type":"text","text":"next"}]}),
        &json!({"turn":{"id":next}}),
    );
}

/// A pre-tool hook payload; `turn` adds the managed hook guard's claim (turn, and the server as its producer).
fn hook(source: &str, owner: &str, tool: &str, turn: Option<&str>) -> Value {
    let mut payload = json!({"session_id":source,"parent_session_id":owner,"tool_call_id":"call",
        "tool_name":tool,"tool_input":{"command":"echo hi"}});
    if let Some(turn) = turn {
        payload["vw_hook_turn"] =
            json!({"turnId":turn,"pid":SERVER.pid,"startToken":SERVER.start.0});
    }
    payload
}

async fn refused(
    shared: &crate::core::Shared,
    source: &str,
    owner: &str,
    tool: &str,
    turn: &str,
) -> bool {
    HookAdmission::admit(
        shared,
        source,
        owner,
        &hook(source, owner, tool, Some(turn)),
    )
    .await
    .err()
    .as_deref()
        == Some(STOPPED_HOOK)
}

async fn admitted(
    shared: &crate::core::Shared,
    source: &str,
    owner: &str,
    tool: &str,
    turn: Option<&str>,
) -> bool {
    HookAdmission::admit(shared, source, owner, &hook(source, owner, tool, turn))
        .await
        .is_ok()
}

#[tokio::test]
async fn a_late_hook_of_a_stopped_turn_is_refused_for_every_tool_after_later_stops_and_messages() {
    let core = crate::offline_core::start("stops-hook-turn-root").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), by_pid);
    // Stop T1, T2 starts, Stop T2, T3 starts: the second Stop forgets T1 in `stopped_turns`.
    load(shared, "s", "t1", &[]);
    stop_then_accept(shared, &["s"], "t1", "t2");
    load(shared, "s", "t2", &[]);
    stop_then_accept(shared, &["s"], "t2", "t3");
    for tool in TOOLS {
        assert!(
            refused(shared, "s", "s", tool, "t1").await,
            "late {tool} of T1"
        );
        assert!(
            refused(shared, "s", "s", tool, "t2").await,
            "late {tool} of T2"
        );
        assert!(
            admitted(shared, "s", "s", tool, Some("t3")).await,
            "{tool} of T3"
        );
    }
    core.shutdown().await;
}

#[tokio::test]
async fn a_late_hook_of_a_stopped_subagent_turn_is_refused_for_every_tool_after_later_stops() {
    let core = crate::offline_core::start("stops-hook-turn-child").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), by_pid);
    load(shared, "c", "c1", &[]);
    load(shared, "s", "t1", &["c"]);
    stop_then_accept(shared, &["s", "c"], "t1", "t2");
    load(shared, "c", "c2", &[]);
    load(shared, "s", "t2", &["c"]);
    stop_then_accept(shared, &["s", "c"], "t2", "t3");
    // T3 starts in the stream: its subagents are its own, judged as such when published.
    load(shared, "s", "t3", &["c"]);
    super::observe(
        shared,
        &vw_session::Change::TurnUpserted {
            session_id: "s".into(),
            turn: json!({"id":"t3","status":"in_progress"}),
        },
    );
    super::observe(
        shared,
        &vw_session::Change::ChildUpserted {
            session_id: "s".into(),
            child: json!({"id":"c","status":{"type":"running","activeTurnId":"c3"}}),
        },
    );
    for tool in TOOLS {
        assert!(
            refused(shared, "c", "s", tool, "c1").await,
            "late {tool} of c1"
        );
        assert!(
            refused(shared, "c", "s", tool, "c2").await,
            "late {tool} of c2"
        );
        assert!(
            admitted(shared, "c", "s", tool, Some("c3")).await,
            "{tool} of the subagent's next turn"
        );
    }
    core.shutdown().await;
}

/// Many Stops of one long-running chat: no turn is forgotten while its producer runs, however old.
#[tokio::test]
async fn many_stops_keep_every_stopped_turn_denied_while_the_cap_of_the_old_list_forgets_them() {
    let core = crate::offline_core::start("stops-hook-turn-many").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), by_pid);
    for i in 0..40 {
        load(shared, "s", &format!("k{i}"), &[]);
        stop_then_accept(shared, &["s"], &format!("k{i}"), &format!("k{}", i + 1));
    }
    assert_eq!(super::denied_for_test(shared, "s").len(), 40);
    for tool in TOOLS {
        assert!(
            refused(shared, "s", "s", tool, "k0").await,
            "{tool} of the oldest turn"
        );
        assert!(
            refused(shared, "s", "s", tool, "k39").await,
            "{tool} of the latest stopped turn"
        );
    }
    // Only the last 16 Stops are in the old list that cards use.
    let stopped_turns = shared.stops.chats()["s"].stopped_turns.len();
    assert!(stopped_turns <= 16, "{stopped_turns}");
    core.shutdown().await;
}

#[tokio::test]
async fn an_unproven_hook_is_refused_only_while_a_stop_is_remembered() {
    let core = crate::offline_core::start("stops-hook-turn-unproven").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), by_pid);
    load(shared, "s", "t1", &[]);
    for tool in TOOLS {
        assert!(
            admitted(shared, "s", "s", tool, None).await,
            "{tool} before any Stop"
        );
    }
    stop_then_accept(shared, &["s"], "t1", "t2");
    for tool in TOOLS {
        assert_eq!(
            HookAdmission::admit(shared, "s", "s", &hook("s", "s", tool, None))
                .await
                .err()
                .as_deref(),
            Some(STOPPED_HOOK),
            "{tool} after a Stop"
        );
    }
    core.shutdown().await;
}

/// The native tools' hook route (`person_rule_in_hook`) takes the same refusals: a late proven hook of T1, an unproven
/// hook after a Stop, and nothing changes before one.
#[tokio::test]
async fn the_native_tool_hook_route_refuses_a_late_hook_of_a_stopped_turn() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    script_processes(shared, Some(SERVER), by_pid);
    let project = f.root.join("project");
    f.load("chat", &project, &[], true);
    load(shared, "chat", "t1", &[]);
    let before = crate::ask::tool_calls::person_rule_in_hook(
        shared,
        &hook("chat", "chat", "file_system.bash", Some("t1")),
    )
    .await;
    assert_ne!(before.err().as_deref(), Some(STOPPED_HOOK));
    stop_then_accept(shared, &["chat"], "t1", "t2");
    for turn in [Some("t1"), None] {
        assert_eq!(
            crate::ask::tool_calls::person_rule_in_hook(
                shared,
                &hook("chat", "chat", "file_system.bash", turn)
            )
            .await
            .err()
            .as_deref(),
            Some(STOPPED_HOOK),
            "{turn:?}"
        );
    }
    f.finish().await;
}

/// A denied turn goes only on an affirmative sign that its producer is gone: a confirmed exit, or another process under
/// its pid. Running, and a reading that could not tell, keep it.
#[tokio::test]
async fn a_denied_turn_goes_only_when_its_producer_is_confirmed_gone() {
    let core = crate::offline_core::start("stops-hook-turn-prune").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), by_pid);
    for (turn, producer) in [
        ("exited", Some(EXITED)),
        ("reused-pid", Some(REUSED)),
        ("unreadable", Some(UNREADABLE)),
        ("running", Some(SERVER)),
        ("unknown", None),
    ] {
        super::deny_for_test(shared, "s", turn, producer);
    }
    assert!(!super::hook_turn_denied(shared, "s", "s", Some("exited")));
    assert!(!super::hook_turn_denied(
        shared,
        "s",
        "s",
        Some("reused-pid")
    ));
    for kept in ["unreadable", "running", "unknown"] {
        assert!(
            super::hook_turn_denied(shared, "s", "s", Some(kept)),
            "{kept}"
        );
    }
    assert_eq!(
        super::denied_for_test(shared, "s"),
        ["unreadable", "running", "unknown"]
    );
    // Only turns of a gone producer left: nothing is remembered, an unproven hook is as before any Stop.
    super::deny_for_test(shared, "t", "only-exited", Some(EXITED));
    assert!(admitted(shared, "t", "t", "mcp_vw.process_start", None).await);
    core.shutdown().await;
}

/// RR2-F1: an unreadable lookup of the very server that proves the claim must not erase the stopped turn.
#[tokio::test]
async fn an_unreadable_server_never_erases_a_live_stopped_turn() {
    let core = crate::offline_core::start("stops-hook-turn-unreadable").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), unreadable);
    load(shared, "s", "t1", &[]);
    stop_then_accept(shared, &["s"], "t1", "t2");
    for tool in TOOLS {
        assert!(
            refused(shared, "s", "s", tool, "t1").await,
            "late {tool} of T1"
        );
    }
    assert_eq!(super::denied_for_test(shared, "s"), ["t1"]);
    // The same stopped turn after the system confirms the server exited: forgotten, nothing can still arrive.
    script_processes(shared, Some(SERVER), exited);
    assert!(admitted(shared, "s", "s", "mcp_vw.process_start", Some("t1")).await);
    core.shutdown().await;
}

/// A new Stop prunes too, so a long-running session does not collect the turns of servers that are gone.
#[tokio::test]
async fn a_stop_prunes_the_turns_of_a_server_that_is_gone_and_keeps_the_rest() {
    let core = crate::offline_core::start("stops-hook-turn-prune-on-stop").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), by_pid);
    load(shared, "s", "t1", &[]);
    super::deny_for_test(shared, "s", "old-server-turn", Some(EXITED));
    super::deny_for_test(shared, "s", "unreadable-server-turn", Some(UNREADABLE));
    stop_then_accept(shared, &["s"], "t1", "t2");
    let kept = super::denied_for_test(shared, "s");
    assert!(!kept.contains(&"old-server-turn".to_owned()), "{kept:?}");
    assert!(
        kept.contains(&"unreadable-server-turn".to_owned()),
        "{kept:?}"
    );
    assert!(kept.contains(&"t1".to_owned()), "{kept:?}");
    core.shutdown().await;
}

#[tokio::test]
async fn a_removed_session_drops_its_denied_turns() {
    let core = crate::offline_core::start("stops-hook-turn-removed").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), by_pid);
    load(shared, "s", "t1", &[]);
    stop_then_accept(shared, &["s"], "t1", "t2");
    assert_ne!(super::denied_for_test(shared, "s"), Vec::<String>::new());
    super::observe(
        shared,
        &vw_session::Change::Removed {
            session_id: "s".into(),
        },
    );
    // A projection alone is not proof of removal while the store still has the session.
    assert_eq!(super::denied_for_test(shared, "s"), ["t1"]);
    let _ = shared.store.remove("s");
    super::observe(
        shared,
        &vw_session::Change::Removed {
            session_id: "s".into(),
        },
    );
    assert_eq!(super::denied_for_test(shared, "s"), Vec::<String>::new());
    core.shutdown().await;
}

/// The list is a memory bound only: far beyond real use it drops the oldest, never anything younger.
#[tokio::test]
async fn the_denied_list_is_bounded_in_memory_and_drops_only_the_oldest() {
    let core = crate::offline_core::start("stops-hook-turn-bound").await;
    let shared = &core.shared;
    for i in 0..super::DENIED_MAX + 100 {
        super::deny_for_test(shared, "s", &format!("n{i}"), None);
    }
    let kept = super::denied_for_test(shared, "s");
    assert_eq!(kept.len(), super::DENIED_MAX);
    assert_eq!(kept.first().map(String::as_str), Some("n100"));
    assert_eq!(
        kept.last().map(String::as_str),
        Some(&*format!("n{}", super::DENIED_MAX + 99))
    );
    core.shutdown().await;
}

/// A chat that was never stopped is held to nothing new: proven, unproven and unknown-child hooks all pass as before.
#[tokio::test]
async fn a_chat_that_was_never_stopped_admits_every_hook_as_before() {
    let core = crate::offline_core::start("stops-hook-turn-never-stopped").await;
    let shared = &core.shared;
    script_processes(shared, Some(SERVER), unreadable);
    load(shared, "s", "t1", &[]);
    for tool in TOOLS {
        assert!(
            admitted(shared, "s", "s", tool, Some("t1")).await,
            "{tool} proven"
        );
        assert!(
            admitted(shared, "s", "s", tool, None).await,
            "{tool} unproven"
        );
        assert!(
            admitted(shared, "s", "s", tool, Some("anything")).await,
            "{tool} other turn"
        );
        assert!(
            admitted(shared, "not-yet-published", "s", tool, Some("x")).await,
            "{tool} unknown child"
        );
    }
    assert_eq!(super::denied_for_test(shared, "s"), Vec::<String>::new());
    core.shutdown().await;
}

/// RR2-F1 on the native route: with the server's entry unreadable for pruning, a late proven hook of T1 stays refused.
#[tokio::test]
async fn the_native_tool_hook_route_keeps_refusing_when_the_server_cannot_be_read() {
    let f = crate::feature_test_core::Fixture::new().await;
    let shared = &f.core.shared;
    script_processes(shared, Some(SERVER), unreadable);
    let project = f.root.join("project");
    f.load("chat", &project, &[], true);
    load(shared, "chat", "t1", &[]);
    stop_then_accept(shared, &["chat"], "t1", "t2");
    for _ in 0..2 {
        assert_eq!(
            crate::ask::tool_calls::person_rule_in_hook(
                shared,
                &hook("chat", "chat", "file_system.bash", Some("t1")),
            )
            .await
            .err()
            .as_deref(),
            Some(STOPPED_HOOK)
        );
    }
    assert_eq!(super::denied_for_test(shared, "chat"), ["t1"]);
    f.finish().await;
}
