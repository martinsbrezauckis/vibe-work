//! Saves the model used by future sessions in Vibe Work's own `VIBE_HOME/config.toml`.
//!
//! The pinned Vibe has no session-independent config write RPC: `config/write` and
//! `config/model/write` require an attached session and also update its pin. The
//! lobby can read config, so this module admits an offered alias through the
//! gated lobby read, then edits only the durable `active_model` key. Existing
//! session channels and their config snapshots are never touched.
//!
//! Depends on: the core gate, `toml_edit`, and the private atomic file writer.
//! Called by: `dispatch` for `setDefaultModel`.

use std::{path::Path, sync::Arc};

use serde_json::{Value, json};
use toml_edit::{DocumentMut, Item, Value as TomlValue};

use crate::core::Shared;
use crate::error::{CoreError, ErrorCode};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// The most an external start waits for the model list while the saved default is unconfirmed.
const CATALOG_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

fn refused(message: &'static str) -> CoreError {
    CoreError::new(ErrorCode::InvalidParams, message)
}

fn failed(message: &'static str) -> CoreError {
    CoreError::new(ErrorCode::Internal, message)
}

fn offered(config: &Value, alias: &str) -> bool {
    config
        .pointer("/config/models")
        .and_then(Value::as_array)
        .is_some_and(|models| {
            models
                .iter()
                .any(|model| model.get("alias").and_then(Value::as_str) == Some(alias))
        })
}

pub(crate) fn read(path: &Path) -> Result<String, CoreError> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|_| failed("Vibe Work's model config could not be read"))?;
    if metadata.len() > MAX_CONFIG_BYTES || !metadata.file_type().is_file() {
        return Err(failed("Vibe Work's model config cannot be edited safely"));
    }
    std::fs::read_to_string(path).map_err(|_| failed("Vibe Work's model config could not be read"))
}

fn editable(path: &Path) -> Result<(String, DocumentMut), CoreError> {
    let before = read(path)?;
    let config: DocumentMut = before
        .parse()
        .map_err(|_| failed("Vibe Work's model config is not valid TOML"))?;
    if config.contains_key("active_model")
        && config.get("active_model").and_then(Item::as_str).is_none()
    {
        return Err(failed("Vibe Work's model config cannot be edited safely"));
    }
    Ok((before, config))
}

/// The alias saved as `active_model` in Vibe Work's own Vibe home config, when it can be read safely.
pub(crate) fn saved_alias(shared: &Shared) -> Option<String> {
    let path = shared.instructions.own_home.join("config.toml");
    editable(&path)
        .ok()
        .and_then(|(_, document)| document.get("active_model")?.as_str().map(str::to_owned))
        .filter(|alias| !alias.is_empty() && alias.len() <= 128)
}

/// Keeps the saved new-chat choice visible when Vibe reports a routed or transient unpinned view.
/// A listed alias is not enough to prove a new session will use it while Vibe reports no pin.
pub(crate) fn mark_saved_default(shared: &Shared, reply: &mut Value) {
    let config = &reply["config"];
    if config["activeModelPinned"] == true {
        return;
    }
    let Some(alias) = saved_alias(shared) else {
        return;
    };
    reply["savedDefaultAlias"] = json!(alias.clone());
    reply["savedDefaultUnresolved"] = json!({"alias":alias});
}

/// An unnamed external start cannot create a pending chat on Vibe's fallback.
/// The window creates first and applies its held pick before Send, so its existing guard stays in the composer.
pub(crate) async fn admit_start(shared: &Shared, params: &Value) -> Result<(), CoreError> {
    if saved_alias(shared).is_none() {
        return Ok(());
    }
    let mut probe = json!({});
    if let Some(cwd) = params.pointer("/agentConfig/cwd").and_then(Value::as_str) {
        probe["cwd"] = json!(cwd);
    }
    let mut reply = shared
        .gate
        .call("config/read", probe.clone(), None)
        .await
        .map_err(|error| crate::config_validation::from_gate(shared, "config/read", &error))?;
    mark_saved_default(shared, &mut reply.result);
    if reply.result.get("savedDefaultUnresolved").is_none() {
        return Ok(());
    }
    probe["refreshModelCatalog"] = json!(true);
    // An unreachable model list can keep this read for many seconds. The start stops waiting for it and refuses:
    // Vibe's own fetch goes on and, once it brings the list, the next start finds it.
    if let Ok(read) =
        tokio::time::timeout(CATALOG_WAIT, shared.gate.call("config/read", probe, None)).await
    {
        let mut reply = read
            .map_err(|error| crate::config_validation::from_gate(shared, "config/read", &error))?;
        mark_saved_default(shared, &mut reply.result);
        if reply.result.get("savedDefaultUnresolved").is_none() {
            return Ok(());
        }
    }
    Err(CoreError::new(ErrorCode::InvalidParams,
        "Vibe Work could not confirm your saved default model yet. Choose a model for this chat, or restart Vibe Work. Your message is still here.")
        .with_method("session/start"))
}

fn write(path: &Path, alias: &str) -> Result<(), CoreError> {
    for _ in 0..2 {
        let (before, mut config) = editable(path)?;
        if config
            .get("active_model")
            .and_then(Item::as_str)
            .is_some_and(|current| current == alias)
        {
            return Ok(());
        }
        let decor = config
            .get("active_model")
            .and_then(Item::as_value)
            .map(|old| old.decor().clone());
        let mut selected = TomlValue::from(alias);
        if let Some(decor) = decor {
            *selected.decor_mut() = decor;
        }
        config["active_model"] = Item::Value(selected);
        let after = config.to_string();
        if after.parse::<toml::Table>().is_err() {
            return Err(failed("Vibe Work's model config cannot be edited safely"));
        }
        if read(path)? != before {
            continue;
        }
        vw_platform::replace_private(path, after.as_bytes())
            .map_err(|_| failed("Vibe Work's model config could not be saved"))?;
        return Ok(());
    }
    Err(CoreError::new(
        ErrorCode::Stale,
        "Vibe Work's model config changed while saving; try again",
    ))
}

/// Checks the lobby's current model list, then saves the new-session model.
///
/// # Errors
/// A rejected or unavailable lobby read, an unoffered alias, or a config file
/// that cannot be safely read and atomically replaced.
pub(crate) async fn set(shared: &Arc<Shared>, alias: &str) -> Result<(), CoreError> {
    if alias.is_empty() || alias.len() > 128 {
        return Err(refused("Choose a model offered by Vibe"));
    }
    let path = shared.instructions.own_home.join("config.toml");
    editable(&path)?;
    let reply = shared
        .gate
        .call("config/read", json!({}), None)
        .await
        .map_err(|error| crate::config_validation::from_gate(shared, "config/read", &error))?;
    if !offered(&reply.result, alias) {
        return Err(refused("Choose a model offered by Vibe"));
    }
    let _settings = shared.vibe_rules_lock.lock().await;
    let before = crate::ask::tool_calls::settings_before_write(shared);
    write(&path, alias)?;
    crate::ask::tool_calls::settings_after_write(shared, before).await;
    Ok(())
}
