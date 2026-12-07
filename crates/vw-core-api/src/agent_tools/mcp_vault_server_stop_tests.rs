//! Stop receipts of the vault-backed command MCP server bridge, run against real Linux child processes: a
//! reparented or double-forked key helper keeps the stop unconfirmed, a subreaper leader stops it, and a failed
//! orderly stop never signals a reused group id.
//! Depends on: `mcp_vault_server` (`SpawnedServer`, `bridge`, `stop_server` through `super`), `mcp_keys` run
//! records, `vw_procmon` identities, and `python3` on the PATH to build the helper process trees.
//! Called by: the core unit suite, as the `stop_receipt_tests` child module of `mcp_vault_server` (Linux only).
use super::{SpawnedServer, bridge, stop_server};
use crate::mcp_keys::{CommandKeyRuns, CommandStopOutcome};
use sha2::Digest as _;
use std::process::Stdio;
use std::time::Duration;

struct HelperGuard(vw_procmon::ProcessRef);

impl Drop for HelperGuard {
    fn drop(&mut self) {
        if vw_procmon::identity(self.0.pid) == Some(self.0) {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &self.0.pid.to_string()])
                .status();
        }
    }
}

#[tokio::test]
async fn live_server_with_reparented_key_helper_does_not_prove_containment() {
    let run_dir = tempfile::tempdir().unwrap();
    let marker = run_dir.path().join("helper.pid");
    let script = "import hashlib,os,time\nchild=os.fork()\nif child==0:\n grandchild=os.fork()\n if grandchild==0:\n  os.setsid()\n  with open(os.environ['HELPER_PID'], 'w') as f: f.write(str(os.getpid())+' '+hashlib.sha256(os.environ['INHERITED_KEY'].encode()).hexdigest())\n  time.sleep(60)\n  os._exit(0)\n os._exit(0)\nos.waitpid(child,0)\ntime.sleep(60)\n";
    let mut command = tokio::process::Command::new("python3");
    command
        .arg("-c")
        .arg(script)
        .env("HELPER_PID", &marker)
        .env("INHERITED_KEY", "fake-key")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let child = command.spawn().unwrap();
    let pgid = child.id().unwrap();
    let leader = vw_procmon::identity(pgid).unwrap();
    let (helper_pid, helper_digest) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(value) = std::fs::read_to_string(&marker)
                && let Some((pid, digest)) = value.split_once(' ')
            {
                break (pid.parse::<u32>().unwrap(), digest.to_owned());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("helper did not detach");
    let helper = vw_procmon::identity(helper_pid).unwrap();
    let _guard = HelperGuard(helper);
    assert_eq!(
        helper_digest,
        format!("{:x}", sha2::Sha256::digest(b"fake-key")),
        "detached helper did not inherit the key"
    );
    let snapshot = vw_procmon::snapshot().unwrap();
    let helper_info = snapshot.processes.get(&helper_pid).unwrap();
    assert_ne!(helper_info.ppid, Some(pgid), "helper is not reparented");
    assert_ne!(helper_info.pgid, Some(pgid), "helper is not detached");
    assert!(
        vw_procmon::is_alive(leader),
        "server must be alive at first scan"
    );

    let mut runs = CommandKeyRuns::default();
    let run = runs.track("binding", "secret");
    run.started();
    let server = SpawnedServer {
        child,
        pgid: Some(pgid),
        leader: Some(leader),
        subreaper: false,
        armed: true,
    };
    stop_server(server, &run).await;
    let helper_alive = vw_procmon::is_alive(helper);
    eprintln!(
        "GROUP_RECEIPT server_reaped=true helper_reparented=true helper_alive={helper_alive} receipt={:?}",
        run.recorded_state()
    );
    assert!(
        helper_alive,
        "the detached helper should survive group stop"
    );
    // The leader is not a subreaper: the re-parented helper is out of sight and the group stop cannot prove
    // it stopped, so the person must still see the warning.
    assert!(matches!(
        run.recorded_state(),
        Some(CommandStopOutcome::Unconfirmed(_))
    ));
}

/// Runs `script` as a stdio server behind the real `bridge`, lets the client side end first (the idle
/// client closing its connection), and returns the server and the stdin the bridge handed back.
#[allow(clippy::unwrap_used, clippy::expect_used)]
async fn server_after_client_eof(
    script: &str,
    helper_pid: Option<&std::path::Path>,
    subreaper: bool,
) -> (SpawnedServer, Option<tokio::process::ChildStdin>) {
    let mut command = tokio::process::Command::new("python3");
    command
        .arg("-c")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("INHERITED_KEY", "fake-key")
        .process_group(0);
    if let Some(path) = helper_pid {
        command.env("HELPER_PID", path);
    }
    if subreaper {
        assert!(vw_platform::process_command::set_child_subreaper_on_exec(
            &mut command
        ));
    }
    let mut child = command.spawn().unwrap();
    let pgid = child.id().unwrap();
    let leader = vw_procmon::identity(pgid).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (accepted, _) = listener.accept().await.unwrap();
    let (read, write) = accepted.into_split();
    tokio::io::AsyncWriteExt::shutdown(&mut client)
        .await
        .unwrap();
    let held = tokio::time::timeout(
        Duration::from_secs(5),
        bridge(
            tokio::io::BufReader::new(read),
            write,
            child.stdin.take(),
            child.stdout.take(),
            vw_secrets::StreamScrub::with_value(vw_secrets::SecretKind::VaultValue, "fake-key"),
        ),
    )
    .await
    .expect("bridge did not end after client EOF");
    let server = SpawnedServer {
        child,
        pgid: Some(pgid),
        leader: Some(leader),
        subreaper,
        armed: true,
    };
    (server, held)
}

#[tokio::test]
async fn server_that_exits_on_client_eof_is_a_confirmed_stop() {
    let (server, held) =
        server_after_client_eof("import sys\nsys.stdin.read()\n", None, true).await;
    let leader = server.leader.unwrap();
    assert!(
        held.is_some(),
        "the bridge must keep the server's stdin open"
    );
    assert!(
        vw_procmon::is_alive(leader),
        "the server must still run when the group is scanned"
    );
    let mut runs = CommandKeyRuns::default();
    let run = runs.track("eof-clean", "secret");
    run.started();
    stop_server(server, &run).await;
    drop(held);
    assert_eq!(run.recorded_state(), Some(CommandStopOutcome::GroupEnded));
}

#[tokio::test]
async fn descendant_that_left_the_group_keeps_the_warning_after_client_eof() {
    let run_dir = tempfile::tempdir().unwrap();
    let marker = run_dir.path().join("helper.pid");
    let script = "import os,sys,time\nif os.fork()==0:\n os.setsid()\n open(os.environ['HELPER_PID'],'w').write(str(os.getpid()))\n time.sleep(60)\n os._exit(0)\nsys.stdin.read()\n";
    let (server, held) = server_after_client_eof(script, Some(&marker), false).await;
    let helper_pid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(value) = std::fs::read_to_string(&marker)
                && let Ok(pid) = value.parse::<u32>()
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("helper did not detach");
    let _guard = HelperGuard(vw_procmon::identity(helper_pid).unwrap());
    let mut runs = CommandKeyRuns::default();
    let run = runs.track("eof-escaped", "secret");
    run.started();
    stop_server(server, &run).await;
    drop(held);
    assert!(matches!(
        run.recorded_state(),
        Some(CommandStopOutcome::Unconfirmed(_))
    ));
}

const DOUBLE_FORK: &str = "import hashlib,os,sys,time\nif os.fork()==0:\n if os.fork()==0:\n  os.setsid()\n  open(os.environ['HELPER_PID'],'w').write(str(os.getpid()))\n  time.sleep(60)\n  os._exit(0)\n os._exit(0)\nos.wait()\n";

#[allow(clippy::unwrap_used, clippy::expect_used)]
async fn helper_marker(marker: &std::path::Path) -> vw_procmon::ProcessRef {
    let pid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(value) = std::fs::read_to_string(marker)
                && let Ok(pid) = value.parse::<u32>()
            {
                break pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("helper did not detach");
    vw_procmon::identity(pid).unwrap()
}

/// The hole: a key-bearing helper double-forks out of the group and is re-parented while the
/// server waits on stdin. The client closes, the key is removed. Without a subreaper (macOS) this must
/// still end as a warning, never as a silent success.
#[tokio::test]
async fn double_forked_helper_after_client_eof_without_subreaper_keeps_the_warning() {
    let run_dir = tempfile::tempdir().unwrap();
    let marker = run_dir.path().join("helper.pid");
    let script = format!("{DOUBLE_FORK}sys.stdin.read()\n");
    let (server, held) = server_after_client_eof(&script, Some(&marker), false).await;
    let helper = helper_marker(&marker).await;
    let _guard = HelperGuard(helper);
    let mut runs = CommandKeyRuns::default();
    let run = runs.track("eof-double-fork-plain", "secret");
    run.started();
    stop_server(server, &run).await;
    drop(held);
    assert!(
        vw_procmon::is_alive(helper),
        "a plain group stop cannot reach the re-parented helper"
    );
    assert!(matches!(
        run.recorded_state(),
        Some(CommandStopOutcome::Unconfirmed(_))
    ));
}

/// Linux: the leader is a child subreaper, so the same helper is re-parented to it, is seen and stopped,
/// and the stop is confirmed exactly.
#[tokio::test]
async fn double_forked_helper_after_client_eof_is_stopped_under_a_subreaper() {
    let run_dir = tempfile::tempdir().unwrap();
    let marker = run_dir.path().join("helper.pid");
    let script = format!("{DOUBLE_FORK}sys.stdin.read()\n");
    let (server, held) = server_after_client_eof(&script, Some(&marker), true).await;
    let helper = helper_marker(&marker).await;
    let _guard = HelperGuard(helper);
    let mut runs = CommandKeyRuns::default();
    let run = runs.track("eof-double-fork-subreaper", "secret");
    run.started();
    stop_server(server, &run).await;
    drop(held);
    assert!(
        !vw_procmon::is_alive(helper),
        "the re-parented helper must be stopped with the server"
    );
    assert_eq!(run.recorded_state(), Some(CommandStopOutcome::GroupEnded));
}

/// Linux, real residual escape: the subreaper leader exits on its own before the stop, so its orphan goes to
/// init and nothing can prove it stopped. The warning stays.
#[tokio::test]
async fn helper_orphaned_after_the_subreaper_leader_exited_keeps_the_warning() {
    let run_dir = tempfile::tempdir().unwrap();
    let marker = run_dir.path().join("helper.pid");
    let (server, held) = server_after_client_eof(DOUBLE_FORK, Some(&marker), true).await;
    let helper = helper_marker(&marker).await;
    let _guard = HelperGuard(helper);
    let leader = server.leader.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while vw_procmon::is_alive(leader) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("leader did not exit");
    let mut runs = CommandKeyRuns::default();
    let run = runs.track("eof-leader-gone", "secret");
    run.started();
    stop_server(server, &run).await;
    drop(held);
    assert!(vw_procmon::is_alive(helper));
    assert!(matches!(
        run.recorded_state(),
        Some(CommandStopOutcome::Unconfirmed(_))
    ));
}

/// A failed orderly stop must never end with a numeric group signal: the leader is reaped by then, so the
/// group id is no longer backed by any recorded identity and could belong to an unrelated group by now.
/// The held child handle is killed; a key-bearing group member that is still running keeps the receipt
/// unconfirmed (the warning), it is never signalled by group id.
#[tokio::test]
async fn failed_orderly_stop_never_signals_the_group_id_after_the_leader_is_reaped() {
    let run_dir = tempfile::tempdir().unwrap();
    let marker = run_dir.path().join("member.pid");
    let script = "import os,sys,time\nif os.fork()==0:\n open(os.environ['HELPER_PID'],'w').write(str(os.getpid()))\n time.sleep(60)\n os._exit(0)\nsys.stdin.read()\n";
    let (server, held) = server_after_client_eof(script, Some(&marker), true).await;
    let member = helper_marker(&marker).await;
    let _guard = HelperGuard(member);
    *super::test_hooks::FORCED_ERROR_PGID
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = server.pgid;
    let mut runs = CommandKeyRuns::default();
    let run = runs.track("stop-error", "secret");
    run.started();
    let leader = server.leader.unwrap();
    stop_server(server, &run).await;
    *super::test_hooks::FORCED_ERROR_PGID
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    drop(held);
    // A group signal would take effect asynchronously: give it time to show before asserting.
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(
        !vw_procmon::is_alive(leader),
        "the held child handle is still killed"
    );
    assert!(
        vw_procmon::is_alive(member),
        "no numeric group signal after the leader was reaped"
    );
    assert!(!matches!(
        run.recorded_state(),
        Some(CommandStopOutcome::GroupEnded)
    ));
}

#[tokio::test]
async fn missing_group_identity_keeps_stop_unconfirmed() {
    let child = tokio::process::Command::new("sleep")
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut runs = CommandKeyRuns::default();
    let run = runs.track("missing-group", "secret");
    run.started();
    stop_server(
        SpawnedServer {
            child,
            pgid: None,
            leader: None,
            subreaper: false,
            armed: true,
        },
        &run,
    )
    .await;
    assert!(matches!(
        run.recorded_state(),
        Some(CommandStopOutcome::Unconfirmed(_))
    ));
}
