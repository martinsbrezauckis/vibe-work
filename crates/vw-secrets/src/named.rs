//! Value-free markers for the Debug API. A marker names the kind and an opaque, stable entry number, or one of the
//! app's fixed credential names; it never carries text a user or an agent chose. The owner's agent maps the number
//! to a name through the secret listing, which shows [`numbered_marker`] for each entry. Which holder of a shared
//! value names it is decided by [`description`] from the holders, never from the order they registered in.

use std::sync::{OnceLock, PoisonError, RwLock};
use std::time::Instant;

use crate::{Entry, SecretKind, find_in, json_escaped, registry, scrub_with};

/// The app-defined name of a kind that has one (constant text, not user input).
pub(super) fn fixed_name(kind: SecretKind) -> Option<&'static str> {
    match kind {
        SecretKind::MistralKey => Some("Mistral API key"),
        SecretKind::DebugApiToken => Some("Debug API token"),
        SecretKind::ProxyToken => Some("proxy password"),
        SecretKind::Typed => Some("vault passphrase"),
        SecretKind::VaultValue | SecretKind::ConnectorCredential => None,
    }
}

/// Which registration decides the kind of a value: a vault entry keeps its number when the same value is also
/// registered as a connector credential, and a fixed credential outranks both.
pub(super) fn priority(kind: SecretKind) -> u8 {
    match kind {
        SecretKind::ConnectorCredential => 0,
        SecretKind::VaultValue => 1,
        _ => 2,
    }
}

/// Whether an item id has the shape Vibe Work generates: `vibe-work-secret-` or `vibe-work-login-` and 16 hex digits
/// (the ids `project_secret::new_id` and `login::new_id` create). The shape is necessary for a number, never enough: an
/// imported item can carry any id, even a value or a random-looking string derived from one, and a number derived from
/// that would let a reader test guesses against the value. So the vault's own paths also say where the item came from
/// ([`crate::Source::app_made`]), and every other id is shown as the bare kind whatever its shape.
#[must_use]
pub fn is_own_id(key: &str) -> bool {
    ["vibe-work-secret-", "vibe-work-login-"]
        .iter()
        .filter_map(|prefix| key.strip_prefix(prefix))
        .any(|rest| rest.len() == 16 && rest.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// The marker a listing may show for the vault entry with this item id: its number, or `None` for an id that is not
/// an app-made item the agent can see (that entry reads as the bare `vault`). An item the registry knows is judged by
/// what its registration said ([`crate::Source`]); one it does not know (its value was never read) by the shape of its
/// id, as no marker can name it yet. An id that holds a registered value is never numbered.
#[must_use]
pub fn numbered_marker(key: &str) -> Option<String> {
    let entries = registry().read().unwrap_or_else(PoisonError::into_inner);
    let known = entries
        .iter()
        .flat_map(|entry| entry.holders.iter())
        .filter(|holder| holder.kind == SecretKind::VaultValue && holder.key == key)
        .collect::<Vec<_>>();
    let numbered = if known.is_empty() {
        is_own_id(key)
    } else {
        let now = Instant::now();
        known
            .iter()
            .any(|holder| holder.app_made && holder.visible && holder.fresh(now))
    };
    (numbered && is_own_id(key) && find_in(&entries, key.as_bytes()).is_none())
        .then(|| entry_marker(SecretKind::VaultValue, key))
}

/// `vault #<8 hex digits>` for the vault entry with this item id, when Vibe Work generated the id ([`is_own_id`]). The
/// number is a hash of the id (never of a value or a user-chosen name), so it is the same in every run and reveals
/// nothing about a value. Connector credentials and entries with a guessable id are shown as the bare kind
/// (`connector`, `vault`).
#[must_use]
pub fn entry_marker(kind: SecretKind, key: &str) -> String {
    if kind == SecretKind::ConnectorCredential {
        return "connector".to_owned();
    }
    if !is_own_id(key) {
        return "vault".to_owned();
    }
    // FNV-1a: a stable identifier, not a security boundary.
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("vault #{:08x}", hash >> 32)
}

/// Which entry a withheld value belonged to: its kind and the value-free description shown in markers and headers.
#[derive(PartialEq, Eq)]
pub struct WithheldName {
    kind: SecretKind,
    description: String,
}

impl WithheldName {
    /// Stable wire kind for logging.
    #[must_use]
    pub fn kind(&self) -> SecretKind {
        self.kind
    }

    /// The description as an HTTP header item (ASCII only).
    #[must_use]
    pub fn header_item(&self) -> String {
        self.description.clone()
    }

    fn marker(&self, json: bool) -> String {
        let marker = format!("[secret withheld: {}]", self.description);
        if json { json_escaped(&marker) } else { marker }
    }
}

/// What markers call `entry` right now (the text after `[secret withheld: `), decided from its holders:
/// - a fixed credential: its fixed name;
/// - a value held by vault items: the number of the smallest id among the holders that are app-made, visible to the
///   agent (as observed within [`crate::VISIBILITY_FRESH`]) and whose id holds no registered value
///   ([`numbered_marker`]'s rule); else the bare `vault`;
/// - else a connector's credential: `connector`; else the kind.
///
/// Pure in the entry's state and the clock, so every registration order gives the same description.
pub(super) fn description(entry: &Entry, entries: &[Entry]) -> String {
    description_with(entry, entries, Some(Instant::now()))
}

/// [`description`] at `now`; `None` ignores how old the observed visibility is (what an answer could have been told
/// while it was fresh).
fn description_with(entry: &Entry, entries: &[Entry], now: Option<Instant>) -> String {
    let kind = entry.kind;
    if let Some(name) = fixed_name(kind) {
        return format!("{} \"{name}\"", kind.as_str());
    }
    let mut vault = entry
        .holders
        .iter()
        .filter(|holder| holder.kind == SecretKind::VaultValue)
        .peekable();
    if vault.peek().is_some() {
        let named = vault
            .filter(|holder| holder.app_made && holder.visible && is_own_id(&holder.key))
            .filter(|holder| now.is_none_or(|now| holder.fresh(now)))
            .filter(|holder| find_in(entries, holder.key.as_bytes()).is_none())
            .map(|holder| holder.key.as_str())
            .min();
        return named.map_or_else(
            || "vault".to_owned(),
            |key| entry_marker(SecretKind::VaultValue, key),
        );
    }
    if entry
        .holders
        .iter()
        .any(|holder| holder.kind == SecretKind::ConnectorCredential)
    {
        return "connector".to_owned();
    }
    kind.as_str().to_owned()
}

fn describe(entry: &Entry, entries: &[Entry]) -> WithheldName {
    WithheldName {
        kind: entry.kind,
        description: description(entry, entries),
    }
}

/// Marker for a known title or preview match. An unregistered value gets the plain marker; an unnumbered entry
/// gets its kind only. The text is checked against the registry; a collision leaves only an ellipsis, which no
/// registered value (eight bytes or more) can equal.
#[must_use]
pub fn named_marker(value: &str) -> String {
    let entries = registry().read().unwrap_or_else(PoisonError::into_inner);
    let marker = entries
        .iter()
        .find(|entry| entry.raw.as_slice() == value.as_bytes())
        .map_or_else(
            || "[secret withheld]".to_owned(),
            |e| describe(e, &entries).marker(false),
        );
    if find_in(&entries, marker.as_bytes()).is_some() {
        "\u{2026}".to_owned()
    } else {
        marker
    }
}

/// Replaces registered values with markers. `json` escapes markers for insertion into JSON strings.
/// The result also reports the entries of markers already inserted by the title and export guards.
/// A replacement can join its neighbours into another registered value, so the emitted bytes are checked again.
#[must_use]
pub fn scrub_named(haystack: &[u8], json: bool) -> Option<(Vec<u8>, Vec<WithheldName>)> {
    scrub_named_at(haystack, json, Instant::now())
}

fn scrub_named_at(
    haystack: &[u8],
    json: bool,
    now: Instant,
) -> Option<(Vec<u8>, Vec<WithheldName>)> {
    let entries = registry().read().unwrap_or_else(PoisonError::into_inner);
    let define = |entry: &Entry| {
        let name = WithheldName {
            kind: entry.kind,
            description: description_with(entry, &entries, Some(now)),
        };
        (name.marker(json), name)
    };
    let (mut scrubbed, mut names) = scrub_with(&entries, haystack, define)
        .map_or((None, Vec::new()), |(body, names)| (Some(body), names));
    // A marker the answer already holds (a title or export guard put it there) names its entry in the header too,
    // whatever the entry was called then: a later registration may have renamed it.
    if memchr::memmem::find(haystack, b"[secret withheld: ").is_some() {
        for entry in entries.iter() {
            // The number an answer was given while the visibility was fresh still names its entry once it is not.
            let current = description_with(entry, &entries, Some(now));
            let while_fresh = description_with(entry, &entries, None);
            for description in [&current, &while_fresh]
                .into_iter()
                .chain(entry.retired.iter())
            {
                let name = WithheldName {
                    kind: entry.kind,
                    description: description.clone(),
                };
                let marker = name.marker(json);
                if !names.contains(&name)
                    && memchr::memmem::find(haystack, marker.as_bytes()).is_some()
                {
                    names.push(name);
                }
            }
        }
    }
    for _ in 0..4 {
        let text = scrubbed.as_deref().unwrap_or(haystack);
        if find_in(&entries, text).is_none() {
            break;
        }
        if let Some((next, more)) = scrub_with(&entries, text, define) {
            scrubbed = Some(next);
            for name in more {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    if scrubbed
        .as_deref()
        .is_some_and(|text| find_in(&entries, text).is_some())
    {
        scrubbed = Some(b"[secret withheld]".to_vec());
    }
    (!names.is_empty()).then(|| (scrubbed.unwrap_or_else(|| haystack.to_vec()), names))
}

/// Most ids [`register_app_id`] keeps; past it an id is not known (the safe side).
const MAX_APP_IDS: usize = 8192;

fn app_ids() -> &'static RwLock<Vec<String>> {
    static IDS: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    IDS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Remembers the id of an item Vibe Work created (`id` is trimmed). The caller has verified where the item came from
/// (`vw_vault::standing::made_by_app`: the id shape and the stamp the app writes; no persisted record of minted ids
/// exists, and the stamp is not a signature). Never a name or any text a person or an agent chose.
/// [`is_app_id`] answers for a whole field, so a listing leaves such an id alone in its id fields only.
pub fn register_app_id(id: &str) {
    let id = id.trim();
    if !is_own_id(id) {
        return;
    }
    let mut ids = app_ids().write().unwrap_or_else(PoisonError::into_inner);
    if ids.len() < MAX_APP_IDS && !ids.iter().any(|known| known == id) {
        ids.push(id.to_owned());
    }
}

/// The shortest run of characters shared with a value that the part-of-a-value rule withholds (vw-core-api
/// `secret_scan_cache::replace_parts`, `MIN`; keep the two equal).
const SHARED_RUN: usize = 6;

/// True when `text` is, as a whole, the id of an item the app made ([`register_app_id`]), holds no registered value
/// in any form, and its random part (the 16 hex digits after the fixed prefix) shares no run of [`SHARED_RUN`]
/// characters with any registered value, however and whenever the value was registered. The shape and the stamp are
/// all the app can check of an id, so an imported item can carry both and put a piece of a value in the random part;
/// such an id is guarded like any text. The fixed prefix is public text: a value that shares `-secret-` with every id
/// changes nothing. A part of a longer text, a name, or any other field is never an id here.
#[must_use]
pub fn is_app_id(text: &str) -> bool {
    let known = app_ids()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|id| id == text);
    if !known {
        return false;
    }
    let entries = registry().read().unwrap_or_else(PoisonError::into_inner);
    if find_in(&entries, text.as_bytes()).is_some() {
        return false;
    }
    // `register_app_id` keeps only ids of the shape the app makes: 16 hex digits end the id.
    let random = text.len().saturating_sub(16);
    !text.as_bytes()[random..].windows(SHARED_RUN).any(|window| {
        entries
            .iter()
            .any(|entry| memchr::memmem::find(&entry.raw, window).is_some())
    })
}

#[cfg(test)]
#[path = "named_tests.rs"]
mod tests;
