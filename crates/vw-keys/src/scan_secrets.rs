//! Rust-only scan inputs for all Vault secret fields, including hidden resources and website passwords.
//! Depends on Vault item parsers; the core's background scanner calls this blocking read without prompting, and the
//! key service registers the same values for the Debug API each time it finds the vault open
//! ([`open_and_registered`]).

use vw_vault::SecretString;
use vw_vault::items::{ResourceKind, VaultItem, VaultResource};

use crate::{KeyError, KeyService};

/// A scan input. Values never belong in a command, event or incremental record.
#[derive(Debug)]
pub struct VaultScanSecret {
    /// Stable item and field identifier.
    pub id: String,
    /// Display name, with no value or preview.
    pub name: String,
    /// Login identity for opening the existing password replacement form, never a value.
    pub login_id: Option<String>,
    /// Item modification time, used for the set fingerprint.
    pub modified_ms: i64,
    /// Password matches require manual redaction even in automatic mode.
    pub website_password: bool,
    /// Owned, zeroizing value; consumed by the Rust scanner.
    pub value: SecretString,
}

impl KeyService {
    /// Read every Vault secret field without an unlock prompt. Call on a background thread.
    ///
    /// # Errors
    /// A locked Vault or storage failure. No provider request or key-needed event is raised.
    pub fn scan_secrets(&self) -> Result<Vec<VaultScanSecret>, KeyError> {
        Ok(self
            .vault()
            .list_items_strict()?
            .into_iter()
            .flat_map(inputs)
            .collect())
    }
}

/// `Ok` when the vault is open, after its stored values are registered ([`register_stored`]); otherwise what the
/// Mistral key needs. Every path that opens the vault (start with a kept or remembered key, create, unlock,
/// remembered unlock) ends in the key service's `refresh_key`, which calls this before it reads the key.
pub(crate) fn open_and_registered(vault: &vw_vault::Vault) -> Result<(), vw_keyproxy::KeyNeed> {
    match vault.status() {
        Ok(vw_vault::VaultStatus::Unlocked { .. }) => {}
        Ok(vw_vault::VaultStatus::NoVault) => return Err(vw_keyproxy::KeyNeed::Setup),
        _ => return Err(vw_keyproxy::KeyNeed::Unlock),
    }
    register_stored(vault);
    Ok(())
}

/// Registers every stored secret value of the open `vault` (each field [`KeyService::scan_secrets`] reads: secret
/// and concealed custom fields, website passwords, note text) as a stored vault value, so the Debug API withholds
/// them in every answer from the moment the vault is open (vw-secrets; `docs/public/DEBUG_API.md`: "no route
/// offers ... the values in your Vault"). Called by the key service each time it finds the vault open (start with a
/// kept or remembered key, create, unlock), not only when something lists the vault, so after a restart a chat or
/// terminal that holds a vault value is withheld before any listing. Values only, never logged; a vault that
/// cannot be listed registers what it can (nothing) and logs the failure without detail.
fn register_stored(vault: &vw_vault::Vault) {
    if let Ok(items) = vault.list_items() {
        items.into_iter().for_each(register_item);
    } else {
        tracing::warn!(
            "could not list the vault to register its values for the Debug API's withholding"
        );
    }
}

/// Register the stored fields immediately after a rename or write, using the same display names as startup.
pub(crate) fn register_item(item: VaultItem) {
    drop(inputs(item));
}

fn inputs(mut item: VaultItem) -> Vec<VaultScanSecret> {
    let mut out = Vec::new();
    let resource = VaultResource::from_item(&item);
    let modified_ms = resource.as_ref().map_or(item.updated_ms, |resource| {
        item.updated_ms.max(resource.updated_ms)
    });
    // Where the item came from and who can see it, decided before its password is taken out below.
    let app_made = vw_vault::standing::made_by_app(&item);
    let visible = vw_vault::standing::agent_listed(&item);
    vw_vault::standing::note_app_id(&item);
    let mistral = resource.as_ref().is_some_and(|resource| {
        resource
            .public_fields
            .get("provider")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|provider| provider.eq_ignore_ascii_case("mistral"))
    });
    let mut add = |field: &str, name: &str, password: bool, value: String| {
        if value.is_empty() {
            return;
        }
        let value = SecretString::exact(value);
        let (kind, display_name) = match field {
            "value" if item.id == crate::debug_token::DEBUG_TOKEN_ITEM => {
                (vw_secrets::SecretKind::DebugApiToken, name)
            }
            "apiKey" | "value" if mistral => (vw_secrets::SecretKind::MistralKey, name),
            crate::proxy_credentials::FIELD
                if item.id.starts_with(crate::proxy_credentials::ITEM_PREFIX) =>
            {
                (
                    vw_secrets::SecretKind::VaultValue,
                    crate::proxy_credentials::SECRET_NAME,
                )
            }
            _ => (vw_secrets::SecretKind::VaultValue, item.id.as_str()),
        };
        value.register_source(vw_secrets::Source {
            kind,
            key: display_name,
            app_made: app_made && display_name == item.id,
            visible,
        });
        out.push(VaultScanSecret {
            id: format!("{}:{field}", item.id),
            name: name.to_owned(),
            login_id: password.then(|| item.id.clone()),
            modified_ms,
            website_password: password,
            value,
        });
    };
    if let Some(resource) = resource {
        let login = resource.kind == ResourceKind::Login;
        for (field, value) in resource.secret_fields {
            add(&field, &resource.label, login, value);
        }
        for field in resource
            .custom_fields
            .into_iter()
            .filter(|field| field.concealed)
        {
            add(
                &format!("custom:{}", field.id),
                &resource.label,
                login,
                field.value,
            );
        }
    }
    let login = vw_vault::login::from_item(&item);
    add(
        "password",
        login
            .as_ref()
            .map_or(item.title.as_str(), |login| login.name.as_str()),
        item.kind == "login",
        std::mem::take(&mut item.password),
    );
    if item.kind == "note" {
        add("notes", &item.title, false, std::mem::take(&mut item.notes));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn includes_hidden_provider_mcp_custom_fields_and_plain_passwords() {
        let make = |id: &str, kind: &str, extra: serde_json::Value| -> VaultItem {
            serde_json::from_value(json!({"id": id, "type": kind, "title": id,
                "password": if kind == "login" { "invented-password" } else { "" }, "updated_ms": 7,
                "secretFields": extra, "kind": "developerCredential", "permission": "userOnly",
                "customFields": [{"id":"extra", "label":"Extra", "kind":"text", "value":"invented-custom", "concealed":true}]})).unwrap()
        };
        let provider = inputs(make(
            "provider",
            "resource",
            json!({"apiKey":"invented-provider"}),
        ));
        let mcp = inputs(make("mcp", "resource", json!({"token":"invented-mcp"})));
        let password = inputs(make("site", "login", json!({})));
        let mut note = make("note", "note", json!({}));
        note.notes = "invented-private-note".to_owned();
        assert_eq!(inputs(note).len(), 1);
        assert_eq!(provider.len(), 2);
        assert_eq!(mcp.len(), 2);
        assert_eq!(password.len(), 1);
        assert!(password[0].website_password);
        assert!(provider.iter().all(|secret| !secret.website_password));
        assert_eq!(provider[0].modified_ms, 7);
        assert!(!format!("{provider:?}").contains("invented-provider"));
    }
}
