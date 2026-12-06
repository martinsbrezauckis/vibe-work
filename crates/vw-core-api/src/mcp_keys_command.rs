//! Vault-backed command MCP server binding and its person-visible view. The real child starts in `agent_tools`.
use std::sync::Arc;

use vw_keyproxy::McpRefusal;
use vw_keys::McpBinding;
use vw_vault::SecretString;

use crate::connectors_view::{CommandEnvView, ServerKeyView, ServerView};
use crate::core::Shared;

use super::{first_use, gate};

/// The existing grant/regrant dialog for a command binding names the program and variable.
pub(super) fn consent_summary(
    server: &str,
    address: &str,
    variable: &str,
    secret_name: &str,
) -> Option<String> {
    let encoded = address.strip_prefix(crate::command_vault_env::PREFIX)?;
    let entry =
        serde_json::from_str::<crate::command_servers_config::CommandEntry>(encoded).ok()?;
    Some(format!(
        "Let the command MCP server {} receive your saved key {} in environment variable {}. Program: {}. The server program receives the key and may use or leak it; you are trusting that program. Always allow lasts until revoked; Allow until Vibe Work closes asks again at the next start.",
        vw_gate::dialog_quote(server),
        vw_gate::dialog_quote(secret_name),
        vw_gate::dialog_quote(variable),
        vw_gate::dialog_quote(&entry.command)
    ))
}

/// Resolves one vault-backed command at start under the current-record Ask/Always/Never gate.
pub(crate) async fn open_command_binding(
    shared: &Arc<Shared>,
    id: &str,
) -> Result<(McpBinding, SecretString), McpRefusal> {
    let keys = shared.config.keys.as_ref().ok_or(McpRefusal::Locked)?;
    let paused = || crate::agent_access::locked(shared);
    let gate = gate::Gate {
        vault: keys.as_ref(),
        grants: &shared.connectors.mcp_keys,
        paused: &paused,
        id,
    };
    let (binding, value) = gate
        .open(|shown| async move { first_use::ask(shared, &shown).await })
        .await?;
    if crate::command_vault_env::approved_command(&binding).is_none() {
        return Err(McpRefusal::NotAllowed);
    }
    value.register_named(vw_secrets::SecretKind::ConnectorCredential, &binding.server);
    shared.connectors.mcp_keys.count(id);
    Ok((binding, value))
}

/// Shows the approved real command and a hidden vault variable, never the launcher internals or key.
pub(super) fn merge_view(
    shared: &Shared,
    server: &mut ServerView,
    binding: &McpBinding,
    secret_name: &str,
) -> bool {
    let Some(original) = crate::command_vault_env::approved_command(binding) else {
        return false;
    };
    let is_current_bridge = server.command_config.as_ref().is_some_and(|config| {
        config.args.len() == 2 && config.args[0] == "mcp-vault-env" && config.args[1] == binding.id
    });
    if is_current_bridge {
        let mut view = crate::connectors_config::command_view(original);
        view.env.push(CommandEnvView {
            name: binding.header.clone(),
            value: None,
            hidden: true,
        });
        server.command_config = Some(view);
    }
    server.key = Some(ServerKeyView {
        secret_name: Some(secret_name.to_owned()),
        header: Some(format!("Environment: {}", binding.header)),
        grant: shared.connectors.mcp_keys.grant_word(binding).to_owned(),
    });
    "key".clone_into(&mut server.sign_in);
    true
}
