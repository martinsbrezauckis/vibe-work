//! Main-document lifecycle callbacks from the native engine and recording tests.

use super::{Hooks, native_commit, requests};
use crate::engine::PageEvent;
use crate::state::Entry;
use url::Url;

fn started(entry: &mut Entry, url: Url) -> bool {
    if let Some(requested) = &entry.pending_open {
        if (entry.pending_previous_url.as_ref() == Some(&url) && &url != requested)
            || (!entry.pending_started
                && &url != requested
                && !entry.pending_admitted_urls.contains(&url))
        {
            return false;
        }
        entry.pending_started = true;
        entry.pending_requested_admitted = None;
        entry.pending_admitted_urls.clear();
        entry.title = None;
    } else if entry.pending_previous_url.as_ref() == Some(&url) {
        return false;
    }
    if let Some(mount) = &mut entry.mount {
        mount.navigation.load_addresses.commit(&url);
    }
    entry.reset_console();
    entry.favicon = None;
    entry.set_loading(true);
    if url.as_str() != "about:blank" {
        entry.url = Some(url);
    }
    true
}

fn finished(entry: &mut Entry, label: &str, url: Url) -> bool {
    if entry.url.as_ref() != Some(&url)
        || (entry.pending_open.is_some()
            && (!entry.pending_started
                || (entry.pending_previous_url.as_ref() == Some(&url)
                    && entry.pending_open.as_ref() != Some(&url))))
    {
        return false;
    }
    entry.pending_open = None;
    entry.pending_requested_admitted = None;
    entry.pending_admitted_urls.clear();
    entry.pending_started = false;
    entry.set_loading(false);
    if url.as_str() != "about:blank" {
        entry.url = Some(url);
    }
    entry.loads.send_modify(|n| *n += 1);
    // Another document ends a vault fill's screenshot block.
    crate::browse::unprotect(label);
    true
}

pub(super) fn handle(hooks: &Hooks, label: &str, event: PageEvent) -> bool {
    let mut state = hooks.0.lock();
    let Some(session) = state.session_of(label).map(str::to_owned) else {
        return false;
    };
    let policy = &hooks.0.policy;
    let pinned_app = state.tabs.contains_key(&session) && !state.page_owners.contains_key(&session);
    let entry = state.entry(&session);
    let mut keep = true;
    #[cfg(feature = "e2e-script")]
    if session == "heavy" {
        let kind = match &event {
            PageEvent::NativeCommitted { .. } => "native committed",
            PageEvent::NativeFinished { .. } => "native finished",
            PageEvent::Started(_) => "started",
            PageEvent::Finished(_) => "finished",
            PageEvent::Probe(_) => "probe",
            PageEvent::TitleAt { .. } => "title at",
            PageEvent::Title(_) => "title",
        };
        tracing::debug!(kind, stored = ?entry.url, pending = ?entry.pending_open,
                previous = ?entry.pending_previous_url, requested = ?entry.pending_requested_admitted,
                admitted = ?entry.pending_admitted_urls, started = entry.pending_started,
                "heavy native event");
    }
    match event {
        // Canary loads are never the page and never a reason to unload, whenever the engine reports them: the
        // announced canary stays allowed until the check ends (`Done`), not until a load event (WebKitGTK reports
        // the cancelled previous load as `Finished` with the NEW pending URI, observed in the app), and a report
        // that arrives after `Done` is for a canary the engine announced (`ended_canaries`), not a page.
        PageEvent::Started(url)
        | PageEvent::Finished(url)
        | PageEvent::Probe(url)
        | PageEvent::NativeCommitted { url, .. }
        | PageEvent::NativeFinished { url, .. }
            if entry.announced_canary(&url) || policy.is_canary(&url) =>
        {
            return true;
        }
        PageEvent::Started(url)
        | PageEvent::Finished(url)
        | PageEvent::Probe(url)
        | PageEvent::NativeCommitted { url, .. }
        | PageEvent::NativeFinished { url, .. }
            if url.as_str() != "about:blank"
                && !requests::page_allowed(policy, entry, pinned_app, &url) =>
        {
            entry.note_refused(
                url.as_str(),
                "the page ended up outside what this browser opens",
            );
            entry.set_loading(false);
            entry.title = None;
            tracing::info!(session = %session, "preview page outside its ports: unloaded");
            keep = false;
        }
        PageEvent::Probe(_) => return true,
        PageEvent::NativeCommitted { url, document } => {
            native_commit::committed(entry, label, url, document);
        }
        PageEvent::NativeFinished { url, document } => {
            if native_commit::finished(entry, label, &url, &document) {
                // Another document ends a vault fill's screenshot block.
                crate::browse::unprotect(label);
            }
        }
        PageEvent::Started(url) => {
            if !started(entry, url) {
                return true;
            }
        }
        PageEvent::Finished(url) => {
            if !finished(entry, label, url) {
                return true;
            }
        }
        PageEvent::TitleAt { url, text } => {
            if entry.url.as_ref() == Some(&url)
                && (entry.pending_open.is_none() || entry.pending_started)
            {
                entry.title = Some(text.chars().take(200).collect());
            }
        }
        PageEvent::Title(title) if entry.pending_open.is_none() => {
            entry.title = Some(title.chars().take(200).collect());
        }
        PageEvent::Title(_) => {}
    }
    drop(state);
    if !keep {
        hooks.0.guard_refused(
            &session,
            "the page ended up outside what this browser opens",
        );
    }
    hooks.0.changed(&session);
    keep
}
