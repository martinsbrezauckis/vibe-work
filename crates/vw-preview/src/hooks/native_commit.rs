//! Native main-document lifecycle. The engine supplies a private-world token for each document.

use url::Url;

use crate::state::Entry;

pub(super) fn valid_document(document: &str) -> bool {
    document.len() == 32
        && document
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

const RETIRED_DOCUMENT_LIMIT: usize = 32;

/// Adopt a final native committed address only for a new document on the live mount.
pub(super) fn committed(entry: &mut Entry, label: &str, url: Url, document: String) {
    if url.as_str() == "about:blank" || !valid_document(&document) {
        return;
    }
    if let Some((old_label, old_document)) = &entry.native_document
        && old_label == label
        && old_document == &document
    {
        return;
    }
    if entry
        .retired_native_documents
        .iter()
        .any(|(old_label, old_document)| old_label == label && old_document == &document)
    {
        return;
    }
    // Without a baseline on this mount, an old-address callback cannot prove a *new* document.
    // A previous mount has a different label and its callbacks no longer map to this entry.
    if entry.pending_open.is_some()
        && entry.pending_open.as_ref() != Some(&url)
        && entry.pending_previous_url.as_ref() == Some(&url)
        && (entry.native_document.is_none()
            || entry.pending_previous_load == crate::state::PreviousLoad::Unfinished)
    {
        return;
    }
    if let Some(previous) = entry.native_document.replace((label.to_owned(), document)) {
        if previous.0 == label {
            entry.retired_native_documents.push(previous);
            if entry.retired_native_documents.len() > RETIRED_DOCUMENT_LIMIT {
                entry.retired_native_documents.remove(0);
            }
        } else {
            entry.retired_native_documents.clear();
        }
    }
    if entry.pending_open.is_some() {
        entry.pending_started = true;
        entry.pending_requested_admitted = None;
        entry.pending_admitted_urls.clear();
    }
    if let Some(mount) = &mut entry.mount {
        mount.navigation.load_addresses.commit(&url);
        mount.navigation.generation = mount.navigation.generation.wrapping_add(1);
    }
    entry.reset_console();
    entry.favicon = None;
    entry.title = None;
    entry.set_loading(true);
    entry.load_failure.document_committed(&url);
    entry.url = Some(url);
}

/// A native finish may complete only the exact native document accepted above.
pub(super) fn finished(entry: &mut Entry, label: &str, url: &Url, document: &str) -> bool {
    if url.as_str() == "about:blank"
        || !valid_document(document)
        || entry
            .native_document
            .as_ref()
            .is_none_or(|(saved_label, saved_document)| {
                saved_label != label || saved_document != document
            })
        || entry.url.as_ref() != Some(url)
        || !entry.loading()
        || (entry.pending_open.is_some() && !entry.pending_started)
    {
        return false;
    }
    entry.pending_open = None;
    entry.pending_requested_admitted = None;
    entry.pending_admitted_urls.clear();
    entry.pending_started = false;
    entry.set_loading(false);
    entry.loads.send_modify(|n| *n += 1);
    true
}
