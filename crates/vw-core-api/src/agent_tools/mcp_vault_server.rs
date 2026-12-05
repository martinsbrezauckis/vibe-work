//! Private stdio bridge for a vault-backed command MCP server. Only the app core reads the key and starts the real
//! child in its own process group (Unix) or non-breakaway kill-on-close Job Object (Windows). The authenticated
//! launcher gets a value-free handshake, then byte streams; child output is scrubbed with the existing stored-secret
//! stream scrubber before it can reach Vibe or a model. Child stderr is discarded. Revocation attempts to stop the
//! server's process group on Unix or containing Job Object on Windows. A detached Unix descendant may retain an
//! inherited key; copies that a server already saved or transmitted before revocation cannot be recalled.
use std::ffi::OsString;
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use vw_agent_tools::credential::Holder;
use vw_agent_tools::wire::{Answer, Request};
use vw_keyproxy::McpRefusal;

use crate::command_servers_config::{CommandEntry, command_entry_checked};
use crate::core::Shared;
use crate::mcp_keys::CommandKeyRun;

fn refusal(reason: McpRefusal) -> &'static str {
    match reason {
        McpRefusal::Locked => "The vault is locked; unlock it in Vibe Work and retry.",
        McpRefusal::AgentAccessLocked => {
            "Agent vault access is paused; turn it on in Vibe Work and retry."
        }
        McpRefusal::NotAllowed => "This server's vault key is not allowed; allow it in Tools.",
        _ => "This server's vault key is unavailable; check it in Tools.",
    }
}

async fn checked(
    shared: &Arc<Shared>,
    id: &str,
) -> Result<(CommandEntry, String, vw_vault::SecretString, CommandKeyRun), String> {
    let tools = shared
        .agent_tools
        .as_ref()
        .ok_or("The app's command bridge is unavailable")?;
    if !shared.developer_permissions.enabled() {
        return Err(format!(
            "{} is off; the command server did not start.",
            vw_vocabulary::texts::DEVELOPER_PERMISSIONS_NAME
        ));
    }
    let keys = shared
        .config
        .keys
        .as_ref()
        .ok_or("The vault is unavailable")?;
    let before = keys
        .mcp_binding(id.into())
        .await
        .map_err(|e| {
            if vw_keys::is_locked(&e) {
                "The vault is locked; unlock it in Vibe Work and retry."
            } else {
                "This server's vault key is unavailable; check it in Tools."
            }
        })?
        .ok_or("This server's vault key binding is missing")?;
    let original = crate::command_vault_env::approved_command(&before)
        .ok_or("This server's vault key binding is invalid")?;
    let bridge = crate::command_vault_env::bridge_entry(tools, id);
    if command_entry_checked(&shared.instructions.own_home, &before.server)
        .ok()
        .flatten()
        .as_ref()
        != Some(&bridge)
    {
        return Err("This command server changed; review its vault binding in Tools.".into());
    }
    // The gate re-reads the current vault record and permission around the value read, and may ask once for a
    // never-revoked Ask binding. A later edit of the config cannot borrow that grant for a different command.
    let mut run = shared
        .connectors
        .mcp_keys
        .command_runs
        .lock()
        .await
        .track(id, &before.secret_id);
    let (after, key) = tokio::select! {
        biased;
        () = run.revoked() => return Err(refusal(McpRefusal::NotAllowed).to_owned()),
        result = crate::mcp_keys::open_command_binding(shared, id) => {
            result.map_err(|error| refusal(error).to_owned())?
        }
    };
    if key.expose().is_empty() {
        return Err("This server's vault key is empty; choose another key in Tools.".into());
    }
    if !shared.developer_permissions.enabled()
        || after.id != before.id
        || after.server != before.server
        || after.upstream != before.upstream
        || after.header != before.header
        || after.secret_id != before.secret_id
        || command_entry_checked(&shared.instructions.own_home, &after.server)
            .ok()
            .flatten()
            .as_ref()
            != Some(&bridge)
    {
        return Err(
            "This command server changed while its key was checked; retry from Tools.".into(),
        );
    }
    Ok((original, after.header, key, run))
}

struct SpawnedServer {
    child: tokio::process::Child,
    #[cfg(unix)]
    pgid: Option<u32>,
    #[cfg(unix)]
    leader: Option<vw_procmon::ProcessRef>,
    #[cfg(windows)]
    job: Option<vw_platform::kill_job::ProcessJob>,
    armed: bool,
}

impl Drop for SpawnedServer {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            vw_procmon::kill_group_now(pgid);
        }
        let _ = self.child.start_kill();
        #[cfg(windows)]
        drop(self.job.take());
    }
}

fn spawn_server(
    shared: &Shared,
    entry: &CommandEntry,
    variable: &str,
    key: &vw_vault::SecretString,
) -> Result<SpawnedServer, String> {
    let tools = shared
        .agent_tools
        .as_ref()
        .ok_or("The app's command bridge is unavailable")?;
    let mut command = vw_platform::process_command::hidden_tokio(&entry.command);
    command
        .args(&entry.args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(cwd) = &entry.cwd {
        command.current_dir(cwd);
    }
    let mut env: Vec<(OsString, OsString)> = tools.config.process_env.clone();
    vw_supervisor::isolate_credentials(&mut env);
    for (name, value) in &entry.env {
        env.retain(|(saved, _)| !saved.to_string_lossy().eq_ignore_ascii_case(name));
        env.push((name.into(), value.into()));
    }
    env.retain(|(saved, _)| !saved.to_string_lossy().eq_ignore_ascii_case(variable));
    env.push((variable.into(), key.expose().into()));
    command.envs(env);
    #[cfg(unix)]
    {
        command.process_group(0);
        let child = command
            .spawn()
            .map_err(|_| "The command server could not start".to_owned())?;
        let pgid = child.id();
        let leader = pgid.and_then(vw_procmon::identity);
        Ok(SpawnedServer {
            child,
            pgid,
            leader,
            armed: true,
        })
    }
    #[cfg(windows)]
    {
        let (child, job) = vw_platform::kill_job::spawn_tokio_in_job(&mut command)
            .map_err(|_| "The command server could not start".to_owned())?;
        Ok(SpawnedServer {
            child,
            job: Some(job),
            armed: true,
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let child = command
            .spawn()
            .map_err(|_| "The command server could not start".to_owned())?;
        Ok(SpawnedServer { child, armed: true })
    }
}

async fn reap_child(child: &mut tokio::process::Child) -> bool {
    if let Ok(Some(_)) = child.try_wait() {
        true
    } else {
        let _ = child.start_kill();
        tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_ok_and(|res| res.is_ok())
    }
}

async fn stop_server(mut server: SpawnedServer, run: &CommandKeyRun) {
    #[cfg(unix)]
    {
        let group_outcome = if let Some(pgid) = server.pgid {
            let leader = server.leader;
            let config = vw_procmon::StopConfig {
                term_grace: Duration::from_millis(500),
                kill_grace: Duration::from_secs(2),
                poll: Duration::from_millis(25),
            };
            tokio::task::spawn_blocking(move || vw_procmon::stop_group(pgid, leader, &config))
                .await
                .map_err(|error| error.to_string())
                .and_then(|res| res.map_err(|error| error.to_string()))
        } else {
            Err("missing process group id".to_owned())
        };
        let child_reaped = reap_child(&mut server.child).await;
        server.armed = false;
        match group_outcome {
            Ok(outcome) if outcome.left_group => {
                tracing::warn!("command MCP server may have an escaped descendant");
                run.left_group();
            }
            Ok(outcome) if outcome.gone && child_reaped => run.group_ended(),
            Ok(_) => {
                tracing::warn!("command MCP server process group did not empty before timeout");
            }
            Err(error) => {
                tracing::warn!(%error, "command MCP server process group stop failed");
            }
        }
    }
    #[cfg(windows)]
    {
        let job_empty = if let Some(job) = server.job.take() {
            tokio::task::spawn_blocking(move || job.terminate_and_wait(Duration::from_secs(2)))
                .await
                .map_err(|error| error.to_string())
                .and_then(|res| res.map_err(|error| error.to_string()))
        } else {
            Err("missing job object".to_owned())
        };
        let child_reaped = reap_child(&mut server.child).await;
        server.armed = false;
        match job_empty {
            Ok(true) if child_reaped => run.contained(),
            Ok(_) => {
                tracing::warn!("command MCP server job object did not empty before timeout");
            }
            Err(error) => {
                tracing::warn!(%error, "command MCP server job object stop failed");
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let child_reaped = reap_child(&mut server.child).await;
        server.armed = false;
        if !child_reaped {
            tracing::warn!("command MCP server exit could not be confirmed");
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod stop_receipt_tests {
    use super::{SpawnedServer, stop_server};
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
        assert_eq!(run.recorded_state(), Some(CommandStopOutcome::GroupEnded));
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
}

async fn answer(write: &mut OwnedWriteHalf, result: Answer) {
    if let Ok(mut line) = serde_json::to_vec(&result) {
        line.push(b'\n');
        let _ = write.write_all(&line).await;
    }
}

/// Handles the special authenticated request on the agent-tools listener, then bridges raw stdio until either side
/// closes. Refusals and handshake contain no key or child output.
pub(super) async fn serve(
    reader: BufReader<OwnedReadHalf>,
    mut write: OwnedWriteHalf,
    weak: Weak<Shared>,
    request: Request,
) {
    let Some(shared) = weak.upgrade() else {
        answer(&mut write, Answer::Error("Vibe Work is closing".into())).await;
        return;
    };
    let Some(tools) = shared.agent_tools.as_ref() else {
        answer(
            &mut write,
            Answer::Error("The app's command bridge is unavailable".into()),
        )
        .await;
        return;
    };
    if tools.table.holder(&request.credential) != Some(Holder::Hook) {
        answer(
            &mut write,
            Answer::Error("The app's command bridge is not authorized".into()),
        )
        .await;
        return;
    }
    let Some(id) = request
        .args
        .get("bindingId")
        .and_then(serde_json::Value::as_str)
        .filter(|id| vw_vault::mcp_binding::is_binding_id(id))
    else {
        answer(
            &mut write,
            Answer::Error("The command binding id is invalid".into()),
        )
        .await;
        return;
    };
    let (entry, variable, key, mut run) = match checked(&shared, id).await {
        Ok(value) => value,
        Err(reason) => {
            answer(&mut write, Answer::Error(reason)).await;
            return;
        }
    };
    let scrub =
        vw_secrets::StreamScrub::with_value(vw_secrets::SecretKind::VaultValue, key.expose());
    let spawned = {
        // After the key read, serialize spawn with the durable revoke or Remove. A lease
        // cancelled while waiting on that lock must never start with its earlier key.
        let _admission = shared.connectors.mcp_keys.command_runs.lock().await;
        if run.is_revoked() {
            Err(refusal(McpRefusal::NotAllowed).to_owned())
        } else {
            spawn_server(&shared, &entry, &variable, &key).inspect(|_| run.started())
        }
    };
    drop(key);
    let mut server = match spawned {
        Ok(server) => server,
        Err(reason) => {
            answer(&mut write, Answer::Error(reason)).await;
            return;
        }
    };
    let stdin = server.child.stdin.take();
    let stdout = server.child.stdout.take();
    let mut bridge_fut = std::pin::pin!(bridge(reader, write, stdin, stdout, scrub));
    // Keep the child's stdin/stdout alive until stop_server runs its group scan and stop,
    // so dropping stdin cannot make the server exit and reparent descendants before inspection.
    tokio::select! {
        biased;
        () = run.revoked() => {}
        () = &mut bridge_fut => {}
    }
    stop_server(server, &run).await;
}

/// Keep both stream directions in this task, so revocation can end all forwarding before reap.
async fn bridge(
    mut reader: BufReader<OwnedReadHalf>,
    mut write: OwnedWriteHalf,
    stdin: Option<tokio::process::ChildStdin>,
    stdout: Option<tokio::process::ChildStdout>,
    mut scrub: vw_secrets::StreamScrub,
) {
    let Some(mut stdin) = stdin else {
        return;
    };
    let Some(mut stdout) = stdout else {
        return;
    };
    answer(&mut write, Answer::Ok(json!({"stream":true}))).await;
    let mut input = Box::pin(async move {
        let _ = tokio::io::copy(&mut reader, &mut stdin).await;
        let _ = stdin.shutdown().await;
    });
    let mut output = Box::pin(async move {
        let mut buffer = [0_u8; 8192];
        loop {
            match stdout.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let clean = scrub.push(&buffer[..n]);
                    if write.write_all(&clean).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = write.write_all(&scrub.finish()).await;
        let _ = write.shutdown().await;
    });
    tokio::select! {
        () = &mut output => {}
        () = &mut input => {
            let _ = tokio::time::timeout(Duration::from_secs(3), &mut output).await;
        }
    }
}
