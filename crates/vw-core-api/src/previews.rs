//! The preview pane in the core: the `preview` command for the UI and the Debug API, the open path the
//! agent tool shares, the change events, and the preview's part of session end and quit. The model is
//! vw-preview's [`PreviewService`]; the native engine comes from the app (`CoreConfig::preview`).
//!
//! Depends on: vw-preview, `preview_ports` (ownership, targets, busy ports), `preview_view`, `core::Shared`.
//! Called by: `dispatch` (`Command::Preview`), `agent_tools` (preview tools), `core` (start,
//! shutdown), `sessions` / `dispatch` (delete, archive).
//! Invariants:
//! - Every URL passes `UrlPolicy::check`. Pinned App previews also check monitored port ownership;
//!   browser web tabs accept local and public addresses without a port lease.
//! - Every origin runs every request directly; the Debug API opens a session's port like the window does (it acts
//!   as the user). `strict` selects agent refusal reporting and pinned App preview port ownership checks.
//! - The change-forwarding task is owned by [`PreviewHub`] and aborted when the hub drops or the core shuts down.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use vw_platform::sync::LockRecover;

use tokio::task::JoinHandle;
use vw_preview::{
    EngineError, OpenRequest, PreviewConfig, PreviewEngine, PreviewError, PreviewService,
    PreviewView,
};

use crate::core::Shared;
use crate::error::{CoreError, ErrorCode};
use crate::event::CoreEvent;
use crate::preview_ports::{navigation_text, port_owner, session_ports};
#[path = "preview_commands.rs"]
mod commands;
#[path = "preview_maintenance.rs"]
mod maintenance;

#[cfg(test)]
#[path = "previews_readonly_tests.rs"]
mod readonly_tests;

#[cfg(test)]
#[path = "preview_maintenance_tests.rs"]
mod maintenance_tests;

#[cfg(test)]
#[path = "previews_wipe_list_tests.rs"]
mod wipe_list_tests;

/// The preview engine and settings the app hands to the core. `None` in `CoreConfig::preview`: no previews (the
/// `preview` command and the agent tools answer that the preview is not available in this build).
#[derive(Clone)]
pub struct PreviewSetup {
    /// The native engine (Tauri child webviews in the app; a fake in tests).
    pub engine: Arc<dyn PreviewEngine>,
    /// Settings (storage root, live cap, dev origin).
    pub config: PreviewConfig,
    /// The agent browser's network guard (the same one the engine sends its webviews through): the
    /// request-time layer. `None` means only that layer is missing: public pages still open under the navigation
    /// policy (link-local, file and app-own targets refused, LAN needs the current grant, names checked before an open
    /// and on every in-place navigation, per-session storage).
    pub guard: Option<vw_netguard::NetGuard>,
}

impl std::fmt::Debug for PreviewSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewSetup")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// The running preview service and its event forwarder.
pub(crate) struct PreviewHub {
    pub(crate) service: PreviewService,
    /// The network guard, served while the core runs.
    pub(crate) guard: Option<vw_netguard::NetGuard>,
    /// The agent browser on these previews.
    pub(crate) browser: vw_browser::Browser,
    /// Forwards the agent browser's state changes.
    browser_task: Mutex<Option<JoinHandle<()>>>,
    pub(crate) pending_wipes: PathBuf,
    /// Website-data folders a failed write of the wipe list could not record: kept here and written again with the
    /// next wipe and when the core quits.
    unrecorded_wipes: Mutex<Vec<PathBuf>>,
    task: Mutex<Option<JoinHandle<()>>>,
    /// Re-checks the previews' ports.
    ports_task: Mutex<Option<JoinHandle<()>>>,
    /// Woken when a chat server's process exits ([`server_exited`]): the port re-check runs at once.
    pub(crate) exits: Arc<tokio::sync::Notify>,
    /// Reports the exit of the chats' servers each scan found (`preview_ports`; macOS only, `None` elsewhere).
    pub(crate) exit_watch: Option<vw_procmon::ExitWatch>,
    /// Installs the mounted pages' content rules again when their inputs change.
    rules_task: Mutex<Option<JoinHandle<()>>>,
    /// Chat -> the id of the turn in which the agent last used its browser (`browser_input_block`).
    pub(crate) agent_turns: Mutex<std::collections::HashMap<String, String>>,
    #[cfg(test)]
    maintenance_counts: maintenance_tests::Counts,
}

impl Drop for PreviewHub {
    fn drop(&mut self) {
        for slot in [
            &self.task,
            &self.browser_task,
            &self.ports_task,
            &self.rules_task,
        ] {
            if let Some(task) = slot.lock_or_recover().take() {
                task.abort();
            }
        }
    }
}

/// Builds the hub (no task yet) and retries the wipes an earlier run could not finish.
pub(crate) fn open(setup: Option<PreviewSetup>) -> Option<Arc<PreviewHub>> {
    let setup = setup?;
    if let Err(error) = vw_platform::ensure_private_dir(&setup.config.storage_root) {
        tracing::warn!(%error, "previews are off: their storage folder could not be prepared");
        return None;
    }
    let pending_wipes = setup.config.storage_root.join("wipe-pending.json");
    // Set-aside lists are revisited first (their valid entries join the list), then the list is worked off.
    let unrecorded_wipes = Mutex::new(Vec::new());
    add_wipes(&pending_wipes, Vec::new(), &unrecorded_wipes);
    retry_wipes(&pending_wipes);
    let service = PreviewService::new(setup.engine, setup.config);
    let exits = Arc::new(tokio::sync::Notify::new());
    let notify = Arc::clone(&exits);
    let exit_watch = vw_procmon::ExitWatch::start(Arc::new(move |pid| server_exited(&notify, pid)));
    let browser =
        vw_browser::Browser::new(service.clone(), Arc::new(vw_browser::Sessions::default()));
    Some(Arc::new(PreviewHub {
        service,
        guard: setup.guard,
        browser,
        browser_task: Mutex::new(None),
        pending_wipes,
        unrecorded_wipes,
        task: Mutex::new(None),
        ports_task: Mutex::new(None),
        exits,
        exit_watch,
        rules_task: Mutex::new(None),
        agent_turns: Mutex::new(std::collections::HashMap::new()),
        #[cfg(test)]
        maintenance_counts: maintenance_tests::Counts::default(),
    }))
}

/// The folders a list file names. An absent file is an empty list; a file that cannot be read, or does not parse,
/// is an error that says why: it is a record of folders that still hold website data, never an empty list.
fn read_wipes(list: &std::path::Path) -> Result<Vec<PathBuf>, String> {
    let text = match std::fs::read_to_string(list) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("cannot be read: {error}")),
    };
    serde_json::from_str(&text).map_err(|error| format!("is damaged: {error}"))
}

/// Removes the website-data folders listed by an earlier run (a deleted session's data that was still in use then). A
/// list that cannot be read stays exactly as it is: it is not replaced by an empty one. The list is only a claim: an
/// entry is removed only when it is a plain, link-free profile folder of this app directly inside the storage folder
/// (`vw_platform::child_folder`, with the app's own 32-hex folder names); an entry that definitely is none (a link, a
/// path outside the storage folder, another name) is logged and dropped, never deleted. An entry that could not be
/// inspected (access denied, a busy disk) says nothing about the folder: it stays on the list for the next start.
fn retry_wipes(list: &std::path::Path) {
    let paths = match read_wipes(list) {
        Ok(paths) => paths,
        Err(why) => {
            tracing::warn!(file = ?list, why, "previews: the list of website data to remove cannot be used; it is left as it is");
            return;
        }
    };
    let root = list.parent().unwrap_or_else(|| std::path::Path::new(""));
    let mut left = Vec::new();
    for entry in paths {
        match wipe_entry(root, &entry) {
            vw_platform::child_folder::Child::Gone => {}
            vw_platform::child_folder::Child::Plain => {
                if let Err(error) = std::fs::remove_dir_all(&entry) {
                    tracing::warn!(folder = ?entry, %error, "previews: website data could not be removed yet; it is tried again at the next start");
                    left.push(entry);
                }
            }
            vw_platform::child_folder::Child::Refused(why) => {
                tracing::warn!(entry = ?entry, why, "previews: an entry of the list of website data to remove is not a website-data folder of this app; it was dropped and nothing was deleted");
            }
            vw_platform::child_folder::Child::Unreadable(why) => {
                tracing::warn!(entry = ?entry, why, "previews: an entry of the list of website data to remove could not be inspected yet; nothing was deleted and it is tried again at the next start");
                left.push(entry);
            }
        }
    }
    if let Err(error) = record_wipes(list, &left) {
        tracing::warn!(file = ?list, %error, folders = ?left, "previews: the list of website data to remove was not written; the earlier list stays");
    }
}

/// Judges an entry of the wipe list against the storage folder `root`.
#[cfg(not(test))]
fn wipe_entry(root: &std::path::Path, entry: &std::path::Path) -> vw_platform::child_folder::Child {
    vw_platform::child_folder::judge(root, entry, vw_preview::is_storage_folder_name)
}

#[cfg(test)]
thread_local! {
    // Test seam: how many more lookups of an entry itself fail with "access denied" (then they work again).
    static ENTRY_LOOKUPS_FAIL: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Judges an entry of the wipe list against the storage folder `root` (tests can make the lookup of the entry fail).
#[cfg(test)]
fn wipe_entry(root: &std::path::Path, entry: &std::path::Path) -> vw_platform::child_folder::Child {
    vw_platform::child_folder::judge_with(
        root,
        entry,
        vw_preview::is_storage_folder_name,
        |path: &std::path::Path| {
            let fails = path == entry
                && ENTRY_LOOKUPS_FAIL.with(|left| {
                    let now = left.get();
                    left.set(now.saturating_sub(1));
                    now > 0
                });
            if fails {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                std::fs::symlink_metadata(path)
            }
        },
    )
}

/// Adds `left` to the list of folders to remove at the next start, with the folders an earlier failed write left in
/// `unrecorded` (memory; they are tried again with every call). A list that cannot be read is moved aside unchanged
/// first (`vw_platform::set_aside`). Every set-aside list (`wipe-pending.json.bad-*`) is revisited on every call: its
/// entries that are still valid (see [`wipe_entry`]) are carried into the list, and one that cannot be read stays where
/// it is. When the list cannot be moved aside, or the new list cannot be written, the folders stay in `unrecorded`
/// and the earlier list stays as it was: no wipe is forgotten while the app runs (when the storage stays unwritable
/// until the app quits, they are lost: an accepted limit). One lock (`unrecorded`) covers the whole read-modify-write,
/// so wipes added at the same moment never overwrite each other's entries.
fn add_wipes(
    list: &std::path::Path,
    left: Vec<PathBuf>,
    unrecorded: &std::sync::Mutex<Vec<PathBuf>>,
) {
    let mut pending = unrecorded.lock_or_recover();
    let mut fresh = std::mem::take(&mut *pending);
    fresh.extend(left);
    let root = list.parent().unwrap_or_else(|| std::path::Path::new(""));
    let mut moved_aside = false;
    let mut all = match read_wipes(list) {
        Ok(all) => all,
        Err(why) => {
            if let Some(aside) = vw_platform::set_aside(list, vw_projects::now_ms()) {
                tracing::warn!(file = ?aside, why, "previews: the list of website data to remove was moved aside unchanged; a new list starts with its entries that are still valid");
                moved_aside = true;
                Vec::new()
            } else {
                tracing::warn!(file = ?list, why, folders = ?fresh, "previews: the list of website data to remove cannot be used and could not be moved aside; it is left as it is and these folders are kept in memory");
                pending.extend(fresh);
                return;
            }
        }
    };
    fresh.extend(carry_asides(root));
    let before = all.len();
    for folder in &fresh {
        if !all.contains(folder) {
            all.push(folder.clone());
        }
    }
    if !moved_aside && all.len() == before {
        return;
    }
    if let Err(error) = record_wipes(list, &all) {
        tracing::warn!(file = ?list, %error, folders = ?fresh, "previews: the list of website data to remove was not written; the earlier list stays and these folders are kept in memory");
        pending.extend(fresh);
    }
}

/// The still valid entries of every set-aside list in `root` (`wipe-pending.json.bad-<stamp>`); a list that cannot
/// be read yields nothing and stays.
fn carry_asides(root: &std::path::Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut carried = Vec::new();
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("wipe-pending.json.bad-")
        {
            for folder in salvage_wipes(root, &entry.path()) {
                if !carried.contains(&folder) {
                    carried.push(folder);
                }
            }
        }
    }
    carried
}

/// The entries of a set-aside list that can still be acted on: its JSON strings (a damaged list is read leniently),
/// each judged by [`wipe_entry`]; a profile folder that still exists, or whose inspection failed for now, is carried
/// (a refused or absent one is not).
fn salvage_wipes(root: &std::path::Path, aside: &std::path::Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(aside) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for candidate in json_strings(&text) {
        let entry = PathBuf::from(candidate);
        let carried = matches!(
            wipe_entry(root, &entry),
            vw_platform::child_folder::Child::Plain
                | vw_platform::child_folder::Child::Unreadable(_)
        );
        if carried && !found.contains(&entry) {
            found.push(entry);
        }
    }
    found
}

/// The complete JSON string literals of `text`, decoded, in order (a cut-off one at the end is dropped).
fn json_strings(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.char_indices();
    while let Some((start, c)) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut escaped = false;
        for (end, d) in chars.by_ref() {
            if escaped {
                escaped = false;
            } else if d == '\\' {
                escaped = true;
            } else if d == '"' {
                if let Ok(decoded) = serde_json::from_str::<String>(&text[start..=end]) {
                    out.push(decoded);
                }
                break;
            }
        }
    }
    out
}

/// Writes the list (temp file, then rename: the old list stays whole when anything fails); an empty list removes the
/// file. An absent file to remove is fine.
///
/// # Errors
/// The OS error: the folders named are then not recorded, and the earlier list is as it was.
fn record_wipes(list: &std::path::Path, left: &[PathBuf]) -> std::io::Result<()> {
    if left.is_empty() {
        return match std::fs::remove_file(list) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    let text = serde_json::to_vec(left).map_err(std::io::Error::other)?;
    let temp = list.with_extension("json.new");
    let _ = std::fs::remove_file(&temp);
    vw_platform::write_private_new(&temp, &text)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    std::fs::rename(&temp, list)
}

/// Starts forwarding preview changes as `previewChanged` core events, and the network guard: its
/// listeners, the core's loopback answers and Vibe Work's own ports.
#[allow(clippy::too_many_lines)]
pub(crate) fn start_events(shared: &Arc<Shared>) {
    let Some(hub) = &shared.preview else {
        return;
    };
    let weak = Arc::downgrade(shared);
    hub.service.on_guard_refused(move |page, reason| {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let Some(owner) = shared
            .preview
            .as_ref()
            .and_then(|hub| hub.service.owner_session_id(page))
        else {
            return;
        };
        crate::guard_refusals::record(&shared, &owner, crate::GuardKind::Network, None, reason);
    });
    crate::browser_consent::install(shared);
    crate::browser_delegation::install(shared);
    #[cfg(feature = "e2e-script")]
    if let Ok(origin) = std::env::var("VW_E2E_CONSENT_ORIGIN")
        && let Err(error) = hub.browser.set_test_consent_provider(&origin)
    {
        tracing::warn!(%error, "the consent fixture origin was refused");
    }
    if let Some(guard) = &hub.guard {
        hub.service.set_network_guard(guard.clone());
        guard.set_context(Arc::new(crate::browser_guard::GuardContext::new(shared)));
        crate::browser_guard::register_internal_ports(shared, guard);
        guard.publish_internal_ports();
        if let Some(keys) = &shared.config.keys {
            keys.register_browser_guard(guard.clone());
        } else {
            crate::browser_guard::refresh_network_guard(shared);
        }
        guard.serve();
    }
    let mut changes = hub.service.changes();
    let weak: Weak<Shared> = Arc::downgrade(shared);
    let task = tokio::spawn(async move {
        loop {
            let page_key = match changes.recv().await {
                Ok(id) => Some(id),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => None,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            };
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let session_id = page_key.and_then(|page| {
                shared
                    .preview
                    .as_ref()
                    .and_then(|hub| hub.service.owner_session_id(&page))
            });
            if session_id.as_deref() == Some(crate::browser_accounts::ACCOUNT_PAGE) {
                continue;
            }
            shared.emit(CoreEvent::PreviewChanged { session_id });
        }
    });
    *hub.task.lock_or_recover() = Some(task);
    // The agent strip and action log follow `browserChanged`.
    let mut browser_changes = hub.browser.sessions().changes();
    let weak: Weak<Shared> = Arc::downgrade(shared);
    let task = tokio::spawn(async move {
        loop {
            let session_id = match browser_changes.recv().await {
                Ok(id) => Some(id),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => None,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            };
            let Some(shared) = weak.upgrade() else {
                return;
            };
            let owner = session_id.and_then(|page| {
                shared
                    .preview
                    .as_ref()
                    .and_then(|hub| hub.service.owner_session_id(&page))
            });
            if owner.as_deref() == Some(crate::browser_accounts::ACCOUNT_PAGE) {
                continue;
            }
            shared.emit(CoreEvent::BrowserChanged { session_id: owner });
        }
    });
    *hub.browser_task.lock_or_recover() = Some(task);
    // The built-in browser's input block follows the same browser changes and the person's pauses.
    crate::browser_input_block::start(shared);
    // A press the block swallowed tells the window (its own focus did not move); the listener ends with the core.
    let weak = Arc::downgrade(shared);
    vw_preview::person_block::on_refused(move |owner| {
        weak.upgrade().is_some_and(|shared| {
            shared.emit(CoreEvent::BlockedPagePress {
                session_id: owner.to_owned(),
            });
            true
        })
    });
    *hub.ports_task.lock_or_recover() = Some(maintenance::start(shared));
    *hub.rules_task.lock_or_recover() = Some(crate::browser_guard::watch_rule_inputs(shared));
}

/// A chat server's process exited (`pid`): the previews' port re-check runs now instead of at its next round.
pub(crate) fn server_exited(exits: &tokio::sync::Notify, pid: u32) {
    tracing::debug!(
        pid,
        "a chat server exited: re-checking the previews' ports now"
    );
    // One stored permit: an exit during a running round makes the next wait return at once (never lost).
    exits.notify_one();
}

/// How often the previews' ports are re-checked.
const PORTS_RECHECK: std::time::Duration = std::time::Duration::from_secs(3);

/// A session ended: close its preview; on delete wipe its website data (leftovers retried next start).
pub(crate) async fn session_ended(shared: &Shared, session_id: &str, deleted: bool) {
    let Some(hub) = &shared.preview else {
        return;
    };
    let web_tabs = hub.service.web_tabs(session_id);
    for page in &web_tabs {
        hub.browser.sessions().cancel_actions(page);
        hub.browser.clear_secret_choice(page);
        if deleted {
            hub.browser.sessions().session_ended(page);
        }
    }
    if deleted {
        hub.browser.sessions().session_ended(session_id);
    }
    let left = hub.service.session_ended(session_id, deleted).await;
    if deleted {
        crate::unsaved_stores::forget(shared, session_id);
    }
    hub.browser.clear_secret_choice(session_id);
    if deleted && let Err(error) = hub.browser.forget_delegation_receipts(session_id) {
        tracing::warn!(%error, session_id, "deleted session's browser receipts could not be removed");
    }
    if !left.is_empty() {
        tracing::info!(
            count = left.len(),
            "preview data kept until the next start (still in use)"
        );
    }
    if !left.is_empty() || !hub.unrecorded_wipes.lock_or_recover().is_empty() {
        add_wipes(&hub.pending_wipes, left, &hub.unrecorded_wipes);
    }
}

/// Closes every preview (quit) and stops the forwarder.
pub(crate) async fn shutdown(shared: &Shared) {
    if let Some(hub) = &shared.preview {
        for slot in [
            &hub.task,
            &hub.browser_task,
            &hub.ports_task,
            &hub.rules_task,
        ] {
            if let Some(task) = slot.lock_or_recover().take() {
                task.abort();
            }
        }
        hub.service.shutdown().await;
        // Folders an earlier failed write could not record get one more try before the core is gone.
        if !hub.unrecorded_wipes.lock_or_recover().is_empty() {
            add_wipes(&hub.pending_wipes, Vec::new(), &hub.unrecorded_wipes);
        }
        if let Some(guard) = &hub.guard {
            guard.shutdown();
        }
    }
}

/// Maps a preview failure to the core's codes.
pub(crate) fn core_error(error: &PreviewError) -> CoreError {
    let code = match error {
        PreviewError::NothingOpen | PreviewError::Engine(EngineError::NotMounted) => {
            ErrorCode::NotFound
        }
        PreviewError::ScreenshotHidden(_)
        | PreviewError::BrowserBusy
        | PreviewError::BrowserQueueFull(_)
        | PreviewError::Refused(_)
        | PreviewError::Engine(EngineError::FocusRequired | EngineError::Unsupported(_)) => {
            ErrorCode::Denied
        }
        PreviewError::Layout(_)
        | PreviewError::ErrorPageRead
        | PreviewError::PoolSetting(_)
        | PreviewError::InvalidTab(_)
        | PreviewError::NotInView => ErrorCode::InvalidParams,
        PreviewError::Engine(EngineError::Timeout(_)) => ErrorCode::Timeout,
        PreviewError::Engine(EngineError::Platform(_) | EngineError::MainDocumentUnavailable)
        | PreviewError::Image(_)
        | PreviewError::PoolStorage(_) => ErrorCode::Internal,
    };
    let mut result = CoreError::new(code, error.to_string());
    if let PreviewError::ScreenshotHidden(block) = error {
        result.capture_block = Some(block.kind);
    }
    result
}

fn unavailable() -> CoreError {
    CoreError::not_in_this_build("the preview is not available in this build of Vibe Work")
}

pub(crate) fn hub(shared: &Shared) -> Result<&PreviewHub, CoreError> {
    shared.preview.as_deref().ok_or_else(unavailable)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| CoreError::new(ErrorCode::Internal, format!("preview task failed: {e}")))
}

/// Opens a URL (or a port + path) of `session_id` in its preview: the shared path of the UI, the Debug API and
/// the agent's `preview_open` / `browser_act navigate`. Refusals are plain text naming the owner.
/// `strict` identifies agent calls for refusal reporting and pinned App preview port ownership.
/// Web tabs use ordinary browser address admission.
pub(crate) async fn open_for_session(
    shared: &Arc<Shared>,
    session_id: &str,
    target: (Option<String>, Option<u16>, Option<String>),
    strict: bool,
) -> Result<PreviewView, CoreError> {
    let (url, port, path) = target;
    let hub = hub(shared)?;
    let owner = hub.service.owner_session_id(session_id).ok_or_else(|| {
        CoreError::new(
            ErrorCode::Denied,
            "browser page is not owned by an open chat",
        )
    })?;
    if !crate::new_chat::known_owner(shared, &owner) {
        return Err(CoreError::not_loaded(&owner));
    }
    let text = navigation_text(url, port, path.as_deref())?;
    let local = crate::browser_local::prepare(shared, &owner, session_id, &text).await?;
    let (shared_for_scan, id) = (shared.clone(), owner.clone());
    let ports = blocking(move || session_ports(&shared_for_scan, &id))
        .await?
        .map_err(|e| CoreError::new(ErrorCode::Internal, format!("process monitor: {e}")))?;
    let allow_lan = true;
    let denied = |text: String| {
        let message = if strict {
            crate::guard_refusals::record(
                shared,
                &owner,
                crate::GuardKind::Network,
                crate::guard_refusals::step(shared, &owner, None),
                &text,
            )
        } else {
            text
        };
        CoreError::new(ErrorCode::Denied, message)
    };
    let (url, destination) = if let Some(url) = local {
        (url, vw_preview::Destination::Public)
    } else {
        hub.service
            .policy()
            .check(
                &text,
                |p| port_owner(shared, &ports, &owner, p, strict),
                allow_lan,
            )
            .map_err(|e| denied(e.to_string()))?
    };
    if session_id == owner
        && let vw_preview::Destination::Loopback { port } = destination
    {
        use vw_preview::{PortOwner, UrlRefusal};
        let reason = match port_owner(shared, &ports, &owner, port, strict) {
            PortOwner::ThisSession => None,
            PortOwner::OtherSession(owner) | PortOwner::OtherApp(owner) => {
                Some(UrlRefusal::NotThisSession { port, owner })
            }
            PortOwner::Nobody => Some(UrlRefusal::Unattributed(port)),
            PortOwner::NotProven => Some(UrlRefusal::NotProven(port)),
        };
        if let Some(reason) = reason {
            return Err(denied(reason.to_string()));
        }
    }
    if session_id == owner
        && !matches!(
            destination,
            vw_preview::Destination::Loopback { .. } | vw_preview::Destination::Blank
        )
    {
        return Err(denied(
            "App preview opens this chat's local servers only; open a web tab for public pages"
                .to_owned(),
        ));
    }
    // Preserve the existing named-LAN media-fetch exception as metadata only. A lookup
    // failure never refuses browser navigation; the browser engine resolves independently.
    let lan = destination == vw_preview::Destination::Lan
        || matches!(url.host(), Some(url::Host::Domain(host)) if matches!(hub.service.check_name(host).await, vw_preview::NameVerdict::LocalNetwork(_)));

    let downloads_dir = preview_downloads_dir(shared, &owner, strict)?;
    // Other sessions' servers join the URL rules now, from this open's scan, not at the next re-check: a page's
    // first requests to them go out as it loads (macOS compiles the rules before that) and are not repeated.
    let opened = hub
        .service
        .open(OpenRequest {
            session_id: session_id.to_owned(),
            url,
            allowed_ports: ports.allowed(strict),
            downloads_dir,
            wait: true,
            lan,
        })
        .await
        .map_err(|e| core_error(&e))?;
    Ok(opened)
}

/// Agent-opened previews may download files; their destination must pass the same selected
/// environment check as other agent output folders before the preview engine opens a page.
fn preview_downloads_dir(
    shared: &Shared,
    owner: &str,
    strict: bool,
) -> Result<Option<PathBuf>, CoreError> {
    if strict {
        let folders = crate::agent_tools::session::folders(shared, owner)
            .map_err(|reason| CoreError::new(ErrorCode::Denied, reason))?;
        let Some(cwd) = folders.first() else {
            return Err(CoreError::new(ErrorCode::Denied, "this chat has no folder"));
        };
        let destination = cwd.join("downloads");
        let resolved = vw_agent_tools::folders::resolve(&destination)
            .map_err(|e| CoreError::new(ErrorCode::Denied, e.to_string()))?;
        let policy = crate::read_exclusions::ReadExclusions::for_chat(shared, cwd)
            .map_err(|e| CoreError::new(ErrorCode::Denied, e))?;
        if policy.excludes(&destination) || policy.excludes(&resolved) {
            return Err(CoreError::new(
                ErrorCode::Denied,
                vw_agent_tools::folders::PROTECTED_IDENTITY_REASON,
            ));
        }
        crate::agent_tools::session::selected_runtime_write_check(shared, &destination)
            .map_err(|reason| CoreError::new(ErrorCode::Denied, reason))?;
        Ok(Some(destination))
    } else {
        Ok(shared
            .names
            .cwd_of(&shared.store, owner)
            .map(|cwd| PathBuf::from(cwd).join("downloads")))
    }
}
