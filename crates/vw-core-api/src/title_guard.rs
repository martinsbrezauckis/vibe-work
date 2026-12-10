//! Chat titles never carry a vault value. Vibe titles a chat from its first message, which can hold a value the
//! person typed there, and shows the first message as the chat's preview until then. Every title and preview that
//! comes from Vibe (forwarded replies, notifications, the core's own reads and listings) passes [`withhold_in`]
//! before the core keeps or forwards it, so the chat list, the open chat's header, the bell and every other notice
//! that names a chat, the search index and the Debug API all get the same withheld text.
//!
//! Depends on: the key service (the vault's values), `secret_scan_cache::withhold_parts` (the rule the session-log
//! scan's findings use: every run of six or more characters that also occurs in a value), and
//! `secret_scan_worker::filter_inputs` (the same values the scan compares: long and strong enough to be told from
//! ordinary words). Called by: `dispatch` (every forwarded reply, and a rename's typed title via `prepare_model_input`), `pump` (every notification, resync reads), the
//! core's own session reads and listings; `core` (the first read at start, and the owned [`watch`] task).
//! Invariants:
//! - A rename's typed text is guarded before it is forwarded; the reply's title is what the client shows.
//! - Values are known once the vault was open in this run, and kept while it is locked (as the Debug API's
//!   registry keeps them, `vw-secrets`), so locking never brings a withheld value back. Before the vault was ever
//!   open in this run nothing can be compared, and titles pass unchanged.
//! - Only text changes: the string `title` and `preview` of any object, and the string `value` of a patch operation
//!   whose `path` ends in `/title` or `/preview`. Ids, structure and every other field stay as Vibe sent them.
//! - Values are never logged, returned or written anywhere.

use std::sync::{Arc, RwLock, Weak};
use vw_platform::sync::RwLockRecover;

use serde_json::Value;
use tokio::sync::broadcast;
use vw_keys::VaultScanSecret;

use crate::core::Shared;
use crate::event::CoreEvent;
use crate::secret_scan_cache::{replace_parts, withhold_parts};

/// The vault values titles are compared with (see the module invariants).
#[derive(Default)]
pub(crate) struct TitleGuard {
    values: RwLock<Vec<VaultScanSecret>>,
}

impl TitleGuard {
    /// Whether text holds a known vault value by the title-withholding rule.
    pub(crate) fn contains(&self, text: &str) -> bool {
        self.withheld(text, false).is_some()
    }
    /// `text` with the parts of a vault value withheld, or `None` when nothing is withheld.
    fn withheld(&self, text: &str, named: bool) -> Option<String> {
        let values = self.values.read_or_recover();
        if values.is_empty() {
            return None;
        }
        let exposed: Vec<&str> = values.iter().map(|v| v.value.expose()).collect();
        let out = if named {
            replace_parts(text, &exposed, |matching| match matching {
                Some(index) => vw_secrets::named_marker(exposed[index]),
                None => "[secret withheld]".to_owned(),
            })
        } else {
            withhold_parts(text, &exposed)
        };
        (out != text).then_some(out)
    }
}

/// `text` with vault-value parts withheld by the same rule as titles (an edit preview's lines use it).
pub(crate) fn withhold_text(shared: &Shared, text: &str) -> String {
    shared
        .titles
        .withheld(text, false)
        .unwrap_or_else(|| text.to_owned())
}

/// Title or preview with the name of the matching secret, when identifiable.
pub(crate) fn withhold_title(shared: &Shared, text: &str) -> String {
    shared
        .titles
        .withheld(text, true)
        .unwrap_or_else(|| text.to_owned())
}

/// The title a rename request carries, guarded before Vibe stores it (a rename's text is the person's own).
pub(crate) fn withhold_rename(shared: &Shared, method: &str, params: &mut Value) {
    if method != "session/rename" {
        return;
    }
    if let Some(Value::String(title)) = params.get_mut("title") {
        *title = withhold_title(shared, title);
    }
}

/// Withholds vault-value parts in every chat title and preview inside `value` (module invariants).
pub(crate) fn withhold_in(shared: &Shared, value: &mut Value) {
    let guard = &shared.titles;
    if guard.values.read_or_recover().is_empty() {
        return;
    }
    walk(guard, value);
}

fn walk(guard: &TitleGuard, value: &mut Value) {
    match value {
        Value::Object(map) => {
            let patches_text = map
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|path| path.ends_with("/title") || path.ends_with("/preview"));
            for (key, item) in map.iter_mut() {
                let text = key == "title" || key == "preview" || (patches_text && key == "value");
                match item {
                    Value::String(found) if text => {
                        if let Some(withheld) = guard.withheld(found, true) {
                            *found = withheld;
                        }
                    }
                    _ => walk(guard, item),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| walk(guard, item)),
        _ => {}
    }
}

/// Reads the vault's values for [`withhold_in`]. A locked or missing vault keeps the values already known.
/// Call from a blocking thread (the vault is read).
fn refresh_now(shared: &Shared) {
    let Some(keys) = &shared.config.keys else {
        return;
    };
    let Ok(secrets) = keys.scan_secrets() else {
        return;
    };
    let (secrets, _) = crate::secret_scan_worker::filter_inputs(secrets);
    let mut values = shared.titles.values.write_or_recover();
    // Values removed from the vault stay: a title that held one is still withheld (nothing is brought back).
    for secret in secrets {
        if !values
            .iter()
            .any(|known| known.value.expose() == secret.value.expose())
        {
            values.push(secret);
        }
    }
}

/// Reads the vault's values now and waits for it (core start, before any chat is listed or loaded).
pub(crate) async fn refresh(shared: &Arc<Shared>) {
    let shared = shared.clone();
    let _ = tokio::task::spawn_blocking(move || refresh_now(&shared)).await;
}

/// The core's owned task: reads the vault's values again whenever the vault opens or locks (`keyStatusChanged`)
/// or its items change (`secretsChanged`), until the core goes away. A missed event (lag) reads them too.
pub(crate) async fn watch(shared: Weak<Shared>, mut events: broadcast::Receiver<CoreEvent>) {
    loop {
        match events.recv().await {
            Ok(CoreEvent::KeyStatusChanged {} | CoreEvent::SecretsChanged {})
            | Err(broadcast::error::RecvError::Lagged(_)) => {}
            Ok(_) => continue,
            Err(broadcast::error::RecvError::Closed) => return,
        }
        let Some(shared) = shared.upgrade() else {
            return;
        };
        refresh(&shared).await;
    }
}

/// A secret result for a Debug API client with every text field that shares a qualifying overlap with a vault value
/// withheld, as titles are. An imported item can carry a value, or a long part of one, as its id or name, and a grant,
/// a use or a store echoes such text back; the rest of the row stays, so the result is still usable. Every variant and
/// every field is named, with no `..`, so a field added later fails to compile here until it is guarded or marked as
/// not text.
pub(crate) fn withhold_listing(shared: &Shared, result: &mut crate::SecretsResult) {
    use crate::SecretsResult;
    let guard = Fields(shared);
    match result {
        SecretsResult::List {
            unlocked: _,
            agent_access_locked: _,
            secrets,
            uses,
            server_grants,
            logins,
            fill_grants,
            project_note,
        } => {
            for secret in secrets {
                guard.secret(secret);
            }
            for used in uses {
                guard.used(used);
            }
            for grant in server_grants {
                guard.server_grant(grant);
            }
            for login in logins {
                guard.login(login);
            }
            for grant in fill_grants {
                guard.fill_grant(grant);
            }
            guard.optional(project_note);
        }
        SecretsResult::LoginStored { login, replaced: _ } => guard.login(login),
        SecretsResult::Stored {
            secret,
            replaced: _,
        } => guard.secret(secret),
        SecretsResult::Done {} => {}
    }
}

/// The text fields of the secret views, one method per view with the whole struct destructured.
struct Fields<'a>(&'a Shared);

impl Fields<'_> {
    fn text(&self, text: &mut String) {
        *text = withhold_text(self.0, text);
    }

    /// An id field: the id of an item the app made, as the whole field, keeps every part of it (it is no value, and an
    /// agent needs the id it was given). Any other text in an id field, an imported item's id included, is guarded as
    /// text.
    fn id(&self, id: &mut String) {
        if !vw_secrets::is_app_id(id) {
            self.text(id);
        }
    }

    /// The kind field takes two fixed words ([`vw_vault::project_secret::KIND_WORDS`]) and is left alone then.
    fn kind(&self, kind: &mut String) {
        if !vw_vault::project_secret::KIND_WORDS.contains(&kind.as_str()) {
            self.text(kind);
        }
    }

    fn optional(&self, text: &mut Option<String>) {
        if let Some(text) = text {
            self.text(text);
        }
    }

    fn permissions(&self, rows: &mut [crate::secrets_view::ProjectPermissionView]) {
        for crate::secrets_view::ProjectPermissionView {
            project,
            permission: _,
        } in rows
        {
            self.text(project);
        }
    }

    fn secret(&self, secret: &mut crate::secrets_view::ProjectSecretView) {
        let crate::secrets_view::ProjectSecretView {
            id,
            name,
            marker,
            kind,
            fields,
            own: _,
            permission: _,
            default_permission: _,
            project_permission: _,
            project_permissions,
            source_origin,
            label,
            updated_ms: _,
        } = secret;
        self.id(id);
        self.text(name);
        self.kind(kind);
        self.optional(marker);
        for text in fields {
            self.text(text);
        }
        self.permissions(project_permissions);
        self.optional(source_origin);
        self.optional(label);
    }

    fn login(&self, login: &mut crate::secrets_view::LoginView) {
        let crate::secrets_view::LoginView {
            id,
            name,
            marker,
            origin,
            username,
            own: _,
            permission: _,
            default_permission: _,
            project_permission: _,
            project_permissions,
        } = login;
        self.id(id);
        for text in [name, origin, username] {
            self.text(text);
        }
        self.optional(marker);
        self.permissions(project_permissions);
    }

    fn server_grant(&self, grant: &mut crate::secrets_view::ServerGrantView) {
        let crate::secrets_view::ServerGrantView {
            id,
            server,
            address,
            header,
            secret_name,
            secret_id,
            grant: state,
            uses: _,
            created_ms: _,
            last_used_ms: _,
        } = grant;
        self.id(secret_id);
        for text in [id, server, address, header, secret_name, state] {
            self.text(text);
        }
    }

    fn fill_grant(&self, grant: &mut crate::secrets_view::FillGrantView) {
        let crate::secrets_view::FillGrantView {
            id,
            login_id,
            login_name,
            origin,
            granted_ms: _,
            uses: _,
            last_used_ms: _,
        } = grant;
        self.id(login_id);
        for text in [id, login_name, origin] {
            self.text(text);
        }
    }

    fn used(&self, used: &mut crate::secrets_view::SecretUseView) {
        let crate::secrets_view::SecretUseView {
            at_ms: _,
            session,
            project,
            program,
            bindings,
            decision,
        } = used;
        for text in [session, project, program, decision] {
            self.text(text);
        }
        for text in bindings {
            self.text(text);
        }
    }
}

#[cfg(test)]
#[path = "title_guard_tests.rs"]
pub(crate) mod rename_tests;

#[cfg(test)]
mod history_tests {
    use super::*;
    #[tokio::test]
    async fn typed_history_never_writes_a_prompt_containing_a_vault_value_or_matching_part() {
        let f = crate::feature_test_core::Fixture::new().await;
        let value = "feAT907$Synthet1c_K3y!long";
        f.core
            .shared
            .titles
            .values
            .write()
            .unwrap()
            .push(VaultScanSecret {
                id: "invented".into(),
                name: "invented".into(),
                login_id: None,
                modified_ms: 0,
                website_password: false,
                value: vw_vault::SecretString::exact(value),
            });
        let path = f.root.join("cli/vibehistory");
        for text in [
            format!("send {value}"),
            "matching Synthet1c_K3y here".to_owned(),
        ] {
            f.core
                .execute(
                    crate::Origin::Ui,
                    crate::Command::PromptHistory {
                        text: Some(text),
                        session_id: Some("chat".into()),
                    },
                )
                .await
                .unwrap();
            assert!(!path.exists());
        }
        f.core
            .execute(
                crate::Origin::Ui,
                crate::Command::PromptHistory {
                    text: Some("ordinary prompt".into()),
                    session_id: Some("chat".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "\"ordinary prompt\"\n"
        );
        f.finish().await;
    }

    /// Coverage: a prompt saved before its value went into the vault is dropped when the history is read.
    #[tokio::test]
    async fn a_vault_value_added_later_is_filtered_when_the_history_is_read() {
        let f = crate::feature_test_core::Fixture::new().await;
        let value = "readTIME42$Synthet1c_V4lue";
        let path = f.root.join("cli/vibehistory");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!("\"older {value} prompt\"\n\"plain prompt\"\n"),
        )
        .unwrap();
        f.core
            .shared
            .titles
            .values
            .write()
            .unwrap()
            .push(VaultScanSecret {
                id: "later".into(),
                name: "later".into(),
                login_id: None,
                modified_ms: 0,
                website_password: false,
                value: vw_vault::SecretString::exact(value),
            });
        let answer = f
            .core
            .execute(
                crate::Origin::Ui,
                serde_json::from_value(serde_json::json!({"type":"promptHistory"})).unwrap(),
            )
            .await
            .unwrap();
        let crate::CommandResult::PromptHistory { entries } = answer else {
            panic!("unexpected answer");
        };
        assert_eq!(entries, ["plain prompt"]);
        f.finish().await;
    }
}
