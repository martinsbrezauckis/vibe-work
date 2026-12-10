//! What the secret registry (vw-secrets) must know about a stored item besides its value: whether Vibe Work made
//! the item, and whether the agent can see it in the secret list. The registry cannot find out itself; its markers
//! number only an app-made item the agent can see, and a listing leaves the id of an app-made item alone in its id
//! fields (a piece of a value inside such an id is not withheld there). Names stay guarded: a name is text a person
//! or an agent chose.
//!
//! Depends on: `items`, `login`, `project_secret`, vw-secrets. Called by: `SecretString::register_item` and the
//! vault paths that register a stored value (`project_secret`, `login`, vw-keys).
//! Invariants:
//! - "Made by Vibe Work" is where the item came from: the `createdBy` stamp the app writes when it creates a secret
//!   or login, on top of the id shape it generates. The shape alone proves nothing (an imported item can carry any
//!   id, even its own value). A vault writer that copies both the stamp and the shape is a writer with the user's
//!   whole vault; the stamp is not a signature. The app keeps no persisted record of the ids it minted, so an id
//!   made in an earlier run can only be vouched for this way; it is used for id fields alone, never for names.
//! - "Visible" is exactly what the secret list offers: an agent-visible project secret ([`project_secret::agent_visible`])
//!   or a login ([`login::from_item`]). An item kept for the user only is neither.

use crate::items::{VaultItem, VaultResource};
use crate::login;
use crate::project_secret;

/// The stamp the app writes on the items it creates (`project_secret::resource`, `login::item`).
const CREATED_BY: &str = "vibe-work";

/// True when Vibe Work created `item`: its id has the shape the app generates and the item carries the app's stamp.
#[must_use]
pub fn made_by_app(item: &VaultItem) -> bool {
    if !vw_secrets::is_own_id(&item.id) {
        return false;
    }
    let stamp = |value: Option<&serde_json::Value>| {
        value.and_then(serde_json::Value::as_str) == Some(CREATED_BY)
    };
    stamp(item.extra.get("createdBy"))
        || VaultResource::from_item(item)
            .is_some_and(|resource| stamp(resource.public_fields.get("createdBy")))
}

/// True when the secret list offers `item` to the agent (module invariants).
#[must_use]
pub fn agent_listed(item: &VaultItem) -> bool {
    project_secret::agent_visible(item).is_some() || login::from_item(item).is_some()
}

/// Registers the id of `item` as an id the app made, when it made the item (module docs). The name is not: it is
/// text a person or an agent chose, and a name that holds a long part of another value stays withheld.
pub fn note_app_id(item: &VaultItem) {
    if made_by_app(item) {
        vw_secrets::register_app_id(&item.id);
    }
}

/// The registry's source for the value that `item` holds as `kind`.
#[must_use]
pub fn source_of(kind: vw_secrets::SecretKind, item: &VaultItem) -> vw_secrets::Source<'_> {
    vw_secrets::Source {
        kind,
        key: &item.id,
        app_made: made_by_app(item),
        visible: agent_listed(item),
    }
}
