//! Private stdio bridge for a vault-backed command MCP server. Only the app core reads the key and starts the real
//! child. The authenticated launcher gets a value-free handshake, then byte streams; child output is scrubbed with
//! the existing stored-secret stream scrubber before it can reach Vibe or a model. Child stderr is discarded.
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
) -> Result<(CommandEntry, String, vw_vault::SecretString), String> {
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
    let (after, key) = crate::mcp_keys::open_command_binding(shared, id)
        .await
        .map_err(|e| refusal(e).to_owned())?;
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
    Ok((original, after.header, key))
}

fn child_command(
    shared: &Shared,
    entry: &CommandEntry,
    variable: &str,
    key: &vw_vault::SecretString,
) -> Result<tokio::process::Child, String> {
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
    command.process_group(0);
    #[cfg(windows)]
    vw_platform::process_command::set_creation_flags(command.as_std_mut(), 0x0000_0200);
    command
        .spawn()
        .map_err(|_| "The command server could not start".into())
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
    mut reader: BufReader<OwnedReadHalf>,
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
    let (entry, variable, key) = match checked(&shared, id).await {
        Ok(value) => value,
        Err(reason) => {
            answer(&mut write, Answer::Error(reason)).await;
            return;
        }
    };
    let mut scrub =
        vw_secrets::StreamScrub::with_value(vw_secrets::SecretKind::VaultValue, key.expose());
    let mut child = match child_command(&shared, &entry, &variable, &key) {
        Ok(child) => child,
        Err(reason) => {
            answer(&mut write, Answer::Error(reason)).await;
            return;
        }
    };
    drop(key);
    let Some(mut stdin) = child.stdin.take() else {
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        return;
    };
    answer(&mut write, Answer::Ok(json!({"stream":true}))).await;
    let mut input = tokio::spawn(async move {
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
        () = &mut output => input.abort(),
        _ = &mut input => {
            let _ = tokio::time::timeout(Duration::from_secs(3), &mut output).await;
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}
