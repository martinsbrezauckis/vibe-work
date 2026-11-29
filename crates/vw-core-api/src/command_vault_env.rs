//! Person-only binding of one saved vault key to an existing command MCP server. The vault record owns the approved
//! real command; Vibe's config holds only the app launcher, an opaque binding id and the non-secret endpoint path.
use std::path::Path;

use serde_json::json;
use vw_gate::{Confirmation, ConfirmationRequest, Confirmer};
use vw_keys::McpBinding;

use crate::command::Origin;
use crate::command_servers_config::{CommandEntry, command_entry_checked, replace_command_entry};
use crate::connectors_view::{ConnectorsRequest, ConnectorsResult};
use crate::core::Core;
use crate::error::{CoreError, ErrorCode};

/// A vault-only marker, followed by JSON of the exact approved real command. It is never a network address.
pub(crate) const PREFIX: &str = "vw-command-vault-env:";
const MODE: &str = "mcp-vault-env";
const ENDPOINT_VARIABLE: &str = vw_agent_tools::hook::ENV_ENDPOINT_FILE;

pub(crate) fn approved_command(binding: &McpBinding) -> Option<CommandEntry> {
    if binding.bearer {
        return None;
    }
    let encoded = binding.upstream.strip_prefix(PREFIX)?;
    if encoded.len() > 64 * 1024 {
        return None;
    }
    serde_json::from_str(encoded).ok()
}

pub(crate) fn binding_id(entry: &CommandEntry) -> Option<&str> {
    match entry.args.as_slice() {
        [mode, id] if mode == MODE && vw_vault::mcp_binding::is_binding_id(id) => Some(id),
        _ => None,
    }
}

pub(crate) fn bridge_entry(tools: &crate::agent_tools::AgentTools, id: &str) -> CommandEntry {
    CommandEntry {
        command: tools.config.binary.to_string_lossy().into_owned(),
        args: vec![MODE.into(), id.into()],
        cwd: None,
        env: vec![(
            ENDPOINT_VARIABLE.into(),
            tools.config.endpoint_file().to_string_lossy().into_owned(),
        )],
    }
}

fn invalid(reason: &str) -> CoreError {
    CoreError::new(ErrorCode::InvalidParams, reason)
}

fn checked_command(home: &Path, name: &str, variable: &str) -> Result<CommandEntry, CoreError> {
    let original = command_entry_checked(home, name)
        .map_err(|_| invalid("the command server could not be inspected"))?
        .ok_or_else(|| invalid("the command server is missing"))?;
    if binding_id(&original).is_some() {
        return Err(invalid("this command server already uses a vault key"));
    }
    if original
        .env
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case(variable))
    {
        return Err(invalid("that environment variable is already configured"));
    }
    if original
        .env
        .iter()
        .any(|(n, v)| crate::command_secret::looks_like_secret(Some(n), v))
    {
        return Err(invalid(
            "the command already has a secret-looking plain variable; remove it first",
        ));
    }
    Ok(original)
}

fn consent_summary(
    name: &str,
    secret_name: &str,
    variable: &str,
    original: &CommandEntry,
) -> String {
    format!(
        "Let the command MCP server {} receive your saved key {} in environment variable {}.\nProgram: {}\nArguments: {}\nWorking folder: {}\nThe server program receives the key and may use or leak it; you are trusting that program. Vibe Work does not write this key to Vibe's config or its own logs. Always allow lasts until you revoke it; Allow until Vibe Work closes asks again at the next start.",
        vw_gate::dialog_quote(name),
        vw_gate::dialog_quote(secret_name),
        vw_gate::dialog_quote(variable),
        vw_gate::dialog_quote(&original.command),
        if original.args.is_empty() {
            "(none)".into()
        } else {
            original
                .args
                .iter()
                .map(|a| vw_gate::dialog_quote(a))
                .collect::<Vec<_>>()
                .join(", ")
        },
        original
            .cwd
            .as_deref()
            .map_or_else(|| "Vibe's own folder".to_owned(), vw_gate::dialog_quote),
    )
}

fn new_binding(
    name: &str,
    secret_id: &str,
    variable: &str,
    secret_name: String,
    encoded: &str,
    always: bool,
) -> McpBinding {
    McpBinding {
        id: vw_vault::mcp_binding::new_id(),
        server: name.into(),
        upstream: format!("{PREFIX}{encoded}"),
        header: variable.into(),
        bearer: false,
        secret_id: secret_id.into(),
        secret_name,
        always,
        revoked_ms: 0,
        created_ms: crate::fill_grants::now_ms(),
    }
}

impl Core {
    /// Binds an existing plain command to one saved key, with the person's native grant decision.
    pub(crate) async fn bind_command_vault_key(
        &self,
        origin: Origin,
        request: ConnectorsRequest,
    ) -> Result<ConnectorsResult, CoreError> {
        let ConnectorsRequest::BindCommandVaultKey {
            name,
            secret_id,
            variable,
        } = request
        else {
            return Err(invalid("the command key request is invalid"));
        };
        let (name, secret_id, variable) = (name.as_str(), secret_id.as_str(), variable.as_str());
        self.command_server_gate(origin)?;
        if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err(invalid("the server name is invalid"));
        }
        if crate::command_servers::env_name_refusal(variable).is_some() {
            return Err(invalid("the vault variable name is invalid or reserved"));
        }
        let tools = self.shared.agent_tools.as_ref().ok_or_else(|| {
            CoreError::new(
                ErrorCode::Denied,
                "Vibe Work's command launcher is unavailable",
            )
        })?;
        let keys = self
            .shared
            .config
            .keys
            .as_ref()
            .ok_or_else(crate::keys::no_vault)?;
        let home = &self.shared.instructions.own_home;
        let original = checked_command(home, name, variable)?;
        let secret = keys
            .project_secrets()
            .await
            .map_err(|e| crate::keys::key_error(&e))?
            .into_iter()
            .find(|s| s.id == secret_id)
            .ok_or_else(|| invalid("the saved key is missing"))?;
        let encoded = serde_json::to_string(&original)
            .map_err(|_| invalid("the command could not be saved"))?;
        if encoded.len() > 64 * 1024 {
            return Err(invalid("this command is too large to bind to the vault"));
        }
        let summary = consent_summary(name, &secret.name, variable, &original);
        let request = ConfirmationRequest {
            method: crate::mcp_keys::METHOD.into(),
            requester: crate::command::requester(origin),
            summary,
            params: json!({"server":name,"variable":variable,"secret":secret.name}),
            always: Some(crate::mcp_keys::ALWAYS_LABEL.into()),
        };
        let always = match self.shared.confirmer.confirm(&request).await {
            Confirmation::Approved => false,
            Confirmation::ApprovedAlways => true,
            Confirmation::Declined => {
                return Err(CoreError::new(
                    ErrorCode::ConfirmationDeclined,
                    "The key binding was declined",
                ));
            }
        };
        let mutation = self.shared.developer_permissions.mutation_lock().await;
        self.command_server_gate(origin)?;
        let now = command_entry_checked(home, name)
            .map_err(|_| invalid("the command server could not be inspected"))?;
        if now.as_ref() != Some(&original) {
            return Err(invalid(
                "the command changed while you were deciding; review it again",
            ));
        }
        let binding = new_binding(name, secret_id, variable, secret.name, &encoded, always);
        keys.store_mcp_binding(binding.clone())
            .await
            .map_err(|e| crate::keys::key_error(&e))?;
        let bridge = bridge_entry(tools, &binding.id);
        if let Err(error) = replace_command_entry(home, name, &bridge) {
            let _ = keys.remove_mcp_binding(binding.id).await;
            return Err(invalid(&format!(
                "the command server was not rebound: {error}"
            )));
        }
        if !always {
            self.shared.connectors.mcp_keys.give_plain(&binding);
        }
        self.shared.connectors.mark_removed(name, false);
        crate::connectors::refresh_servers_locked(&self.shared).await;
        drop(mutation);
        Ok(ConnectorsResult::View {
            view: self.connectors_view(origin, None).await,
        })
    }
}
