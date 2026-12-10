//! Windows: a `process_start` shell that starts a program in the background and exits. The shell runs in a Job
//! Object of its own, so the program stays the chat's after the shell is gone: `processes_list` shows it, Stop ends
//! exactly that job, another chat can neither stop it nor lose its own work, and a process that merely started
//! later in the chat's folder is never listed or stopped. Uses the server-free core fixture and the real
//! `process_start`; run by the core unit suite on Windows.
use super::{process_restart, process_stop, processes_list, restart_launch};
use crate::agent_tools::start::{StartRequest, process_start};
use crate::feature_test_core::Fixture;
use serde_json::{Value, json};
use std::process::{Child, Command, Stdio};
use vw_procmon::ProcessRef;

// Each test below starts real servers and has its own lease range (`Fixture::with_lease_range`): tests of one process
// otherwise lease the same default port, and one test's server then holds the port another test's server needs.
const LEFT: &str = "still running after the shell that started it exited";

/// Ends the programs a test leaves behind, also when an assertion fails first (only the exact process it recorded).
struct Leftover {
    processes: Vec<ProcessRef>,
    children: Vec<Child>,
}

impl Drop for Leftover {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        for process in &self.processes {
            if vw_procmon::is_alive(*process) {
                let _ = Command::new("taskkill")
                    .args(["/F", "/PID", &process.pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }
}

fn start(f: &Fixture, session: &str, command: &str) -> Value {
    let shared = &f.core.shared;
    process_start(
        shared,
        shared.agent_tools.as_ref().unwrap(),
        &StartRequest {
            session_id: session,
            command,
            cwd: None,
            port: None,
        },
        None,
        None,
    )
    .unwrap()
}

/// The pid the command printed as `child=<pid>`.
fn child_pid(reply: &Value) -> u32 {
    reply["firstOutput"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|line| line.as_str()?.strip_prefix("child=")?.trim().parse().ok())
        .unwrap_or_else(|| panic!("the command printed no child pid: {reply}"))
}

fn listed(reply: &Value, pid: u32) -> Option<&Value> {
    reply["processes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["pid"] == pid)
}

#[tokio::test]
async fn a_program_left_running_by_an_exited_shell_stays_listed_and_stoppable() {
    let f = Fixture::with_lease_range(28500, 28519).await;
    let (folder_s, folder_t) = (f.root.join("chat-s"), f.root.join("chat-t"));
    f.load("s", &folder_s, &[], false);
    f.load("t", &folder_t, &[], false);
    let shared = &f.core.shared;
    let tools = shared.agent_tools.as_ref().unwrap();
    let mut cleanup = Leftover {
        processes: Vec::new(),
        children: Vec::new(),
    };
    // Chat s: the shell starts a program in the background, prints its pid and exits.
    let started = start(
        &f,
        "s",
        "$p = Start-Process -FilePath ping.exe -ArgumentList '-n','300','127.0.0.1' -WindowStyle Hidden -PassThru; \
         Write-Output \"child=$($p.Id)\"",
    );
    assert!(
        started["status"].as_str().unwrap().starts_with("exited"),
        "the shell should have exited: {started}"
    );
    let shell_pid = u32::try_from(started["pid"].as_u64().unwrap()).unwrap();
    let child_pid = child_pid(&started);
    let child = vw_procmon::identity(child_pid).expect("the background program runs");
    cleanup.processes.push(child);
    // Chat t: a server shell that keeps running, and a program the person starts by hand in chat s's folder after
    // the shell exited (nothing started it for the chat, whatever its folder says).
    let other = start(&f, "t", "Start-Sleep -Seconds 300");
    let other_shell = u32::try_from(other["pid"].as_u64().unwrap()).unwrap();
    let other_ref = vw_procmon::identity(other_shell).expect("chat t's shell runs");
    cleanup.processes.push(other_ref);
    let unrelated_child = Command::new("ping")
        .args(["-n", "300", "127.0.0.1"])
        .current_dir(&folder_s)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let unrelated = vw_procmon::identity(unrelated_child.id()).unwrap();
    cleanup.children.push(unrelated_child);
    // The list keeps the program under chat s, and only that one.
    let reply = processes_list(shared, tools, "s").unwrap();
    let left =
        listed(&reply, child_pid).unwrap_or_else(|| panic!("the program is not listed: {reply}"));
    assert_eq!(left["status"], LEFT, "{reply}");
    assert_eq!(left["shellPid"], shell_pid, "{reply}");
    assert!(listed(&reply, other_shell).is_none(), "{reply}");
    assert!(listed(&reply, unrelated.pid).is_none(), "{reply}");
    // Another chat's agent cannot stop it, nor the unrelated program: both keep running.
    for pid in [child_pid, unrelated.pid] {
        let refused = process_stop(shared, tools, "t", &json!({"pid": pid}));
        assert!(refused.is_err(), "{pid}: {refused:?}");
    }
    assert!(vw_procmon::is_alive(child));
    // Chat s cannot stop the unrelated program either: it is not in the shell's job.
    let refused = process_stop(shared, tools, "s", &json!({"pid": unrelated.pid}));
    assert!(refused.is_err(), "{refused:?}");
    assert!(vw_procmon::is_alive(unrelated));
    // Its own chat stops it by its pid, and by the pid of the exited shell the agent knew; the job ends, nothing else.
    let stopped = process_stop(shared, tools, "s", &json!({"pid": shell_pid})).unwrap();
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert!(
        !vw_procmon::is_alive(child),
        "the program was stopped: {stopped}"
    );
    assert!(
        vw_procmon::is_alive(other_ref),
        "chat t's shell was not touched"
    );
    assert!(
        vw_procmon::is_alive(unrelated),
        "the unrelated program was not touched"
    );
    // After the last member ended, a Stop signals nothing and the list shows nothing of it.
    let again = process_stop(shared, tools, "s", &json!({"pid": child_pid}));
    assert!(again.is_err(), "{again:?}");
    assert!(vw_procmon::is_alive(unrelated));
    let reply = processes_list(shared, tools, "s").unwrap();
    assert!(listed(&reply, child_pid).is_none(), "{reply}");
    assert!(
        shared.procmon.registry().for_session("s").is_empty(),
        "nothing is left to track once the job is empty"
    );
    // A live shell stops with its whole job, by its chat.
    let stopped = process_stop(shared, tools, "t", &json!({"pid": other_shell})).unwrap();
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert!(!vw_procmon::is_alive(other_ref));
    assert!(vw_procmon::is_alive(unrelated));
    drop(cleanup);
    f.finish().await;
}

/// A quick command can exit before the core has looked its shell up. The program it started in the background is
/// still in the shell's job: it must stay listed under the chat and stoppable by the exited shell's pid.
#[tokio::test]
async fn a_shell_that_exits_before_the_core_looks_it_up_keeps_its_child_listed_and_stoppable() {
    let f = Fixture::with_lease_range(28520, 28539).await;
    f.load("s", &f.root.join("chat-s"), &[], false);
    let shared = &f.core.shared;
    let tools = shared.agent_tools.as_ref().unwrap();
    let mut cleanup = Leftover {
        processes: Vec::new(),
        children: Vec::new(),
    };
    // The core is held after start() until the shell has exited and released its process.
    crate::agent_tools::start::HOLD_AFTER_START.with(|hold| hold.set(true));
    let started = start(
        &f,
        "s",
        "$p = Start-Process -FilePath ping.exe -ArgumentList '-n','300','127.0.0.1' -WindowStyle Hidden -PassThru; \
         Write-Output \"child=$($p.Id)\"",
    );
    crate::agent_tools::start::HOLD_AFTER_START.with(|hold| hold.set(false));
    let shell_pid = u32::try_from(started["pid"].as_u64().unwrap()).unwrap();
    let child_pid = child_pid(&started);
    let child = vw_procmon::identity(child_pid).expect("the background program runs");
    cleanup.processes.push(child);
    assert!(
        vw_procmon::identity(shell_pid).is_none(),
        "the shell should be gone by now: {started}"
    );
    let reply = processes_list(shared, tools, "s").unwrap();
    let left =
        listed(&reply, child_pid).unwrap_or_else(|| panic!("the program is not listed: {reply}"));
    assert_eq!(left["status"], LEFT, "{reply}");
    let stopped = process_stop(shared, tools, "s", &json!({"pid": shell_pid})).unwrap();
    assert_eq!(stopped["stopped"], true, "{stopped}");
    assert!(
        !vw_procmon::is_alive(child),
        "the program was stopped: {stopped}"
    );
    drop(cleanup);
    f.finish().await;
}

/// A restart of a shell that exited after starting the real server in the background ends what the shell left in its
/// job (the same mapping as Stop), through the held handle: the port is free again and the new start can bind it. The
/// shell stays the launch and reservation identity. The shell exits after the start's wait is over; the separate
/// restart lease test covers a scan releasing the original port before restart.
#[tokio::test]
async fn a_restart_of_an_exited_shell_ends_what_it_left_in_its_job() {
    let f = Fixture::with_lease_range(28540, 28559).await;
    f.load("s", &f.root.join("chat-s"), &[], false);
    let shared = &f.core.shared;
    let tools = shared.agent_tools.as_ref().unwrap();
    let mut cleanup = Leftover {
        processes: Vec::new(),
        children: Vec::new(),
    };
    // The shell starts a server that listens on $PORT in a program of its own, prints its pid, waits a little and exits.
    let started = start(
        &f,
        "s",
        "$p = Start-Process -FilePath (Get-Process -Id $PID).Path -ArgumentList '-NoProfile','-NonInteractive','-Command',\
         '$l = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, [int]$env:PORT); $l.Start(); \
         Start-Sleep -Seconds 300' -WindowStyle Hidden -PassThru; Write-Output \"child=$($p.Id)\"; Start-Sleep -Seconds 15",
    );
    let shell_pid = u32::try_from(started["pid"].as_u64().unwrap()).unwrap();
    let port = u16::try_from(started["port"].as_u64().unwrap()).unwrap();
    let shell =
        vw_procmon::identity(shell_pid).expect("the shell still runs after the start's wait");
    cleanup.processes.push(shell);
    let server = vw_procmon::identity(child_pid(&started)).expect("the server program runs");
    cleanup.processes.push(server);
    // Wait for the shell to exit (an identity check, not a scan).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    while vw_procmon::is_alive(shell) {
        assert!(
            std::time::Instant::now() < deadline,
            "the shell did not exit: {started}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok(),
        "the server left running holds the port {port}"
    );
    let listed_before = processes_list(shared, tools, "s").unwrap();
    assert_eq!(
        listed(&listed_before, server.pid).map(|entry| &entry["status"]),
        Some(&json!(LEFT)),
        "the exited shell's server remains listed before restart: {listed_before}"
    );
    let launch = restart_launch(shared, tools, "s", &json!({"pid": shell_pid})).unwrap();
    let (spawned, _received) = tokio::sync::oneshot::channel();
    let reply = process_restart(
        shared,
        tools,
        "s",
        &json!({"pid": shell_pid, "_vwRestart": launch}),
        spawned,
    )
    .unwrap();
    // What the old shell left in its job is gone, and the new start was not refused over the port it held.
    assert!(
        !vw_procmon::is_alive(server),
        "the restart left the old server running: {reply}"
    );
    assert!(reply.get("restartError").is_none(), "{reply}");
    assert_eq!(reply["restartedFrom"], shell_pid, "{reply}");
    // The new shell and its server are the chat's: one Stop of the new shell ends the job.
    let new_shell = u32::try_from(reply["pid"].as_u64().unwrap()).unwrap();
    assert_ne!(new_shell, shell_pid, "{reply}");
    let new_server = reply["firstOutput"].as_array().and_then(|lines| {
        lines.iter().find_map(|line| {
            line.as_str()?
                .strip_prefix("child=")?
                .trim()
                .parse::<u32>()
                .ok()
        })
    });
    if let Some(identity) = new_server.and_then(vw_procmon::identity) {
        cleanup.processes.push(identity);
    }
    let stopped = process_stop(shared, tools, "s", &json!({"pid": new_shell})).unwrap();
    assert_eq!(stopped["stopped"], true, "{stopped}");
    drop(cleanup);
    f.finish().await;
}
