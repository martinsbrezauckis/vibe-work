//! A registered agent shell's Job Object (Windows) with a stand-in job: what the shell left running is listed as the
//! chat's, and a stop of any member ends exactly the job, through the job. Job membership is the only proof: the
//! tests below also pin what it must never claim (a process created after the shell exited, a reused pid, a stop
//! after the last member exited). The logic is shared by every OS, so these run everywhere; the stops that end real
//! processes run where `sleep` exists.
use super::*;
use crate::attribution::{Confidence, Evidence, Inputs, Owner};
use crate::jobs::{JobHandle, ShellJob, left_in_jobs};
use crate::registry::{OwnProcess, OwnProcessRegistry, ProcessClass, ProcessGroup};
use crate::types::{ProcessInfo, SelfInfo, StartToken};
use std::collections::BTreeMap;
use std::io;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A job whose answer a test sets, and whose end kills the processes it owns.
#[derive(Debug, Default)]
struct StandInJob {
    answer: Mutex<Option<Vec<u32>>>,
    owned: Mutex<Vec<Child>>,
    ended: Mutex<u32>,
    /// What the job still lists after its end (a member that was not ended), when a test sets it.
    survivors: Mutex<Vec<u32>>,
    fail_after_end: Mutex<bool>,
}

impl StandInJob {
    fn listing(pids: &[u32]) -> Arc<Self> {
        let job = Arc::new(Self::default());
        job.set(Some(pids.to_vec()));
        job
    }

    fn set(&self, answer: Option<Vec<u32>>) {
        *self.answer.lock().unwrap() = answer;
    }

    #[cfg(unix)]
    fn own(&self, child: Child) {
        let mut answer = self.answer.lock().unwrap();
        answer.get_or_insert_with(Vec::new).push(child.id());
        self.owned.lock().unwrap().push(child);
    }

    #[cfg(unix)]
    fn survive(&self, pids: &[u32]) {
        *self.survivors.lock().unwrap() = pids.to_vec();
    }

    #[cfg(unix)]
    fn ended(&self) -> u32 {
        *self.ended.lock().unwrap()
    }
}

impl JobHandle for StandInJob {
    fn members(&self) -> Option<Vec<u32>> {
        self.answer.lock().unwrap().clone()
    }

    fn terminate(&self) -> io::Result<()> {
        *self.ended.lock().unwrap() += 1;
        for child in self.owned.lock().unwrap().iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        *self.answer.lock().unwrap() = if *self.fail_after_end.lock().unwrap() {
            None
        } else {
            Some(self.survivors.lock().unwrap().clone())
        };
        Ok(())
    }
}

impl Drop for StandInJob {
    fn drop(&mut self) {
        for child in self.owned.lock().unwrap().iter_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

const APP: u32 = 50;

fn process(pid: u32, start: u64, alive: bool) -> ProcessInfo {
    ProcessInfo {
        pid,
        ppid: Some(1),
        pgid: None,
        sid: None,
        start: Some(StartToken(start)),
        same_user: Some(true),
        name: format!("p{pid}"),
        exe: None,
        cmdline: Vec::new(),
        cwd: None,
        alive,
    }
}

fn snapshot(processes: Vec<ProcessInfo>) -> Snapshot {
    Snapshot {
        listeners: Vec::new(),
        processes: processes
            .into_iter()
            .map(|p| (p.pid, p))
            .collect::<BTreeMap<_, _>>(),
        me: SelfInfo {
            pid: APP,
            pgid: None,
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

fn shell(session: &str, pid: u32, start: u64) -> OwnProcess {
    OwnProcess {
        session_id: Some(session.to_owned()),
        process: reference(pid, start),
        group: ProcessGroup::WindowsJob {
            name: format!("process_start-{pid}"),
        },
        class: ProcessClass::Agent,
        label: "process_start".to_owned(),
        keep_running: false,
    }
}

fn inputs_of(shells: &[(&OwnProcess, &Arc<StandInJob>)]) -> Inputs {
    Inputs {
        own: shells.iter().map(|(own, _)| (*own).clone()).collect(),
        jobs: shells
            .iter()
            .map(|(own, job)| ShellJob {
                shell: own.process,
                job: JobRef::new((*job).clone()),
            })
            .collect(),
        ..Inputs::default()
    }
}

fn left(snapshot: &Snapshot, inputs: &Inputs, session: &str) -> Vec<u32> {
    left_in_jobs(snapshot, inputs, session)
        .iter()
        .map(|m| m.member.pid)
        .collect()
}

fn owner_of(
    snapshot: &Snapshot,
    inputs: &Inputs,
    pid: u32,
) -> (Option<String>, bool, Vec<Evidence>) {
    let attributed = Attribution::new(snapshot, inputs).process(pid);
    let fact = attributed.confidence == Some(Confidence::Fact);
    (
        attributed.owner.session().map(str::to_owned),
        fact,
        attributed.evidence,
    )
}

#[test]
fn what_an_exited_shell_left_in_its_job_is_listed_for_its_chat_only() {
    // Shell 100 (gone) left 101 running; chat "b" has its own exited shell 200 with 201.
    let snap = snapshot(vec![process(101, 20, true), process(201, 22, true)]);
    let (own_a, own_b) = (shell("a", 100, 10), shell("b", 200, 12));
    let (job_a, job_b) = (StandInJob::listing(&[101]), StandInJob::listing(&[201]));
    let inputs = inputs_of(&[(&own_a, &job_a), (&own_b, &job_b)]);
    assert_eq!(left(&snap, &inputs, "a"), vec![101]);
    assert_eq!(left(&snap, &inputs, "b"), vec![201]);
    assert_eq!(left(&snap, &inputs, "c"), Vec::<u32>::new());
}

#[test]
fn a_process_created_after_the_shell_exited_is_never_listed_claimed_or_stopped() {
    // 150 is an unrelated process the person started after the shell exited, in the chat's own folder: the job does
    // not hold it, so it is nobody's fact and not listed, whatever its pid or start time.
    let snap = snapshot(vec![process(101, 20, true), process(150, 90, true)]);
    let own_a = shell("a", 100, 10);
    let job = StandInJob::listing(&[101]);
    let inputs = inputs_of(&[(&own_a, &job)]);
    assert_eq!(left(&snap, &inputs, "a"), vec![101]);
    assert_eq!(owner_of(&snap, &inputs, 150).0, None);
    assert_eq!(owner_of(&snap, &inputs, 101).0.as_deref(), Some("a"));
}

#[test]
fn a_reused_pid_is_never_claimed() {
    let own_a = shell("a", 100, 10);
    let job = StandInJob::listing(&[]);
    let inputs = inputs_of(&[(&own_a, &job)]);
    // The shell's pid now belongs to another process (another start), the job is empty: nothing is claimed.
    let reused_shell = snapshot(vec![process(100, 40, true)]);
    assert_eq!(left(&reused_shell, &inputs, "a"), Vec::<u32>::new());
    assert_eq!(owner_of(&reused_shell, &inputs, 100).0, None);
    // A former member's pid is held by an unrelated process, the job no longer lists it: nothing is claimed.
    let reused_member = snapshot(vec![process(101, 60, true)]);
    assert_eq!(left(&reused_member, &inputs, "a"), Vec::<u32>::new());
    assert_eq!(owner_of(&reused_member, &inputs, 101).0, None);
    // A pid the job lists that the scan shows as an older process (the member exited and the pid moved on between
    // the scan and the list) is not claimed either: it cannot have been in a job made after it started.
    job.set(Some(vec![101]));
    let stale = snapshot(vec![process(101, 5, true)]);
    assert_eq!(left(&stale, &inputs, "a"), Vec::<u32>::new());
    assert_eq!(owner_of(&stale, &inputs, 101).0, None);
}

#[test]
fn a_pid_in_the_list_that_the_scan_cannot_show_as_a_member_is_not_listed() {
    // 103 is another user's, 104 is gone, 105 is this app, 999 is not in the scan.
    let mut foreign = process(103, 25, true);
    foreign.same_user = Some(false);
    let snap = snapshot(vec![
        process(101, 20, true),
        foreign,
        process(104, 30, false),
        process(APP, 40, true),
    ]);
    let own_a = shell("a", 100, 10);
    let job = StandInJob::listing(&[101, 103, 104, APP, 999]);
    let inputs = inputs_of(&[(&own_a, &job)]);
    assert_eq!(left(&snap, &inputs, "a"), vec![101]);
}

#[test]
fn nothing_is_listed_while_the_shell_is_in_its_job_or_when_the_job_cannot_be_asked() {
    let own_a = shell("a", 100, 10);
    let job = StandInJob::listing(&[100, 101]);
    let inputs = inputs_of(&[(&own_a, &job)]);
    // The shell is still in its job: it and its descendants are listed as the shell's own, not as left behind.
    let running = snapshot(vec![process(100, 10, true), process(101, 20, true)]);
    assert_eq!(left(&running, &inputs, "a"), Vec::<u32>::new());
    // The shell is gone and the job does not answer: nothing is concluded.
    let gone = snapshot(vec![process(101, 20, true)]);
    job.set(None);
    assert_eq!(left(&gone, &inputs, "a"), Vec::<u32>::new());
    assert_eq!(owner_of(&gone, &inputs, 101).0, None);
}

#[test]
fn a_member_of_the_job_is_a_fact_of_its_chat_also_while_the_shell_runs() {
    // 101 is the shell's grandchild whose parent ended: no descent reaches it, the job does.
    let (own_a, own_b) = (shell("a", 100, 10), shell("b", 200, 12));
    let (job_a, job_b) = (
        StandInJob::listing(&[100, 101]),
        StandInJob::listing(&[200]),
    );
    let inputs = inputs_of(&[(&own_a, &job_a), (&own_b, &job_b)]);
    let snap = snapshot(vec![
        process(100, 10, true),
        process(101, 20, true),
        process(200, 12, true),
        process(300, 30, true),
    ]);
    let (owner, fact, evidence) = owner_of(&snap, &inputs, 101);
    assert_eq!(owner.as_deref(), Some("a"));
    assert!(fact, "a job member is a fact, not an inference");
    assert_eq!(
        evidence,
        vec![Evidence::RegisteredJob {
            session_id: "a".into(),
            shell_pid: 100
        }]
    );
    // The shell is its own registration; a process outside every job is nobody's.
    assert_eq!(owner_of(&snap, &inputs, 100).0.as_deref(), Some("a"));
    assert_eq!(owner_of(&snap, &inputs, 300).0, None);
    assert!(matches!(
        Attribution::new(&snap, &inputs).process(300).owner,
        Owner::OtherApp { .. }
    ));
}

#[test]
fn the_registry_keeps_the_job_with_its_registration_and_forgets_it_with_it() {
    let registry = OwnProcessRegistry::default();
    let job = StandInJob::listing(&[100]);
    let own = shell("a", 100, 10);
    let id = registry.register_with_job(own.clone(), JobRef::new(job));
    assert_eq!(registry.jobs().len(), 1);
    assert_eq!(registry.jobs()[0].shell, own.process);
    let _ = registry.unregister(id);
    assert_eq!(registry.jobs(), Vec::new());
    let job = StandInJob::listing(&[100]);
    let _ = registry.register_with_job(own.clone(), JobRef::new(job));
    registry.unregister_process(own.process);
    assert_eq!(registry.jobs(), Vec::new());
    assert_eq!(registry.list(), Vec::new());
}

#[cfg(unix)]
mod ends_real_processes {
    use super::*;
    use crate::stop::{Authority, StopConfig, StopError, StopOutcome, StopRefusal};
    use std::process::{Command, Stdio};

    fn registered(inputs: &Inputs) -> OwnProcessRegistry {
        let registry = OwnProcessRegistry::default();
        for own in &inputs.own {
            if let Some(job) = inputs.jobs.iter().find(|job| job.shell == own.process) {
                let _ = registry.register_with_job(own.clone(), job.job.clone());
            }
        }
        registry
    }

    fn stop(
        target: ProcessRef,
        authority: &Authority,
        inputs: &Inputs,
        config: &StopConfig,
    ) -> Result<StopOutcome, StopError> {
        crate::stop::stop(target, authority, inputs, &registered(inputs), config)
    }

    fn stop_registered(
        target: ProcessRef,
        session: &str,
        inputs: &Inputs,
        config: &StopConfig,
    ) -> Result<StopOutcome, StopError> {
        crate::stop::stop_registered(target, session, inputs, &registered(inputs), config)
    }

    fn sleeper() -> Child {
        Command::new("sleep")
            .arg("600")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// An exited shell of `session` (its record names a gone process) whose job holds `left` sleepers.
    fn exited_shell_with(
        session: &str,
        left: usize,
    ) -> (OwnProcess, Arc<StandInJob>, Vec<ProcessRef>) {
        let mut gone = sleeper();
        let shell_ref = crate::identity(gone.id()).unwrap();
        gone.kill().unwrap();
        gone.wait().unwrap();
        let job = StandInJob::listing(&[]);
        let members: Vec<ProcessRef> = (0..left)
            .map(|_| {
                let child = sleeper();
                let identity = crate::identity(child.id()).unwrap();
                job.own(child);
                identity
            })
            .collect();
        let mut own = shell(session, shell_ref.pid, 0);
        own.process = shell_ref;
        (own, job, members)
    }

    #[test]
    fn a_stop_of_one_member_ends_exactly_the_whole_job() {
        let (own_a, job_a, members) = exited_shell_with("a", 2);
        let (own_b, job_b, others) = exited_shell_with("b", 1);
        let mut outsider = sleeper();
        let inputs = inputs_of(&[(&own_a, &job_a), (&own_b, &job_b)]);
        let outcome = stop(
            members[0],
            &Authority::Session("a".into()),
            &inputs,
            &StopConfig::default(),
        )
        .unwrap();
        let outsider_runs = outsider.try_wait().unwrap().is_none();
        let other_runs = crate::is_alive(others[0]);
        outsider.kill().unwrap();
        outsider.wait().unwrap();
        assert!(outcome.gone, "{outcome:?}");
        assert_eq!(outcome.remaining, Vec::<u32>::new());
        assert_eq!(job_a.ended(), 1, "the job was ended once, as a whole");
        assert!(members.iter().all(|m| !crate::is_alive(*m)));
        assert!(outsider_runs, "a process outside the job is untouched");
        assert!(other_runs, "another chat's job is untouched");
        assert_eq!(job_b.ended(), 0);
        let mut named: Vec<u32> = outcome.members.clone();
        named.sort_unstable();
        let mut wanted: Vec<u32> = members.iter().map(|m| m.pid).collect();
        wanted.sort_unstable();
        assert_eq!(named, wanted);
    }

    #[test]
    fn a_process_the_job_still_holds_after_it_was_ended_is_reported_as_still_running() {
        let (own_a, job_a, members) = exited_shell_with("a", 1);
        // The job lists a member the scan did not show, and it outlives the end of the job.
        let mut late = sleeper();
        job_a.survive(&[late.id()]);
        let inputs = inputs_of(&[(&own_a, &job_a)]);
        let config = StopConfig {
            kill_grace: Duration::from_millis(300),
            ..StopConfig::default()
        };
        let outcome = stop(
            members[0],
            &Authority::Session("a".into()),
            &inputs,
            &config,
        )
        .unwrap();
        late.kill().unwrap();
        late.wait().unwrap();
        assert_eq!(job_a.ended(), 1);
        assert!(!outcome.gone, "{outcome:?}");
        assert_eq!(outcome.remaining, vec![late.id()], "{outcome:?}");
    }

    #[test]
    fn a_failed_post_termination_query_never_reports_a_completed_stop() {
        let (own, job, members) = exited_shell_with("a", 1);
        *job.fail_after_end.lock().unwrap() = true;
        let inputs = inputs_of(&[(&own, &job)]);
        let result = stop(
            members[0],
            &Authority::Session("a".into()),
            &inputs,
            &StopConfig::default(),
        );
        assert_eq!(job.ended(), 1);
        assert!(
            result.is_err(),
            "unknown membership was completed: {result:?}"
        );
    }

    #[test]
    fn an_exited_registered_shell_still_ends_its_job_when_a_chosen_member_is_gone() {
        let (own, job, members) = exited_shell_with("a", 2);
        // The member an earlier listing might have selected is gone. The held job now names only the survivor.
        {
            let mut children = job.owned.lock().unwrap();
            children[0].kill().unwrap();
            children[0].wait().unwrap();
        }
        job.set(Some(vec![members[1].pid]));
        let inputs = inputs_of(&[(&own, &job)]);
        let result = stop_registered(own.process, "a", &inputs, &StopConfig::default()).unwrap();
        assert!(result.gone, "{result:?}");
        assert_eq!(job.ended(), 1, "the held job must be ended");
        assert!(members.iter().all(|member| !crate::is_alive(*member)));
    }

    #[test]
    fn an_unreadable_registered_job_refuses_stop() {
        let (own, job, members) = exited_shell_with("a", 1);
        job.set(None);
        let inputs = inputs_of(&[(&own, &job)]);
        let result = stop_registered(own.process, "a", &inputs, &StopConfig::default());
        assert!(
            result.is_err(),
            "unknown membership was completed: {result:?}"
        );
        assert_eq!(job.ended(), 0);
        assert!(crate::is_alive(members[0]));
    }

    #[test]
    fn another_chat_is_refused_and_nothing_is_ended() {
        let (own_a, job_a, members) = exited_shell_with("a", 1);
        let inputs = inputs_of(&[(&own_a, &job_a)]);
        let refused = stop(
            members[0],
            &Authority::Session("b".into()),
            &inputs,
            &StopConfig::default(),
        );
        let still_runs = crate::is_alive(members[0]);
        assert!(
            matches!(
                refused,
                Err(StopError::Refused(StopRefusal::NotThisSession { .. }))
            ),
            "{refused:?}"
        );
        assert!(still_runs);
        assert_eq!(job_a.ended(), 0);
    }

    #[test]
    fn an_unrelated_process_created_after_the_shell_exited_is_refused_and_untouched() {
        let (own_a, job_a, _members) = exited_shell_with("a", 1);
        let mut unrelated = sleeper();
        let target = crate::identity(unrelated.id()).unwrap();
        let inputs = inputs_of(&[(&own_a, &job_a)]);
        let refused = stop(
            target,
            &Authority::Session("a".into()),
            &inputs,
            &StopConfig::default(),
        );
        let still_runs = unrelated.try_wait().unwrap().is_none();
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
        assert!(matches!(refused, Err(StopError::Refused(_))), "{refused:?}");
        assert!(still_runs);
        assert_eq!(job_a.ended(), 0, "the job was not ended for it");
    }

    #[test]
    fn a_reused_pid_is_refused_and_untouched() {
        // The member exited and the job is empty; an unrelated process holds a pid it once had.
        let (own_a, job_a, _members) = exited_shell_with("a", 0);
        let mut unrelated = sleeper();
        let target = crate::identity(unrelated.id()).unwrap();
        job_a.set(Some(Vec::new()));
        let inputs = inputs_of(&[(&own_a, &job_a)]);
        let refused = stop(
            target,
            &Authority::Session("a".into()),
            &inputs,
            &StopConfig::default(),
        );
        let still_runs = unrelated.try_wait().unwrap().is_none();
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
        assert!(matches!(refused, Err(StopError::Refused(_))), "{refused:?}");
        assert!(still_runs);
        assert_eq!(job_a.ended(), 0);
    }

    #[test]
    fn a_stop_after_the_last_member_exited_signals_nothing() {
        let (own_a, job_a, members) = exited_shell_with("a", 1);
        // The last member exits by itself; the job is empty.
        let mut owned = job_a.owned.lock().unwrap().drain(..).collect::<Vec<_>>();
        for child in &mut owned {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        job_a.set(Some(Vec::new()));
        let inputs = inputs_of(&[(&own_a, &job_a)]);
        let outcome = stop(
            members[0],
            &Authority::Session("a".into()),
            &inputs,
            &StopConfig::default(),
        )
        .unwrap();
        assert!(outcome.already_gone, "{outcome:?}");
        assert!(outcome.gone);
        assert_eq!(job_a.ended(), 0, "an empty job is not ended");
        // The process is alive in the scan but the job no longer lists it (it exited and the scan was older): refused.
        let mut alive = sleeper();
        let target = crate::identity(alive.id()).unwrap();
        let refused = stop(
            target,
            &Authority::Session("a".into()),
            &inputs,
            &StopConfig::default(),
        );
        let still_runs = alive.try_wait().unwrap().is_none();
        alive.kill().unwrap();
        alive.wait().unwrap();
        assert!(matches!(refused, Err(StopError::Refused(_))), "{refused:?}");
        assert!(still_runs);
        assert_eq!(job_a.ended(), 0);
    }

    #[test]
    fn a_job_that_holds_a_process_that_is_not_ours_is_not_ended() {
        let (own_a, job_a, members) = exited_shell_with("a", 1);
        let inputs = inputs_of(&[(&own_a, &job_a)]);
        // This test process itself shows up in the job's list: ending the job would end the app.
        job_a.set(Some(vec![members[0].pid, std::process::id()]));
        let refused = stop(
            members[0],
            &Authority::Session("a".into()),
            &inputs,
            &StopConfig::default(),
        );
        let still_runs = crate::is_alive(members[0]);
        assert!(
            matches!(
                refused,
                Err(StopError::Refused(StopRefusal::GroupShared { .. }))
            ),
            "{refused:?}"
        );
        assert!(still_runs);
        assert_eq!(job_a.ended(), 0);
    }
}
