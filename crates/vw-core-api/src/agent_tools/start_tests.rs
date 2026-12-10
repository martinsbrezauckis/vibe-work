//! Restart port checks against real sockets after the old listener stops; no Vibe or window needed.
//! Uses the server-free core fixture and keeps the reservation throughout socket teardown.

use super::*;
use std::net::TcpListener;

#[cfg(windows)]
#[tokio::test]
async fn a_job_shell_without_a_start_token_never_accepts_a_reused_pid_stand_in() {
    let f = crate::feature_test_core::Fixture::new().await;
    let log = f.root.join("missing-token.log");
    let mut started = vw_agent_tools::spawn::start(&vw_agent_tools::spawn::AgentCommand {
        command: "Start-Sleep -Milliseconds 500",
        cwd: &f.root,
        env: &[],
        log: &log,
    })
    .unwrap();
    assert!(
        started.job.is_some(),
        "the shell must have a job for this case"
    );
    started.start_token = None;
    let reused = ProcessRef {
        pid: started.pid,
        start: StartToken(u64::MAX),
    };
    let identity = super::started_identity_using(&started, |_| Some(reused));
    while started.exited().is_none() {
        std::thread::sleep(Duration::from_millis(20));
    }
    f.finish().await;
    assert_eq!(
        identity, None,
        "a later PID lookup named a different process"
    );
}

fn reserved_listener(session: &str) -> (PortReservation, TcpListener) {
    // A free port is found by binding port 0 and letting go of it; another process on a busy machine can take it
    // before the lease binds it again, so a taken port is simply tried again with a fresh one.
    for _ in 0..20 {
        let probe = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let leases = vw_procmon::PortLeases::new(vw_procmon::LeaseConfig {
            first: port,
            last: port,
            per_session: 1,
        });
        if leases.lease(session, &|_| false).is_err() {
            continue;
        }
        let Ok(reservation) = leases.reserve(session, Some(port), &|_| false) else {
            continue;
        };
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            return (reservation, listener);
        }
    }
    panic!("no free loopback port after 20 tries");
}

/// A plain child process that lives about 3 s with no output, started with std's default handle inheritance.
fn outliving_child() -> std::process::Child {
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("ping");
        command.args(["-n", "4", "127.0.0.1"]);
        command
    } else {
        let mut command = std::process::Command::new("sleep");
        command.arg("3");
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

#[tokio::test]
async fn restart_waits_for_the_stopped_servers_port_to_be_released() {
    let f = crate::feature_test_core::Fixture::new().await;
    let (reservation, old_listener) = reserved_listener("restart");
    let port = reservation.port();
    // The old server stops, but its socket keeps the port busy briefly. The listener itself is that socket:
    // a `try_clone()` copy would be an inheritable handle on Windows (WSADuplicateSocketW), so any child a
    // parallel test spawned meanwhile (git, cmd, rustc) kept the port bound long after this test let go of it.
    // A process the core starts while the old socket is still open (another session's server, a git call) must
    // not keep the port: it outlives the 2 s wait, so an inherited copy would make the restart below fail.
    let mut bystander = outliving_child();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        drop(old_listener);
    });
    let began = Instant::now();
    let result = pick_port(&f.core.shared, "restart", Some(port), Some(reservation));
    let elapsed = began.elapsed();
    release.join().unwrap();
    let _ = bystander.kill();
    let _ = bystander.wait();
    f.finish().await;
    let reservation =
        result.unwrap_or_else(|error| panic!("restart refused after {elapsed:?}: {error}"));
    assert_eq!(reservation.port(), port);
    assert!(elapsed >= Duration::from_millis(200), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[tokio::test]
async fn restart_still_refuses_a_port_that_stays_busy() {
    let f = crate::feature_test_core::Fixture::new().await;
    let (reservation, listener) = reserved_listener("restart-busy");
    let port = reservation.port();
    let began = Instant::now();
    let result = pick_port(
        &f.core.shared,
        "restart-busy",
        Some(port),
        Some(reservation),
    );
    let elapsed = began.elapsed();
    drop(listener);
    f.finish().await;
    let error = result.err().expect("a busy port must still be refused");
    assert_eq!(
        error,
        format!(
            "restart port {port} is not available to bind yet; the old process was stopped; call processes_list and start again on an available leased port"
        )
    );
    assert!(elapsed >= Duration::from_millis(1800), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
}

#[test]
fn a_server_on_a_literal_port_is_named_beside_its_leased_port() {
    // `python3 -m http.server` (no $PORT) listened on 8000 while the reply said port 28112.
    let note = super::port_note(28112, &[8000]).expect("a note when it listens elsewhere");
    assert!(
        note.starts_with("it listens on 8000, not on its leased port 28112"),
        "{note}"
    );
    assert!(note.contains("$PORT"), "{note}");
    let mut reply = serde_json::json!({"port": 28112, "listening": [8000]});
    super::add_port_note(&mut reply, 28112, &[8000]);
    assert_eq!(reply["port"], 28112, "port stays the leased $PORT");
    assert!(reply["portNote"].is_string());
    // Listening on the leased port (also beside others), or not yet listening: no note.
    assert_eq!(super::port_note(28112, &[28112]), None);
    assert_eq!(super::port_note(28112, &[28112, 9229]), None);
    assert_eq!(super::port_note(28112, &[]), None);
}

/// A program that fails a moment after it starts, when the shell was slow to begin: the wait that has already run out
/// still reports its exit and first output, not "running (not listening yet)" with nothing in it.
#[cfg(unix)]
#[tokio::test]
async fn a_silent_start_that_fails_just_after_its_time_is_up_reports_its_first_output() {
    let f = crate::feature_test_core::Fixture::new().await;
    let log = f.root.join("silent-start.log");
    let env = [("PATH".into(), std::env::var_os("PATH").unwrap())];
    let started = vw_agent_tools::spawn::start(&AgentCommand {
        command: "sleep 1; echo boom >&2; exit 3",
        cwd: &f.root,
        env: &env,
        log: &log,
    })
    .unwrap();
    let process = vw_procmon::identity(started.pid).unwrap();
    let reply = wait_for_it(
        &f.core.shared,
        process,
        &started,
        &log,
        28100,
        Instant::now() + Duration::from_millis(300),
    );
    f.finish().await;
    assert_eq!(reply["status"], "exited (code 3)", "{reply}");
    assert_eq!(reply["firstOutput"], serde_json::json!(["boom"]), "{reply}");
}

/// A server that stays silent keeps its answer: the extra wait is bounded and ends in the same status as before.
#[cfg(unix)]
#[tokio::test]
async fn a_silent_start_that_stays_running_still_reads_running_after_the_extra_wait() {
    let f = crate::feature_test_core::Fixture::new().await;
    let log = f.root.join("silent-running.log");
    let env = [("PATH".into(), std::env::var_os("PATH").unwrap())];
    let started = vw_agent_tools::spawn::start(&AgentCommand {
        command: "sleep 30",
        cwd: &f.root,
        env: &env,
        log: &log,
    })
    .unwrap();
    let process = vw_procmon::identity(started.pid).unwrap();
    let began = Instant::now();
    let reply = wait_for_it(
        &f.core.shared,
        process,
        &started,
        &log,
        28100,
        Instant::now() + Duration::from_millis(200),
    );
    let waited = began.elapsed();
    let _ = std::process::Command::new("kill")
        .args(["-KILL", "--", &format!("-{}", started.pid)])
        .status();
    f.finish().await;
    assert_eq!(reply["status"], "running (not listening yet)", "{reply}");
    assert!(waited < Duration::from_secs(4), "{waited:?}");
}
