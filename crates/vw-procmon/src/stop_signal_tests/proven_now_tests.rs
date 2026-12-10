//! Synthetic Stop proof and late-member tests extracted from the Unix signal tests.
use super::super::proven_now;
use super::*;
use crate::types::{ProcessInfo, SelfInfo, StartToken};

/// T's original handle has exited. A new table row with T's PID and tick, and a child in the same group,
/// cannot revive A's fact. B's independent live registration remains usable; a restored record has no handle.
#[test]
fn reaped_registration_cannot_prove_same_tick_replacement_or_its_child() {
    let mut t = spawn_serial(Command::new("sleep").arg("600").process_group(0)).unwrap();
    let mut b = spawn_serial(Command::new("sleep").arg("600").process_group(0)).unwrap();
    let t_ref = crate::identity(t.id()).unwrap();
    let b_ref = crate::identity(b.id()).unwrap();
    let monitor = crate::ProcMon::new(crate::ProcMonConfig::default()).unwrap();
    let _ = monitor.registry().register(agent_shell("a", t_ref));
    let _ = monitor.registry().register(agent_shell("b", b_ref));
    let admitted = monitor.inputs(&[]);
    assert_eq!(admitted.own.len(), 2);
    t.kill().unwrap();
    t.wait().unwrap();
    let _ = monitor
        .registry()
        .register_restored(agent_shell("a", t_ref));
    let n = 900_001;
    let snapshot = table(vec![
        row(t_ref.pid, 1, t_ref.pid, t_ref.start.0),
        row(n, t_ref.pid, t_ref.pid, t_ref.start.0 + 1),
        row(b_ref.pid, 1, b_ref.pid, b_ref.start.0),
    ]);
    let inputs = monitor.inputs(&[]);
    assert_eq!(inputs.own.len(), 1, "only B has its original live handle");
    assert_eq!(inputs.own[0].process, b_ref);
    let authority = Authority::Session("a".into());
    let plan = Plan {
        group: Some(t_ref.pid),
        target: t_ref,
        members: vec![
            t_ref,
            ProcessRef {
                pid: n,
                start: StartToken(t_ref.start.0 + 1),
            },
        ],
        names: std::collections::HashMap::new(),
    };
    let held = plan.members.clone();
    assert_eq!(
        super::super::confirmed(
            &snapshot,
            &super::super::StopProof {
                plan: &plan,
                inputs: &admitted,
                registry: Some(monitor.registry()),
                authority: &authority,
                exact_session: Some("a"),
            },
            &held
        ),
        Vec::<ProcessRef>::new()
    );
    b.kill().unwrap();
    b.wait().unwrap();
}

fn row(id: u32, parent: u32, group: u32, start: u64) -> ProcessInfo {
    ProcessInfo {
        pid: id,
        ppid: Some(parent),
        pgid: Some(group),
        sid: None,
        start: Some(StartToken(start)),
        same_user: Some(true),
        name: format!("p{id}"),
        exe: None,
        cmdline: Vec::new(),
        cwd: None,
        alive: true,
    }
}

fn table(rows: Vec<ProcessInfo>) -> Snapshot {
    Snapshot {
        listeners: Vec::new(),
        processes: rows.into_iter().map(|p| (p.pid, p)).collect(),
        me: SelfInfo {
            pid: 5,
            pgid: Some(5),
        },
        took: Duration::ZERO,
    }
}

fn reference(pid: u32, start: u64) -> ProcessRef {
    ProcessRef {
        pid,
        start: StartToken(start),
    }
}

fn plan(members: &[ProcessRef]) -> Plan {
    Plan {
        group: Some(100),
        members: members.to_vec(),
        target: members[0],
        names: std::collections::HashMap::new(),
    }
}

/// What a second look at the group may add: only a program the caller owns on its own current provenance (here
/// a registered fact). A child of a process that was signalled, a program merely sitting in the group, one in
/// another group and another user's are all left alone.
#[test]
fn a_late_member_needs_its_own_current_fact() {
    let target = reference(100, 10);
    let signalled_child = reference(101, 20);
    let registered = reference(103, 31);
    let mut other_user = row(106, 1, 100, 34);
    other_user.same_user = Some(false);
    let snap = table(vec![
        row(101, 1, 100, 20),
        row(102, 101, 100, 30),
        row(103, 1, 100, 31),
        row(104, 1, 100, 32),
        row(105, 1, 200, 33),
        other_user,
    ]);
    let mut own = agent_shell("a", registered);
    own.group = ProcessGroup::None;
    let inputs = Inputs {
        own: vec![agent_shell("a", target), own],
        ..Inputs::default()
    };
    let authority = Authority::Session("a".into());
    let found = proven_now(
        &snap,
        &plan(&[target, signalled_child]),
        &[target, signalled_child],
        &inputs,
        &authority,
    );
    assert_eq!(found, vec![registered], "{found:?}");
}

/// A signalled member is reaped and its pid and start token are taken by an unrelated program U, whose child N
/// joins the group: N is not the caller's (it descends from U, not from anything the caller started) and is
/// neither found nor confirmed, so it gets no signal.
#[test]
fn a_reused_pid_of_a_signalled_member_proves_no_late_child() {
    let target = reference(100, 10);
    let signalled = reference(101, 20);
    let late = reference(102, 30);
    let snap = table(vec![
        row(100, 1, 100, 10),
        // The unrelated program that took the signalled member's pid and start token, in another group.
        row(101, 1, 300, 20),
        // Its child, which joined the target's group.
        row(102, 101, 100, 30),
    ]);
    let inputs = Inputs {
        own: vec![agent_shell("a", target)],
        ..Inputs::default()
    };
    let authority = Authority::Session("a".into());
    let plan = plan(&[target, signalled]);
    let found = proven_now(&snap, &plan, &[target, signalled], &inputs, &authority);
    assert_eq!(found, Vec::<ProcessRef>::new(), "{found:?}");
    let kept = super::super::confirmed(
        &snap,
        &proof(&plan, &inputs, &authority, Some("a")),
        &[late],
    );
    assert_eq!(kept, Vec::<ProcessRef>::new(), "{kept:?}");
}

/// A program that is the session's own fact (registered for it) is proven without descent; the ledger authority
/// adds no late member at all.
#[test]
fn a_registered_fact_is_added_but_the_ledger_adds_nobody() {
    let target = reference(100, 10);
    let registered = reference(103, 31);
    let snap = table(vec![row(100, 1, 100, 10), row(103, 1, 100, 31)]);
    let mut inputs = Inputs {
        own: vec![agent_shell("a", target)],
        ..Inputs::default()
    };
    let mut own = agent_shell("a", registered);
    own.group = ProcessGroup::None;
    inputs.own.push(own);
    let session = proven_now(
        &snap,
        &plan(&[target]),
        &[target],
        &inputs,
        &Authority::Session("a".into()),
    );
    assert_eq!(session, vec![registered]);
    let ledger = proven_now(
        &snap,
        &plan(&[target]),
        &[target],
        &inputs,
        &Authority::Ledger,
    );
    assert!(ledger.is_empty(), "{ledger:?}");
}

fn proof<'a>(
    plan: &'a Plan,
    inputs: &'a Inputs,
    authority: &'a Authority,
    exact_session: Option<&'a str>,
) -> super::super::StopProof<'a> {
    super::super::StopProof {
        plan,
        inputs,
        registry: None,
        authority,
        exact_session,
    }
}

/// The same pid and start token behind a handle opened after the plan, but in another group, is not the
/// planned member: it is not confirmed, so it is never signalled. The same pid and token in the group but
/// not a descendant of the target (and no fact) is not confirmed either.
#[test]
fn a_replacement_with_the_same_pid_and_token_is_not_confirmed() {
    let target = reference(100, 10);
    let member = reference(101, 20);
    let inputs = Inputs {
        own: vec![agent_shell("a", target)],
        ..Inputs::default()
    };
    let authority = Authority::Session("a".into());
    let plan = plan(&[target, member]);
    let held = [target, member];
    let kept = |rows: Vec<ProcessInfo>| {
        super::super::confirmed(
            &table(rows),
            &proof(&plan, &inputs, &authority, Some("a")),
            &held,
        )
    };
    // The planned member: a child of the target, in the group.
    assert_eq!(
        kept(vec![row(100, 1, 100, 10), row(101, 100, 100, 20)]),
        vec![target, member]
    );
    // Another group now.
    assert_eq!(
        kept(vec![row(100, 1, 100, 10), row(101, 1, 300, 20)]),
        vec![target]
    );
    // In the group but nothing ties it to the target.
    assert_eq!(
        kept(vec![row(100, 1, 100, 10), row(101, 1, 100, 20)]),
        vec![target]
    );
}

/// A target that is not proven in the fresh look (its pid reused, not registered for the session, or registered
/// for another one) confirms nothing, members included.
#[test]
fn a_target_that_is_not_proven_confirms_nothing() {
    let target = reference(100, 10);
    let member = reference(101, 20);
    let held = [target, member];
    let rows = || vec![row(100, 1, 100, 10), row(101, 100, 100, 20)];
    let registered = Inputs {
        own: vec![agent_shell("a", target)],
        ..Inputs::default()
    };
    let unregistered = Inputs::default();
    let plan = plan(&held);
    let confirm = |inputs: &Inputs, session: &str, rows: Vec<ProcessInfo>| {
        let authority = Authority::Session(session.into());
        super::super::confirmed(
            &table(rows),
            &proof(&plan, inputs, &authority, Some(session)),
            &held,
        )
    };
    assert_eq!(confirm(&registered, "a", rows()), vec![target, member]);
    // Not registered for the session at all, or registered for another chat.
    assert_eq!(
        confirm(&unregistered, "a", rows()),
        Vec::<ProcessRef>::new()
    );
    assert_eq!(confirm(&registered, "b", rows()), Vec::<ProcessRef>::new());
    // Its pid belongs to a process with another start token now.
    let reused = vec![row(100, 1, 100, 99), row(101, 100, 100, 20)];
    assert_eq!(confirm(&registered, "a", reused), Vec::<ProcessRef>::new());
}

/// After the first TERM a newly found member is confirmed only by its own current fact: a child of the
/// registered target is, a child of a process that was merely signalled (and may be another process by now) is
/// not.
#[test]
fn a_newcomer_is_confirmed_only_by_its_own_fact() {
    let target = reference(100, 10);
    let child = reference(101, 20);
    let newcomer = reference(102, 30);
    let inputs = Inputs {
        own: vec![agent_shell("a", target)],
        ..Inputs::default()
    };
    let authority = Authority::Session("a".into());
    let plan = plan(&[target, child]);
    let held = [newcomer];
    let confirm = |parent: u32| {
        super::super::confirmed(
            &table(vec![
                row(100, 1, 100, 10),
                row(101, 1, 100, 20),
                row(102, parent, 100, 30),
            ]),
            &proof(&plan, &inputs, &authority, Some("a")),
            &held,
        )
    };
    assert_eq!(confirm(100), vec![newcomer]);
    assert_eq!(confirm(101), Vec::<ProcessRef>::new());
    assert_eq!(confirm(1), Vec::<ProcessRef>::new());
}

/// The ledger authority confirms descendants only, never a program that merely sits in the group.
#[test]
fn the_ledger_confirms_descendants_only() {
    let target = reference(100, 10);
    let child = reference(101, 20);
    let stranger = reference(103, 31);
    let inputs = Inputs::default();
    let plan = plan(&[target, child, stranger]);
    let held = [target, child, stranger];
    let confirmed = super::super::confirmed(
        &table(vec![
            row(100, 1, 100, 10),
            row(101, 100, 100, 20),
            row(103, 1, 100, 31),
        ]),
        &proof(&plan, &inputs, &Authority::Ledger, None),
        &held,
    );
    assert_eq!(confirmed, vec![target, child]);
}
