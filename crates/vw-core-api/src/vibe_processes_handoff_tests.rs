//! Vibe's processes keep their original owner across clears. A continuing chat can list them,
//! but only the person may stop them, after a second confirmation. Uses real child processes.
use super::*;
use crate::feature_test_core::Fixture;
use crate::left_running_view::{ProcessesRequest, ProcessesResult, SessionProcessView};
use serde_json::json;
use std::sync::{Arc, Mutex};

#[path = "vibe_processes_predecessor_tests.rs"]
mod predecessor_tests;
#[path = "vibe_processes_review_tests.rs"]
mod review_tests;
#[path = "vibe_processes_stop_tests.rs"]
mod stop_tests;

const VIBE_ID: &str = "background-1";

fn load(f: &Fixture, id: &str, cwd: &std::path::Path, background: &[&str]) {
    std::fs::create_dir_all(cwd).unwrap_or_else(|error| panic!("create test directory: {error}"));
    let processes: Vec<_> = background
        .iter()
        .map(|p| json!({"processId":p,"command":"sleep 600","status":"running"}))
        .collect();
    let _ = f
        .core
        .shared
        .store
        .load(
            json!({"session":{"id":id,"cwd":cwd,"status":{"type":"idle"}},
        "entries":[],"turns":[],"backgroundProcesses":processes}),
            vw_session::LoadKind::New,
        )
        .unwrap_or_else(|error| panic!("load test session: {error}"));
}

fn listed(result: ProcessesResult) -> Vec<SessionProcessView> {
    let ProcessesResult::Session { items } = result else {
        panic!("a session list was expected")
    };
    items
}

fn child() -> tokio::process::Child {
    tokio::process::Command::new("sleep")
        .arg("600")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap_or_else(|error| panic!("spawn test process: {error}"))
}

async fn track(f: &Fixture, session: &str, id: &str, process: ProcessRef) {
    let shared = &f.core.shared;
    assert!(
        register(
            Receipt {
                session: session.into(),
                id: id.into(),
                command: "sleep 600".into(),
                pid: process.pid,
                start_token: process.start.0
            },
            shared.vibe_processes.records.clone(),
            shared.procmon.registry().clone(),
            vw_procmon::identity
        )
        .await
        .unwrap_or_else(|error| panic!("publish test receipt: {error}"))
    );
}

fn stop_request(session: &str, id: &str) -> ProcessesRequest {
    ProcessesRequest::StopSession {
        session_id: session.into(),
        id: id.into(),
    }
}

struct Answer {
    approved: bool,
    prompts: Arc<Mutex<Vec<String>>>,
}
impl vw_gate::Confirmer for Answer {
    async fn confirm(&self, request: &vw_gate::ConfirmationRequest) -> vw_gate::Confirmation {
        self.prompts
            .lock()
            .unwrap_or_else(|error| panic!("record confirmation: {error}"))
            .push(request.summary.clone());
        std::future::ready(()).await;
        if self.approved {
            vw_gate::Confirmation::Approved
        } else {
            vw_gate::Confirmation::Declined
        }
    }
}

#[tokio::test]
async fn person_can_find_and_stop_the_original_owners_process_after_a_second_confirmation() {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let f = Fixture::with_confirmer(Answer {
        approved: true,
        prompts: prompts.clone(),
    })
    .await;
    let work = f.root.join("lineage");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "second", &work, &[]);
    load(&f, "other", &f.root.join("other"), &[]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    crate::handoff::move_running(&f.core.shared, "first", "second").await;
    assert!(
        f.core
            .shared
            .procmon
            .registry()
            .for_session("first")
            .iter()
            .any(|p| p.process == identity)
    );
    assert!(
        !f.core
            .shared
            .procmon
            .registry()
            .for_session("second")
            .iter()
            .any(|p| p.process == identity)
    );
    assert!(
        listed(f.core.session_panel("first").await.unwrap())
            .iter()
            .any(|p| p.pid == Some(identity.pid))
    );
    assert_eq!(
        listed(f.core.session_panel("other").await.unwrap()).len(),
        0
    );
    let items = listed(f.core.session_panel("second").await.unwrap());
    let item = items.iter().find(|p| p.pid == Some(identity.pid)).unwrap();
    assert_eq!(item.kind, "vibeEarlier");
    assert_ne!(item.id, format!("vibe:{VIBE_ID}"));
    assert!(matches!(
        f.core.panel_output("second", &item.id).await.unwrap(),
        ProcessesResult::Output {
            available: false,
            ..
        }
    ));
    assert!(
        f.core
            .processes(crate::Origin::DebugApi, stop_request("second", &item.id))
            .await
            .is_err()
    );
    assert!(prompts.lock().unwrap().is_empty());
    // The original chat is not open: the monitor's proof that the process ended is the confirmation, with no call to
    // Vibe for that chat (a chat that is not open has no live record to confirm).
    let stopped = f
        .core
        .processes(crate::Origin::Ui, stop_request("second", &item.id))
        .await
        .unwrap();
    assert!(matches!(
        stopped,
        ProcessesResult::StoppedSession { ref id } if *id == item.id
    ));
    tokio::time::timeout(Duration::from_secs(10), process.wait())
        .await
        .unwrap()
        .unwrap();
    let prompts = prompts.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("sleep 600") && prompts[0].contains("first"));
    f.finish().await;
}

#[tokio::test]
async fn cancelling_the_named_second_confirmation_keeps_the_ancestor_process_running() {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let f = Fixture::with_confirmer(Answer {
        approved: false,
        prompts: prompts.clone(),
    })
    .await;
    let work = f.root.join("declined");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "second", &work, &[]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    crate::handoff::move_running(&f.core.shared, "first", "second").await;
    let items = listed(f.core.session_panel("second").await.unwrap());
    let item = items.iter().find(|p| p.pid == Some(identity.pid)).unwrap();
    assert!(
        f.core
            .processes(crate::Origin::Ui, stop_request("second", &item.id))
            .await
            .is_err()
    );
    assert!(vw_procmon::is_alive(identity));
    let prompts = prompts.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("sleep 600"));
    process.kill().await.unwrap();
    process.wait().await.unwrap();
    f.finish().await;
}

#[tokio::test]
async fn direct_stop_through_the_continuing_chat_cannot_reach_an_ancestor_process() {
    let f = Fixture::new().await;
    let work = f.root.join("direct");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "second", &work, &[]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    crate::handoff::move_running(&f.core.shared, "first", "second").await;
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *f.core.shared.channels.test_transport.lock().unwrap() = Some(fake.clone());
    let reply = f
        .core
        .forward(
            crate::Origin::DebugApi,
            "session/backgroundProcess/stop",
            json!({"sessionId":"second","processId":VIBE_ID}),
            None,
        )
        .await;
    assert!(reply.is_err());
    assert!(
        fake.calls.lock().unwrap().is_empty(),
        "refusal must precede upstream Stop"
    );
    assert!(vw_procmon::is_alive(identity));
    // The Debug API acts as the user and may still name the original owner directly.
    f.core
        .forward(
            crate::Origin::DebugApi,
            "session/backgroundProcess/stop",
            json!({"sessionId":"first","processId":VIBE_ID}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fake.calls.lock().unwrap().len(), 1);
    tokio::time::timeout(Duration::from_secs(10), process.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!vw_procmon::is_alive(identity));
    f.finish().await;
}

#[tokio::test]
async fn a_changed_registration_during_confirmation_never_stops_the_process() {
    struct MoveOwner(Arc<Mutex<Option<OwnProcessRegistry>>>);
    impl vw_gate::Confirmer for MoveOwner {
        async fn confirm(&self, _: &vw_gate::ConfirmationRequest) -> vw_gate::Confirmation {
            let registry = self.0.lock().unwrap().clone().unwrap();
            let _ = registry.hand_off("first", "other");
            std::future::ready(()).await;
            vw_gate::Confirmation::Approved
        }
    }
    let cell = Arc::new(Mutex::new(None));
    let f = Fixture::with_confirmer(MoveOwner(cell.clone())).await;
    let work = f.root.join("changed-owner");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "second", &work, &[]);
    load(&f, "other", &f.root.join("other"), &[]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    *cell.lock().unwrap() = Some(f.core.shared.procmon.registry().clone());
    track(&f, "first", VIBE_ID, identity).await;
    crate::handoff::move_running(&f.core.shared, "first", "second").await;
    let items = listed(f.core.session_panel("second").await.unwrap());
    let item = items.iter().find(|p| p.pid == Some(identity.pid)).unwrap();
    assert!(
        f.core
            .processes(crate::Origin::Ui, stop_request("second", &item.id))
            .await
            .is_err()
    );
    assert!(
        f.core
            .shared
            .procmon
            .registry()
            .for_session("other")
            .iter()
            .any(|p| p.process == identity),
        "the confirmation callback must actually change the registration"
    );
    assert!(vw_procmon::is_alive(identity));
    process.kill().await.unwrap();
    process.wait().await.unwrap();
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_receipt_remains_visible_after_its_original_chat_is_deleted() {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let f = Fixture::with_confirmer(Answer {
        approved: true,
        prompts: prompts.clone(),
    })
    .await;
    let work = f.root.join("deleted");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "second", &work, &[]);
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    let shared = f.core.shared.clone();
    let (entered, paused) = tokio::sync::oneshot::channel();
    let (resume, release) = std::sync::mpsc::channel();
    let registering = shared.clone();
    let receipt = tokio::spawn(async move {
        register(
            Receipt {
                session: "first".into(),
                id: VIBE_ID.into(),
                command: "sleep 600".into(),
                pid: identity.pid,
                start_token: identity.start.0,
            },
            registering.vibe_processes.records.clone(),
            registering.procmon.registry().clone(),
            move |pid| {
                let _ = entered.send(());
                release.recv().unwrap();
                vw_procmon::identity(pid)
            },
        )
        .await
        .unwrap()
    });
    paused.await.unwrap();
    crate::handoff::move_running(&shared, "first", "second").await;
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *shared.channels.test_transport.lock().unwrap() = Some(fake.clone());
    let ambiguous = f
        .core
        .forward(
            crate::Origin::DebugApi,
            "session/backgroundProcess/stop",
            json!({"sessionId":"second", "processId":VIBE_ID}),
            None,
        )
        .await;
    assert!(
        ambiguous.is_err(),
        "an unpublished receipt cannot establish the descendant's authority"
    );
    assert!(
        fake.calls.lock().unwrap().is_empty(),
        "ambiguous Stop must not reach Vibe"
    );
    crate::session_end::deleted(&shared, "first").await;
    resume.send(()).unwrap();
    assert!(receipt.await.unwrap());
    let items = listed(f.core.session_panel("second").await.unwrap());
    let item = items
        .iter()
        .find(|p| p.pid == Some(identity.pid))
        .expect("deleted predecessor disappeared");
    assert_eq!(item.kind, "vibeEarlier");
    assert!(
        f.core
            .processes(crate::Origin::DebugApi, stop_request("second", &item.id))
            .await
            .is_err()
    );
    assert!(vw_procmon::is_alive(identity));
    let stopped = f
        .core
        .processes(crate::Origin::Ui, stop_request("second", &item.id))
        .await
        .unwrap();
    assert!(matches!(
        stopped,
        ProcessesResult::StoppedSession { ref id } if *id == item.id
    ));
    tokio::time::timeout(Duration::from_secs(10), process.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prompts.lock().unwrap().len(), 1);
    f.finish().await;
}

#[tokio::test]
async fn equal_process_ids_do_not_confuse_an_owner_with_its_predecessor() {
    let f = Fixture::new().await;
    let work = f.root.join("same-id");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "second", &work, &[VIBE_ID]);
    let mut old = child();
    let mut fresh = child();
    let old_id = vw_procmon::identity(old.id().unwrap()).unwrap();
    let fresh_id = vw_procmon::identity(fresh.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, old_id).await;
    crate::handoff::move_running(&f.core.shared, "first", "second").await;
    track(&f, "second", VIBE_ID, fresh_id).await;
    let items = listed(f.core.session_panel("second").await.unwrap());
    let predecessor = items.iter().find(|p| p.pid == Some(old_id.pid)).unwrap();
    let own = items.iter().find(|p| p.pid == Some(fresh_id.pid)).unwrap();
    assert_eq!(predecessor.kind, "vibeEarlier");
    assert_eq!(own.kind, "vibe");
    assert_ne!(predecessor.id, own.id);
    let fake = crate::history_test_vibe::FakeVibe::new(0);
    *f.core.shared.channels.test_transport.lock().unwrap() = Some(fake.clone());
    f.core
        .forward(
            crate::Origin::DebugApi,
            "session/backgroundProcess/stop",
            json!({"sessionId":"second","processId":VIBE_ID}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fake.calls.lock().unwrap().len(),
        1,
        "the caller may still stop its own process"
    );
    assert!(vw_procmon::is_alive(old_id));
    old.kill().await.unwrap();
    old.wait().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), fresh.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!vw_procmon::is_alive(fresh_id));
    f.finish().await;
}

#[tokio::test]
async fn other_processes_still_follow_the_handoff() {
    let f = Fixture::new().await;
    let work = f.root.join("other-processes");
    load(&f, "first", &work, &[VIBE_ID]);
    load(&f, "second", &work, &[]);
    let mut vibe = child();
    let mut other = child();
    let vibe_id = vw_procmon::identity(vibe.id().unwrap()).unwrap();
    let other_id = vw_procmon::identity(other.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, vibe_id).await;
    let registry = f.core.shared.procmon.registry();
    let _ = registry.register(OwnProcess {
        session_id: Some("first".into()),
        process: other_id,
        group: ProcessGroup::None,
        class: ProcessClass::Agent,
        label: "other process".into(),
        keep_running: false,
    });
    crate::handoff::move_running(&f.core.shared, "first", "second").await;
    assert!(
        registry
            .for_session("first")
            .iter()
            .any(|p| p.process == vibe_id)
    );
    assert!(
        registry
            .for_session("second")
            .iter()
            .any(|p| p.process == other_id)
    );
    vibe.kill().await.unwrap();
    other.kill().await.unwrap();
    vibe.wait().await.unwrap();
    other.wait().await.unwrap();
    f.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_clears_keep_the_original_owner_and_make_the_line_visible() {
    let f = Fixture::new().await;
    let work = f.root.join("overlap");
    for id in ["first", "second", "third"] {
        load(&f, id, &work, &[]);
    }
    let mut process = child();
    let identity = vw_procmon::identity(process.id().unwrap()).unwrap();
    track(&f, "first", VIBE_ID, identity).await;
    let shared = f.core.shared.clone();
    let records = shared.vibe_processes.records.clone();
    let (held, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let blocker = std::thread::spawn(move || {
        let _guard = records.lock().unwrap();
        let _ = held.send(());
        wait.recv().unwrap();
    });
    ready.await.unwrap();
    let moving = shared.clone();
    let first = tokio::spawn(async move {
        crate::handoff::move_running(&moving, "first", "second").await;
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !shared
            .vibe_processes
            .predecessors("second")
            .contains("first")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let moving = shared.clone();
    let second = tokio::spawn(async move {
        crate::handoff::move_running(&moving, "second", "third").await;
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !shared
            .vibe_processes
            .predecessors("third")
            .contains("second")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    release.send(()).unwrap();
    blocker.join().unwrap();
    first.await.unwrap();
    second.await.unwrap();
    assert!(
        shared
            .procmon
            .registry()
            .for_session("first")
            .iter()
            .any(|p| p.process == identity)
    );
    let items = listed(f.core.session_panel("third").await.unwrap());
    assert!(
        items
            .iter()
            .any(|p| p.pid == Some(identity.pid) && p.kind == "vibeEarlier")
    );
    process.kill().await.unwrap();
    process.wait().await.unwrap();
    f.finish().await;
}
