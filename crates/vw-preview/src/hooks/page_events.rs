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
        mount.navigation.generation = mount.navigation.generation.wrapping_add(1);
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

enum EventOutcome {
    Ignored,
    Applied,
    Refused,
}

fn apply_event(
    policy: &crate::policy::UrlPolicy,
    pinned_app: bool,
    session: &str,
    label: &str,
    entry: &mut Entry,
    event: PageEvent,
) -> EventOutcome {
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
            return EventOutcome::Ignored;
        }
        PageEvent::Started(url)
        | PageEvent::Finished(url)
        | PageEvent::Probe(url)
        | PageEvent::NativeCommitted { url, .. }
        | PageEvent::NativeFinished { url, .. }
            if url.as_str() != "about:blank"
                && !requests::page_allowed(policy, entry, pinned_app, &url) =>
        {
            entry.cancel_navigation();
            entry.note_refused(
                url.as_str(),
                "the page ended up outside what this browser opens",
            );
            entry.set_loading(false);
            entry.title = None;
            tracing::info!(session = %session, "preview page outside its ports: unloaded");
            return EventOutcome::Refused;
        }
        PageEvent::Probe(_) => return EventOutcome::Ignored,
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
                return EventOutcome::Ignored;
            }
        }
        PageEvent::Finished(url) => {
            if !finished(entry, label, url) {
                return EventOutcome::Ignored;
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
    EventOutcome::Applied
}

pub(super) fn handle(hooks: &Hooks, label: &str, event: PageEvent) -> bool {
    let mut state = hooks.0.lock();
    let Some(session) = state.session_of(label).map(str::to_owned) else {
        return false;
    };
    let pinned_app = state.tabs.contains_key(&session) && !state.page_owners.contains_key(&session);
    let entry = state.entry(&session);
    let outcome = apply_event(&hooks.0.policy, pinned_app, &session, label, entry, event);
    drop(state);
    match outcome {
        EventOutcome::Ignored => true,
        EventOutcome::Applied => {
            hooks.0.changed(&session);
            true
        }
        EventOutcome::Refused => {
            hooks.0.guard_refused(
                &session,
                "the page ended up outside what this browser opens",
            );
            hooks.0.changed(&session);
            false
        }
    }
}

/// The pending main-frame load of mount `label` that has not committed a document, with its open token
/// (`PreviewHooks::main_load_uncommitted`).
pub(super) fn main_load_uncommitted(hooks: &Hooks, label: &str) -> Option<(Url, u64)> {
    let state = hooks.0.lock();
    let session = state.session_of(label)?;
    let entry = state.entries.get(session)?;
    entry.mount.as_ref().filter(|mount| mount.label == label)?;
    let pending = entry.pending_open.clone()?;
    (entry.loading() && !entry.pending_started).then_some((pending, entry.open_token))
}

/// The engine could not finish the main-frame navigation of mount `label` (`PreviewHooks::main_load_failed_for`):
/// the load ends here, since no finish event will ever come for it, the page still on screen is marked as not the
/// requested one (`LoadRecord::engine_failed`), and `record` runs, all one conditional step under the state lock. A
/// callback for a closed or replaced mount, a load that already ended or was reopened, changes nothing.
pub(super) fn main_load_failed(
    hooks: &Hooks,
    label: &str,
    token: Option<u64>,
    record: &mut dyn FnMut(),
) -> bool {
    let mut state = hooks.0.lock();
    let Some(session) = state.session_of(label).map(str::to_owned) else {
        return false;
    };
    let entry = state.entry(&session);
    if entry
        .mount
        .as_ref()
        .is_none_or(|mount| mount.label != label)
        || !entry.fail_main_load(token, record)
    {
        return false;
    }
    drop(state);
    hooks.0.changed(&session);
    true
}

pub(super) fn handle_at_generation(
    hooks: &Hooks,
    label: &str,
    generation: u64,
    events: Vec<PageEvent>,
) -> Option<bool> {
    let mut state = hooks.0.lock();
    let session = state.session_of(label)?.to_owned();
    let current_generation = state
        .entries
        .get(&session)
        .and_then(|entry| entry.mount.as_ref())
        .filter(|mount| mount.label == label)
        .map(|mount| mount.navigation.generation);
    if current_generation != Some(generation) {
        return None;
    }
    let pinned_app = state.tabs.contains_key(&session) && !state.page_owners.contains_key(&session);
    let entry = state.entry(&session);
    if let Some(requested) = entry
        .pending_open
        .as_ref()
        .filter(|_| !entry.pending_started)
    {
        let superseded = events.iter().any(|event| {
            matches!(
                event,
                PageEvent::NativeCommitted { url, .. }
                    if url.as_str() != "about:blank"
                        && !hooks.0.policy.is_canary(url)
                        && requests::page_allowed(&hooks.0.policy, entry, pinned_app, url)
                        && url != requested
                        && !entry.pending_admitted_urls.contains(url)
            )
        });
        if superseded {
            return None;
        }
    }
    let mut any_changed = false;
    let mut refused = false;
    for event in events {
        match apply_event(&hooks.0.policy, pinned_app, &session, label, entry, event) {
            EventOutcome::Ignored => {}
            EventOutcome::Applied => any_changed = true,
            EventOutcome::Refused => {
                any_changed = true;
                refused = true;
                break;
            }
        }
    }
    drop(state);
    if refused {
        hooks.0.guard_refused(
            &session,
            "the page ended up outside what this browser opens",
        );
        hooks.0.changed(&session);
        return Some(false);
    }
    if any_changed {
        hooks.0.changed(&session);
    }
    Some(true)
}
