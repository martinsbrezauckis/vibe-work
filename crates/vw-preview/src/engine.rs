//! The seam between the preview model (this crate, driven by the core) and the native webview engine (the Tauri
//! implementation in vw-webview; a recording fake in tests). The core never sees Tauri types.
//!
//! Depends on: url, `layout`, `console`. Called by: `service` (drives an engine), vw-webview (implements it),
//! tests (fakes).
//! Invariants (every engine):
//! - A mounted webview has no IPC permissions and no capability; it is never the main webview and cannot navigate
//!   the main window.
//! - Every navigation, new-window request and download is asked of [`PreviewHooks`]; a refusal is final.
//! - Every operation finishes or fails within its own timeout (none waits forever on the main thread).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use url::Url;

use crate::accounts::{Provider, ProviderAccount};
use crate::console::ConsoleEntry;
use crate::ids::StorageKey;
use crate::layout::Placement;

/// A boxed engine future.
pub type EngineFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, EngineError>> + Send + 'a>>;

/// Why an engine operation failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    /// The webview is not mounted (closed, suspended, never opened).
    #[error("the preview is not running")]
    NotMounted,
    /// No native main document answered the isolated main-frame evaluation.
    #[error("{}", crate::frames::MAIN_DOCUMENT_UNAVAILABLE)]
    MainDocumentUnavailable,
    /// The platform cannot do this (the text says what and where).
    #[error("{0}")]
    Unsupported(String),
    /// The operation did not finish in time.
    #[error("the preview did not answer in time ({0})")]
    Timeout(String),
    /// The platform reported an error.
    #[error("{0}")]
    Platform(String),
    /// Native input is safe only after the user brings the app's window to the front.
    #[error("native preview needs window focus")]
    FocusRequired,
}

/// Identifies one mount of one session's preview.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MountId {
    /// The session.
    pub session_id: String,
    /// The webview label (`StorageKey::label`).
    pub label: String,
}

/// Where a session's preview keeps its website data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Storage {
    /// The session or shared-browser key (macOS data store identifier).
    pub key: StorageKey,
    /// The session or shared-browser data folder (Windows user data folder, `WebKitGTK` base).
    pub dir: PathBuf,
}

impl Storage {
    /// Whether this is the dedicated public-browser profile shared across sessions.
    #[must_use]
    pub fn is_shared_web(&self) -> bool {
        self.key == StorageKey::shared_web()
    }
}

/// What to mount.
#[derive(Clone, Debug)]
pub struct MountSpec {
    /// Identity.
    pub id: MountId,
    /// First URL (already checked by the policy).
    pub url: Url,
    /// Storage.
    pub storage: Storage,
    /// Console initialization script (`console::init_script`).
    pub console_script: String,
    /// Console drain expression (`console::drain_script`).
    pub console_drain: String,
    /// Whether this is the interactive browser mount with a physical page context menu.
    pub context_menu: bool,
    /// Where to place it right away; `None` = mounted hidden.
    pub placement: Option<Placement>,
    /// Hidden mounts only: the size (and zoom) it is parked at while hidden (`layout::parked`: what it would get if
    /// shown now), so its page lays out at a real viewport. `None` = the engine's smallest size (the page
    /// checker, whose script sets its own widths).
    pub parked: Option<Placement>,
    /// The addresses this mount's page may reach, for an engine that filters requests by URL (macOS
    /// content rules). `None`: the engine adds no URL rules (the page viewer and checker reach only their own
    /// server through their navigation hooks).
    pub rules: Option<vw_netguard::rules::RulePage>,
    /// Remove WebRTC from every frame before page scripts run ([`crate::NO_PEER_CONNECTIONS_SCRIPT`]): the page
    /// viewer and the page checker (a prototype page has no network by its CSP, which does not govern WebRTC).
    /// `false`: the engine leaves WebRTC as the platform has it (previews: the user's own apps may use it).
    pub no_peer_connections: bool,
}

/// A protection layer an engine put on a mount, reported for diagnostics and tests. The navigation
/// policy applies to every mount and is not listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GuardLayer {
    /// Every request is decided per webview before it is sent (`WebView2` `WebResourceRequested`).
    RequestBarrier,
    /// Every request goes through the egress guard, proven by the canaries (it resolves names itself and connects to
    /// exactly the checked addresses).
    EgressProxy,
    /// URL content rules keep sub-requests to the mount's addresses (macOS `WKContentRuleList`).
    ContentRules,
}

impl GuardLayer {
    /// The layer's wire name (`requestBarrier`, `egressProxy`, `contentRules`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::RequestBarrier => "requestBarrier",
            Self::EgressProxy => "egressProxy",
            Self::ContentRules => "contentRules",
        }
    }
}

/// A history step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryStep {
    /// Back one entry.
    Back,
    /// Forward one entry.
    Forward,
    /// Reload the page.
    Reload,
    /// Reload the page while bypassing the HTTP cache for this navigation.
    ReloadBypassCache,
}

/// Page lifecycle events an engine reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageEvent {
    /// Check a completed URL's navigation policy before reading its document, without changing load state.
    Probe(Url),
    /// URL-only main-document load event for recording and legacy engines; child frames never report this.
    Started(Url),
    /// A native main document committed at its final address. `document` is a private-world
    /// per-document token; repeated callbacks for the old document retain the old token.
    NativeCommitted {
        /// Final address supplied by the native main frame.
        url: Url,
        /// Opaque private-world document identity.
        document: String,
    },
    /// A load finished.
    Finished(Url),
    /// The matching native main document finished.
    NativeFinished {
        /// Final address supplied by the native main frame.
        url: Url,
        /// Opaque private-world document identity.
        document: String,
    },
    /// The document title changed.
    Title(String),
    /// A document title with the URL of the document that reported it.
    TitleAt {
        /// The document URL.
        url: Url,
        /// The title text.
        text: String,
    },
}

/// One step of a mount's network-guard check (`PreviewHooks::network_guard`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardCheck {
    /// The engine is about to load this loopback canary URL in the mount.
    Expect(Url),
    /// The check finished: the guard saw both canaries (`true`: the egress proxy layer) or not.
    Done(bool),
    /// The engine installed another layer on the mount (the request barrier, content rules).
    Layer(GuardLayer),
}

/// A request decision that may wait for a host-name lookup (a lookup never
/// blocks the engine's UI thread).
pub enum RequestCheck {
    /// Send it.
    Allow,
    /// Refuse it (answer `403` without sending it).
    Deny,
    /// Decided when the lookup ends (at most `names::LOOKUP_LIMIT`): call it with the callback that receives the
    /// verdict (`true`: send it). The callback runs on a helper thread (or at once, when the answer is cached); the
    /// engine holds the request meanwhile (`WebView2`: a deferral completed back on the UI thread).
    Later(LaterCheck),
}

/// Receives a held request's verdict (`true`: send it).
pub type CheckDone = Box<dyn FnOnce(bool) + Send>;

/// Registers the callback a held request's verdict goes to ([`RequestCheck::Later`]).
pub type LaterCheck = Box<dyn FnOnce(CheckDone) + Send>;

impl std::fmt::Debug for RequestCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Allow => "Allow",
            Self::Deny => "Deny",
            Self::Later(_) => "Later",
        })
    }
}

/// Callbacks from the engine into the model. Called on the engine's thread (the UI thread for Tauri): every
/// method must return quickly and never block on the async runtime.
pub trait PreviewHooks: Send + Sync {
    /// This registry accepts native main-document identity events instead of URL-only load events.
    fn native_document_events(&self) -> bool {
        false
    }

    /// The mount's current navigation generation (`None`: unavailable or not mounted).
    fn navigation_generation(&self, label: &str) -> Option<u64> {
        let _ = label;
        None
    }

    /// Applies `events` under the registry lock only while mount `label` is still at `generation`.
    /// Returns `Some(true)` when applied, `Some(false)` on policy refusal, and `None` when a
    /// newer navigation, close, or unsupported engine superseded `generation`.
    fn page_events_at_generation(
        &self,
        label: &str,
        generation: u64,
        events: Vec<PageEvent>,
    ) -> Option<bool> {
        let _ = (label, generation, events);
        None
    }

    /// The app-tracked URL for this live mount; absent after close or before an address is known.
    /// Native adapters use this instead of querying a possibly closing native view.
    fn current_url(&self, label: &str) -> Option<Url> {
        let _ = label;
        None
    }

    /// The person closed a chat browser window; core queues cleanup of its page.
    fn window_close_requested(&self, page: &str) {
        let _ = page;
    }
    /// Whether this mount belongs to an agent and its native dialogs should wait for a tool answer.
    fn handles_dialog(&self, label: &str) -> bool {
        let _ = label;
        false
    }

    /// Optional native ad-filter JSON, independent of navigation and network policy.
    fn content_filter(&self) -> Option<String> {
        None
    }

    /// May the mount `label` navigate to `url`? Refused navigations never happen. Records a refusal.
    fn allow_navigation(&self, label: &str, url: &Url) -> bool;
    /// A frame navigation: apply the same policy, plus the page's own inline (`about:srcdoc`) document, but never
    /// replace or cancel a held top-level URL.
    fn allow_frame_navigation(&self, label: &str, url: &Url) -> bool {
        self.allow_navigation(label, url)
    }
    /// The same decision as [`Self::allow_navigation`] without recording anything: asked by an engine whose
    /// navigation callback is not a request barrier (`WebView2` sends the GET of a cancelled navigation), for every
    /// document request (main frame and frames) before it is sent.
    fn navigation_allowed(&self, label: &str, url: &Url) -> bool;
    /// The network-guard check of mount `label`: first `Expect(url)` for the canary the engine is about
    /// to load (allowed until the check ends, never shown), then `Done(active)`, which is only reported (public pages
    /// load either way under the public-page policy). `Layer(..)` reports another layer the engine installed,
    /// such as content rules. An engine without a guard never calls it.
    fn network_guard(&self, label: &str, check: GuardCheck);
    /// A macOS content rule stopped a web-page subrequest to this Mac's own interface address before any send
    /// (reported by `WebKit`'s content-rule action callback; the request watcher never sees such a load). The person
    /// is told once per page; every call is a receipt for the agent.
    fn content_rule_refused_own_address(&self, label: &str, host: &str, port: u16) {
        let _ = (label, host, port);
    }
    /// The engine could not finish the main-frame navigation of mount `label` (a refused connection, a certificate it
    /// does not trust, a lookup or a timeout; reported by `WebKit`'s navigation-failure callbacks on macOS, where the
    /// load callbacks of the page never arrive). As ONE conditional step: if the failure still belongs to the load it
    /// was reported for (`token`: the open token from [`Self::main_load_uncommitted`], `None` when the engine named
    /// the navigation itself), `record` runs (the engine writes its request row there), the load ends (it is no
    /// longer loading) and the page the webview still shows (the previous one) is no longer read as the one asked
    /// for; `true`. A load that already ended or committed, or was reopened since (the same address included),
    /// answers `false` and nothing runs. The reason itself is the engine's request record.
    fn main_load_failed_for(
        &self,
        label: &str,
        token: Option<u64>,
        record: &mut dyn FnMut(),
    ) -> bool {
        let _ = (label, token, record);
        false
    }
    /// The address and open token (counted on every open of the page, the same address again included) of the
    /// main-frame load of mount `label` that is pending and has not committed a document yet (`None` once a document committed, or when no load is pending). An engine whose
    /// failure report cannot name its navigation (a server-trust challenge) uses it to tell the page's own refused
    /// load from a sub-resource of a loaded page.
    fn main_load_uncommitted(&self, label: &str) -> Option<(Url, u64)> {
        let _ = label;
        None
    }
    /// May mount `label`'s page send a sub-request (script, image, `fetch`, ...) to `url`? Asked by an engine
    /// before the request is sent. The live mount and URL scheme are checked; an address literal of this computer
    /// or the local network follows Local Network Access (Vibe Work's own ports and a site the person blocked are
    /// refused; an undecided site goes on to the network guard, which asks the person).
    /// Never records anything.
    fn request_allowed(&self, label: &str, url: &Url) -> bool;
    /// [`Self::navigation_allowed`] (`document`) or [`Self::request_allowed`] for an engine that can hold a request:
    /// a host name whose lookup is still running answers [`RequestCheck::Later`] instead of waiting on the UI thread
    /// (`WebView2`'s barrier). A refused document is recorded for the receipts.
    fn request_check(&self, label: &str, url: &Url, document: bool) -> RequestCheck {
        let ok = if document {
            self.navigation_allowed(label, url)
        } else {
            self.request_allowed(label, url)
        };
        if ok {
            RequestCheck::Allow
        } else {
            RequestCheck::Deny
        }
    }
    /// The engine checks host names of mount `label` again at request time and holds or refuses what it cannot
    /// check yet (the Linux egress proxy, the `WebView2` barrier): the navigation hook then lets a navigation whose
    /// name lookup is still running go on instead of refusing it. Called once, before the first navigation. A guard
    /// check that ends unproven (`network_guard(Done(false))`) withdraws it (fail closed).
    fn names_checked_later(&self, label: &str) {
        let _ = label;
    }
    /// A page event of mount `label`. Returns `false` when the page must be unloaded at once: it ended up on a URL
    /// outside the allowed set without a navigation the engine asked about (a redirect path an engine does not
    /// report). The engine then loads `about:blank`.
    fn page_event(&self, label: &str, event: PageEvent) -> bool;
    /// Routes a new-window request to the host's managed tabs. The native window is always denied.
    fn new_window_requested(&self, label: &str, url: &Url) {
        self.new_window_refused(label, url);
    }
    /// A page asked for a new window and the host refused it; for the record.
    fn new_window_refused(&self, label: &str, url: &Url);
    /// The engine refused something the page asked for during an agent act on mount `label` (a file picker, full
    /// screen); for the act's receipt.
    fn act_refused(&self, label: &str, kind: crate::ActRefusal) {
        let _ = (label, kind);
    }
    /// A download starts: the destination (always a new file in the app's private staging folder, never the
    /// session folder), or `None` to cancel it.
    fn download_destination(&self, label: &str, url: &Url, suggested: &Path) -> Option<PathBuf>;
    /// A download ended (`ok` = written completely, as far as the engine knows).
    fn download_finished(&self, label: &str, url: &Url, path: Option<&Path>, ok: bool);
}

/// The native engine.
pub trait PreviewEngine: Send + Sync {
    /// Saves native focus across a checked keyboard action. Engines with view-local input have nothing to save.
    fn preserve_keyboard_focus(
        &self,
        id: &MountId,
    ) -> EngineFuture<'_, Option<crate::KeyboardFocus>> {
        let _ = id;
        Box::pin(std::future::ready(Ok(None)))
    }

    /// Whether a native menu is currently tracking input in the mounted preview's window.
    /// Engines without a native popup route return false.
    fn select_menu_open(&self, id: &MountId) -> EngineFuture<'_, bool> {
        let _ = id;
        Box::pin(async { Ok(false) })
    }
    /// Changes one view's native color preference; `None` restores inherited appearance.
    fn color_scheme(&self, id: &MountId, dark: Option<bool>) -> EngineFuture<'_, ()> {
        let _ = id;
        Box::pin(async move {
            if dark.is_none() {
                Ok(())
            } else {
                Err(EngineError::Unsupported("This engine cannot override one page's native color preference; use its system appearance.".into()))
            }
        })
    }

    /// Bounded native request metadata; no response bodies are captured.
    fn network_records(&self, id: &MountId) -> EngineFuture<'_, serde_json::Value> {
        let _ = id;
        Box::pin(async {
            Err(EngineError::Unsupported("Native request observation is unavailable on this engine; use page.errors for page/resource failures.".into()))
        })
    }

    /// Creates, focuses, inspects or closes a chat-owned native window.
    fn page_window(
        &self,
        page: &str,
        action: crate::PageWindowAction,
    ) -> EngineFuture<'_, Option<crate::PageWindowInfo>> {
        let _ = (page, action);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "Native browser windows are unavailable on this engine.".into(),
            ))
        })
    }
    /// Updates native dialog ownership on handoff, releasing held agent dialogs when the person takes the page.
    ///
    /// # Errors
    /// Returns an engine error if the mounted page cannot receive the ownership update.
    fn dialog_ownership(&self, id: &MountId, owned: bool) -> Result<(), EngineError> {
        let _ = (id, owned);
        Ok(())
    }

    /// Read a held native dialog without evaluating the blocked page.
    fn pending_dialog(&self, id: &MountId) -> Option<serde_json::Value> {
        let _ = id;
        None
    }
    /// Answer an observed native dialog on its UI thread.
    fn answer_dialog(
        &self,
        id: &MountId,
        dialog: String,
        answer: crate::DialogAnswer,
    ) -> EngineFuture<'_, ()> {
        let _ = (id, dialog, answer);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "Native page dialogs are unavailable in this engine.".into(),
            ))
        })
    }

    /// Download an HTTP(S) URL with this mount's profile, into a new private staging file, bounded in size/time.
    fn download_url(
        &self,
        id: &MountId,
        url: Url,
        destination: PathBuf,
        max_bytes: u64,
    ) -> EngineFuture<'_, ()> {
        let _ = (id, url, destination, max_bytes);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "URL downloads are unavailable in this engine.".into(),
            ))
        })
    }
    /// Read/change the current site's native cookie store, including `HttpOnly` cookies.
    fn site_cookies(
        &self,
        id: &MountId,
        url: Url,
        request: crate::CookieRequest,
    ) -> EngineFuture<'_, serde_json::Value> {
        let _ = (id, url, request);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "Cookie access is unavailable in this engine.".into(),
            ))
        })
    }
    /// Evaluates only the main document in an isolated world. Missing isolation fails closed.
    fn evaluate_isolated(&self, id: &MountId, script: String) -> EngineFuture<'_, String> {
        let id = id.clone();
        Box::pin(async move {
            let answers = self
                .evaluate_frames(&id, None, crate::frames::main_script(&script))
                .await?
                .ok_or_else(|| {
                    EngineError::Unsupported("isolated page reads are unavailable".into())
                })?;
            crate::frames::main_answer(answers).map(|answer| answer.value)
        })
    }
    /// Whether a document at one of `urls` (the page's frames, as the protected scan saw them) came from HTML that may
    /// attach a closed shadow root through the parser ([`crate::declarative_closed_source`]) that this engine's
    /// private world cannot enter. A document whose source is still arriving counts too; an address no document
    /// came from (`history.pushState`) does not. An engine
    /// whose private world enters closed roots answers `false` (its scan already read them); so does this default.
    fn declarative_closed_roots(&self, id: &MountId, urls: Vec<String>) -> EngineFuture<'_, bool> {
        let _ = (id, urls);
        Box::pin(std::future::ready(Ok(false)))
    }
    /// Read or set native mute on this exact mounted tab, returning actual mute/audible state.
    fn tab_audio(&self, id: &MountId, muted: Option<bool>) -> EngineFuture<'_, serde_json::Value> {
        let _ = (id, muted);
        Box::pin(async {
            Err(EngineError::Unsupported("Native tab audio state is unavailable in this engine; use media.read and media.mute for individual elements.".into()))
        })
    }
    /// Silence every current tab and prevent new audible mounts until the returned lease is dropped.
    fn quiet_audio(&self) -> EngineFuture<'_, crate::AudioQuiet> {
        Box::pin(async {
            Err(EngineError::Unsupported(
                "Browser audio cannot be silenced".into(),
            ))
        })
    }

    /// Runs a script in all frames (`None`) or one native handle. Unsupported engines return `None`.
    /// A missing named frame is an error; it must never fall back to the main document.
    fn evaluate_frames(
        &self,
        id: &MountId,
        frame: Option<String>,
        script: String,
    ) -> EngineFuture<'_, Option<Vec<crate::FrameAnswer>>> {
        let _ = (id, frame, script);
        Box::pin(async { Ok(None) })
    }
    /// [`Self::evaluate_frames`] for an act's own input (a click, a key, typing): the engine runs it as the person's
    /// gesture, so a window the page opens from that input opens as it would for a person. Engines whose evaluation
    /// already counts as a gesture keep this default.
    fn evaluate_frames_as_input(
        &self,
        id: &MountId,
        frame: Option<String>,
        script: String,
    ) -> EngineFuture<'_, Option<Vec<crate::FrameAnswer>>> {
        self.evaluate_frames(id, frame, script)
    }
    /// Whether frame evaluation and node identities live outside page-owned JavaScript.
    /// Checked native input requires this guarantee; observations alone do not provide it.
    fn isolated_frame_input(&self) -> bool {
        false
    }
    /// Whether this build enforces native ad filters.
    fn supports_content_filter(&self) -> bool {
        false
    }
    /// Replaces a mount's ad filter after compiling it, preserving other native content rules.
    fn update_content_filter(&self, id: &MountId, rules: String) -> EngineFuture<'_, ()> {
        let _ = (id, rules);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "Ad blocking is unavailable on this system".into(),
            ))
        })
    }

    /// Draws short input feedback in the person's native view, never in the document or its captures.
    /// Optional for headless engines; failure must not turn an already completed input into a failed action.
    fn show_input_marker(
        &self,
        id: &MountId,
        marker: crate::action_tracking::ActionMarker,
    ) -> EngineFuture<'_, ()> {
        let _ = (id, marker);
        Box::pin(async { Ok(()) })
    }

    /// Host-authorized native mouse input. Must target only this visible webview in the app's active window.
    /// Default refusal: permission never silently falls back to a synthetic click.
    fn native_click(
        &self,
        id: &MountId,
        point: crate::NativeClickPoint,
        guard: crate::NativeClickGuard,
    ) -> EngineFuture<'_, ()> {
        let _ = (id, point, guard);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "native clicks are unavailable in this preview engine".to_owned(),
            ))
        })
    }
    /// Gives the engine its hooks (called once, before the first mount).
    fn attach(&self, hooks: Arc<dyn PreviewHooks>);
    /// Mounts a webview (no IPC, own storage) and loads `spec.url`.
    fn mount(&self, spec: MountSpec) -> EngineFuture<'_, ()>;
    /// Loads `url` in a mounted webview.
    fn navigate(&self, id: &MountId, url: Url) -> EngineFuture<'_, ()>;
    /// Queues a held personal navigation. Call `current` on the UI thread immediately before the
    /// native load, with no second queue hop; false cancels it. Never run inline inside a navigation
    /// hook. The normal navigation policy still applies. Engines lacking this guarantee fail closed.
    ///
    /// # Errors
    /// Missing mount, unsupported dispatch, or failure to queue the operation.
    fn continue_navigation(
        &self,
        id: &MountId,
        url: Url,
        current: Box<dyn FnOnce() -> bool + Send>,
    ) -> Result<(), EngineError> {
        let _ = (id, url, current);
        Err(EngineError::Unsupported(
            "this engine cannot continue a held navigation".to_owned(),
        ))
    }
    /// Back, forward or reload.
    fn history(&self, id: &MountId, step: HistoryStep) -> EngineFuture<'_, ()>;
    /// Whether the mounted document has a back or forward entry. Engines without a native history query report
    /// neither direction rather than enabling an action that may do nothing.
    fn history_availability(&self, _id: &MountId) -> EngineFuture<'_, (bool, bool)> {
        Box::pin(async { Ok((false, false)) })
    }
    /// Shows the webview at `placement`, or hides it (`None`; a hidden webview keeps its last size).
    fn place(&self, id: &MountId, placement: Option<Placement>) -> EngineFuture<'_, ()>;
    /// Temporarily parks the live child for HTML chrome without changing its page or scroll.
    fn browser_overlay(&self, id: &MountId, hidden: bool) -> EngineFuture<'_, ()> {
        let _ = (id, hidden);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "browser overlay is unavailable".to_owned(),
            ))
        })
    }
    /// Gives a HIDDEN webview the size and zoom `placement` without showing it (the device width of a
    /// session that is not on screen changed). Default: hides it (an engine without sizes).
    fn park(&self, id: &MountId, placement: Placement) -> EngineFuture<'_, ()> {
        let _ = placement;
        self.place(id, None)
    }
    /// Closes the webview (its storage stays).
    fn close(&self, id: &MountId) -> EngineFuture<'_, ()>;
    /// Replaces the URL rules of a mounted webview (when a Local mount's ports change) and answers when they
    /// apply. Default: nothing to do (an engine without URL rules).
    fn update_rules(
        &self,
        id: &MountId,
        rules: vw_netguard::rules::RulePage,
    ) -> EngineFuture<'_, ()> {
        let _ = (id, rules);
        Box::pin(async { Ok(()) })
    }
    /// A PNG of what the page shows now.
    fn screenshot(&self, id: &MountId) -> EngineFuture<'_, Vec<u8>>;
    /// A viewport slice for full-page stitching, rendered at CSS size times screen DPR where supported.
    /// Engines without a scaled snapshot keep their ordinary viewport capture as the fallback.
    fn screenshot_slice(&self, id: &MountId) -> EngineFuture<'_, Vec<u8>> {
        self.screenshot(id)
    }
    /// A PNG of the whole document (`size`: its CSS width and height) in one render, `size` times the screen's
    /// device pixel ratio large with the page filling it, whatever zoom the preview is shown at (a device width wider
    /// than the panel is shown zoomed out). Default: unsupported (the caller then stitches viewport screenshots).
    fn screenshot_full(&self, id: &MountId, size: (u32, u32)) -> EngineFuture<'_, Vec<u8>> {
        let _ = (id, size);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "this preview engine has no full-page capture".to_owned(),
            ))
        })
    }
    /// Silently prints the mounted document to a paginated PDF, including backgrounds and links.
    /// Native output is staged privately; cancellation must never leave a partial capture file.
    fn print_pdf(&self, id: &MountId) -> EngineFuture<'_, Vec<u8>> {
        let _ = id;
        Box::pin(async {
            Err(EngineError::Unsupported(
                "Not available on this system".into(),
            ))
        })
    }
    /// Takes the console entries the page collected since the last drain.
    fn drain_console(&self, id: &MountId) -> EngineFuture<'_, Vec<ConsoleEntry>>;
    /// Deletes a session's website data (after its webview closed). Returns what could not be removed yet.
    fn wipe(&self, storage: &Storage) -> EngineFuture<'_, Vec<PathBuf>>;
    /// Inspects fixed session-cookie names in the native store. Never returns values.
    fn accounts(&self, storage: &Storage) -> EngineFuture<'_, Vec<ProviderAccount>> {
        let _ = storage;
        Box::pin(async {
            Err(EngineError::Unsupported(
                "account cookies are unavailable in this engine".to_owned(),
            ))
        })
    }
    /// Deletes provider-domain cookies from the native store.
    fn sign_out(&self, storage: &Storage, provider: Provider) -> EngineFuture<'_, ()> {
        let _ = (storage, provider);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "account cookies are unavailable in this engine".to_owned(),
            ))
        })
    }
    /// The mounted webview's native size in logical pixels (its frame, read from the platform, no pixels taken):
    /// what a layout capture checks for a usable view without trusting page numbers. Default: unknown (`None`).
    fn view_size(&self, id: &MountId) -> EngineFuture<'_, Option<(f64, f64)>> {
        let _ = id;
        Box::pin(async { Ok(None) })
    }
    /// Evaluates `script` natively in the mounted page (no IPC: the page cannot call back) and answers the JSON of
    /// its value. Used for the element/section pick (the element picker). The answer is untrusted page
    /// data. Default: unsupported (an engine that cannot evaluate).
    fn evaluate(&self, id: &MountId, script: String) -> EngineFuture<'_, String> {
        let _ = (id, script);
        Box::pin(async {
            Err(EngineError::Unsupported(
                "this preview engine cannot evaluate page scripts".to_owned(),
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DefaultHooks(AtomicBool);

    impl PreviewHooks for DefaultHooks {
        fn allow_navigation(&self, _: &str, _: &Url) -> bool {
            false
        }
        fn navigation_allowed(&self, _: &str, _: &Url) -> bool {
            false
        }
        fn network_guard(&self, _: &str, _: GuardCheck) {}
        fn request_allowed(&self, _: &str, _: &Url) -> bool {
            false
        }
        fn page_event(&self, _: &str, _: PageEvent) -> bool {
            self.0.store(true, Ordering::SeqCst);
            true
        }
        fn new_window_refused(&self, _: &str, _: &Url) {}
        fn download_destination(&self, _: &str, _: &Url, _: &Path) -> Option<PathBuf> {
            None
        }
        fn download_finished(&self, _: &str, _: &Url, _: Option<&Path>, _: bool) {}
    }

    #[test]
    fn default_page_events_at_generation_fails_closed() {
        let hooks = DefaultHooks(AtomicBool::new(false));
        let url = Url::parse("https://example.com/").unwrap();
        assert_eq!(
            hooks.page_events_at_generation("mount-1", 1, vec![PageEvent::Started(url)]),
            None
        );
        assert!(!hooks.0.load(Ordering::SeqCst));
    }
}
