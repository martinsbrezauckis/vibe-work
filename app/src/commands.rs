//! The Tauri commands the main window may call: the whole bridge between the webview and the core. Most only forward
//! to [`vw_host::Host`]; the native pickers, the update stream and the `desktop_*` commands also run Tauri-side logic.
//!
//! Capability: `capabilities/main.json` grants exactly these commands to the `main` window
//! (`build.rs` lists them). Called by: the UI (`ui/src/protocol/client/tauriClient.ts`).
//! Invariants:
//! - `core_execute` runs every command as the window's (`origin = ui`). The webview cannot claim the Debug API
//!   origin (which acts as the user without native dialogs): no argument of these commands carries such a claim,
//!   and any extra argument a script adds is ignored. Only the host turns one window command into the Debug API's,
//!   when it matches a grant a pending Debug API `ui/*` request got in Rust from its own route and body
//!   (`vw_host::Host::execute_window`, `vw_host::ui_grants`). The update commands are always the window's.
//! - No command returns a secret, a token or the Debug API descriptor.

use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager, State};
use vw_core_api::{Command, CommandResult, CoreError, CoreEvent, ErrorCode};
use vw_host::update_flow::{UpdateManager, UpdateRequester, UpdateView};
use vw_host::{HostEvent, HostHandle, NotifyRequest, TerminalAttached, UiReply, UiRequest};

use crate::dialogs;
use crate::updater::UpdatesHandle;

/// Executes one core command for the window (`origin = ui`; the host's grants aside, module docs). `doc` is the
/// sending main document's id (one per page load, `tauriClient.ts`): a command the replaced document sent keeps
/// that document's placement generation even when it starts after a reload (`HostHandle::document_generation`).
///
/// # Errors
/// The core's [`CoreError`] (serialized to the JS side as the rejection value).
#[tauri::command]
pub async fn core_execute(
    host: State<'_, HostHandle>,
    command: Command,
    doc: Option<String>,
) -> Result<CommandResult, CoreError> {
    host.execute_window(doc.as_deref(), command).await
}

/// Starts (or restarts) the event stream into `events`: first a snapshot of every loaded session,
/// then ordered changes and core events. A second call replaces the first stream.
///
/// # Errors
/// `serverUnavailable` when Vibe is not running (the UI then shows the reason).
#[tauri::command]
pub async fn core_subscribe(
    webview: tauri::Webview,
    host: State<'_, HostHandle>,
    events: Channel<CoreEvent>,
) -> Result<(), CoreError> {
    // The main page is up and connected: the start watch ends (before any wait for the core).
    if webview.label() == crate::MAIN_WINDOW {
        crate::start_watch::page_connected(webview.app_handle());
    }
    host.get()
        .await
        .subscribe(move |event| events.send(event).is_ok())
}

/// Connects the trusted main webview's `WebCodecs` encoder to guarded browser frames.
#[allow(clippy::needless_pass_by_value)] // Tauri injects Webview and State by value.
#[tauri::command]
pub fn browser_video_subscribe(
    webview: tauri::Webview,
    state: State<'_, crate::browser_video::BrowserVideo>,
    requests: Channel<crate::browser_video::UiRequest>,
) -> Result<(), String> {
    crate::browser_video::subscribe(&webview, &state, requests)
}

/// Answers one pending encoder request from the trusted main webview.
#[allow(clippy::needless_pass_by_value)] // Tauri injects Webview and State by value.
#[tauri::command]
pub fn browser_video_reply(
    webview: tauri::Webview,
    state: State<'_, crate::browser_video::BrowserVideo>,
    reply: crate::browser_video::UiReply,
) -> Result<bool, String> {
    crate::browser_video::reply(&webview, &state, reply)
}

/// Long-polls for the next Debug API `ui/*` request (up to `wait_ms`, capped at 30 s). `None`
/// means nothing arrived and the UI polls again.
#[tauri::command]
pub async fn ui_control_next(
    host: State<'_, HostHandle>,
    wait_ms: Option<u64>,
) -> Result<Option<UiRequest>, CoreError> {
    let host = host.get().await;
    let wait = std::time::Duration::from_millis(wait_ms.unwrap_or(25_000));
    Ok(host.ui().next_request(wait).await)
}

/// Answers a `ui/*` request. Returns whether the answer was accepted (`false` for an unknown or
/// finished id).
#[tauri::command]
pub async fn ui_control_reply(
    host: State<'_, HostHandle>,
    reply: UiReply,
) -> Result<bool, CoreError> {
    let (id, outcome) = reply.into_parts();
    Ok(host.get().await.ui().reply(&id, outcome))
}

/// Turns the Debug API on or off and remembers the choice (the Settings switch). No
/// dialog: the bearer token is the gate, and the webview cannot read it.
///
/// # Errors
/// `internal` when the setting cannot be saved.
#[tauri::command]
pub async fn debug_api_set(host: State<'_, HostHandle>, enabled: bool) -> Result<(), CoreError> {
    host.get()
        .await
        .set_debug_api(enabled)
        .await
        .map_err(|error| {
            CoreError::new(
                ErrorCode::Internal,
                format!("cannot save the setting: {error}"),
            )
        })
}

/// A normal Settings answer or the chat list's read-only hint, on the same native bridge.
#[derive(serde::Serialize)]
#[serde(untagged)]
pub enum CliSharingReply {
    /// Saved choice and version comparison for Settings.
    Settings(vw_host::cli_sharing::CliSharingView),
    /// The known inactive store and an opaque dismissal key, when a switch can be offered.
    Hint(Option<vw_host::cli_sharing::InactiveChatHint>),
}

/// The CLI sharing switch saves `share` first when given and applies it at restart. In `hint_only` mode
/// this reads the saved-chat notice for the native chat list without saving or starting a version probe.
///
/// # Errors
/// `internal` when the setting cannot be saved.
#[tauri::command]
pub async fn cli_sharing(
    app: AppHandle,
    host: State<'_, HostHandle>,
    share: Option<bool>,
    hint_only: Option<bool>,
) -> Result<CliSharingReply, CoreError> {
    let host = host.get().await;
    let cli_home = crate::startup::cli_home(&app);
    if hint_only == Some(true) {
        return Ok(CliSharingReply::Hint(
            host.inactive_chat_hint(cli_home).await,
        ));
    }
    if let Some(share) = share {
        host.set_cli_sharing(share).map_err(|error| {
            CoreError::new(
                ErrorCode::Internal,
                format!("cannot save the setting: {error}"),
            )
        })?;
    }
    let probe = vw_host::cli_sharing::CliProbe {
        cli_home,
        path_var: std::env::var_os("PATH"),
        home: app.path().home_dir().ok(),
    };
    Ok(CliSharingReply::Settings(host.cli_sharing(&probe).await))
}

/// The Debug API vault item id, regenerating when `rotate` is true.
/// Never returns the token itself; Copy uses the ordinary vault clipboard command.
///
/// # Errors
/// `internal` when the vault cannot read or save the token.
#[tauri::command]
pub async fn debug_api_token_item(
    host: State<'_, HostHandle>,
    rotate: bool,
) -> Result<Option<String>, CoreError> {
    host.get()
        .await
        .debug_token_item(rotate)
        .await
        .map_err(|error| CoreError::new(ErrorCode::Internal, error.to_string()))
}

/// Starts (or restarts) the stream of host events (an OS notification was clicked). A second call
/// replaces the first stream.
#[tauri::command]
pub async fn host_subscribe(
    app: AppHandle,
    host: State<'_, HostHandle>,
    events: Channel<HostEvent>,
) -> Result<(), CoreError> {
    host.get().await.subscribe_host(move |event| {
        // A clicked notification should bring the window forward; Windows and macOS already do
        // it, a Linux desktop often does not.
        let _ = crate::tray::reveal_main_window(&app);
        events.send(event).is_ok()
    });
    Ok(())
}

/// Opens the native folder picker (Rust owns it: the webview supplies no path, only which of the fixed purposes
/// titles it; none means a project folder), registers the chosen folder with the gate as user-picked, and returns
/// it. `None` when the user cancelled.
///
/// # Errors
/// `invalidParams` when `purpose` is not one of the fixed purposes or the chosen path is not usable as a folder.
#[tauri::command]
pub async fn pick_folder(
    app: AppHandle,
    host: State<'_, HostHandle>,
    purpose: Option<String>,
) -> Result<Option<String>, CoreError> {
    let purpose = match purpose.as_deref() {
        None => dialogs::FolderPurpose::default(),
        Some(name) => dialogs::FolderPurpose::named(name).ok_or_else(|| {
            CoreError::new(ErrorCode::InvalidParams, "unknown folder picker purpose")
        })?,
    };
    let Some(path) = dialogs::pick_folder(&app, purpose).await else {
        return Ok(None);
    };
    host.get().await.register_picked_folder(&path).map(Some)
}

/// Opens the native file picker for a company's certificate file (Rust owns the dialog) and returns the chosen path,
/// or `None` when the user cancelled. The path is not a secret; the core checks the file when Settings > Network saves it.
///
/// # Errors
/// None today; the signature allows the bridge's error type like its siblings.
#[tauri::command]
pub async fn pick_certificate(app: AppHandle) -> Result<Option<String>, CoreError> {
    Ok(dialogs::pick_certificate(&app)
        .await
        .map(|path| path.to_string_lossy().into_owned()))
}

/// Opens the native file picker for documents (Rust owns it: the webview supplies no path) and adds
/// the chosen files to the core. Returns the added documents' ids and facts and the files
/// that were refused; never a path.
///
/// # Errors
/// `serverUnavailable` when the core is not running.
#[tauri::command]
pub async fn pick_documents(
    app: AppHandle,
    host: State<'_, HostHandle>,
) -> Result<vw_host::DocumentsPicked, CoreError> {
    let paths = dialogs::pick_documents(&app).await;
    if paths.is_empty() {
        return Ok(vw_host::DocumentsPicked {
            added: Vec::new(),
            refused: Vec::new(),
        });
    }
    host.get()
        .await
        .add_documents(paths, vw_core_api::DocumentSource::Picker)
        .await
}

/// Opens the native attach dialog (Rust owns it and its title and filter, the same on every OS) and returns the chosen
/// files as name, size and bytes for the composer's own router, never a path. Empty when cancelled.
///
/// # Errors
/// `internal` when reading the files fails to run.
#[tauri::command]
pub async fn pick_attachments(
    app: AppHandle,
) -> Result<Vec<crate::picked_files::PickedFile>, CoreError> {
    let paths = dialogs::pick_documents(&app).await;
    tokio::task::spawn_blocking(move || crate::picked_files::read_picked(paths))
        .await
        .map_err(|error| CoreError::new(ErrorCode::Internal, error.to_string()))
}

/// Opens the native file picker for a library (Rust owns it: the webview names only the library) and uploads the
/// chosen files to Mistral. Returns what was added and refused; never a path.
///
/// # Errors
/// `serverUnavailable` without a core; `keyService` without a key.
#[tauri::command]
pub async fn pick_library_files(
    app: AppHandle,
    host: State<'_, HostHandle>,
    library_id: String,
) -> Result<vw_core_api::CommandResult, CoreError> {
    let paths = dialogs::pick_library_files(&app).await;
    if paths.is_empty() {
        return Ok(vw_core_api::CommandResult::Libraries {
            result: vw_core_api::LibrariesResult::Uploaded {
                added: Vec::new(),
                refused: Vec::new(),
            },
        });
    }
    host.get()
        .await
        .upload_library_paths(&library_id, paths)
        .await
}

/// The picker and a derived name's overwrite confirmation share the same cancellation result.
fn saved_from_picker<T>(result: Result<T, CoreError>) -> Result<Option<T>, CoreError> {
    #[cfg(target_os = "linux")]
    if matches!(&result, Err(error) if error.code == ErrorCode::ConfirmationDeclined) {
        return Ok(None);
    }
    result.map(Some)
}

/// "Share as one file": opens the native save dialog (Rust owns it: the webview names only the session and
/// the page) and writes the page exported as one self-contained HTML file there. `None` when the user cancelled.
///
/// # Errors
/// The core's errors (unknown session or page, a destination that cannot be written).
#[tauri::command]
pub async fn export_page(
    app: AppHandle,
    host: State<'_, HostHandle>,
    session_id: String,
    path: String,
) -> Result<Option<vw_core_api::PagesResult>, CoreError> {
    let name = vw_core_api::Core::export_name(&path);
    let Some(destination) = dialogs::save_page(&app, &name).await else {
        return Ok(None);
    };
    saved_from_picker(
        host.get()
            .await
            .export_page(&session_id, &path, destination)
            .await,
    )
}

/// "Export as Markdown": opens the native save dialog (Rust owns it: the webview names only the session)
/// and writes the whole session there as Markdown. `None` when the user cancelled.
///
/// # Errors
/// The core's errors (Vibe cannot read the session, the destination cannot be written).
#[tauri::command]
pub async fn export_session(
    app: AppHandle,
    host: State<'_, HostHandle>,
    session_id: String,
) -> Result<Option<vw_core_api::SessionExportView>, CoreError> {
    let host = host.get().await;
    let name = host.export_session_name(&session_id).await;
    let Some(destination) = dialogs::save_markdown(&app, &name).await else {
        return Ok(None);
    };
    saved_from_picker(host.export_session(&session_id, destination).await)
}

/// Saves a diagram picture: checks the PNG (a bad one never opens the dialog), opens the native save dialog (Rust
/// owns it: the webview sends the picture and nothing that names a place) and writes the picture there whole.
/// Answers the path written, or `None` when the user cancelled.
///
/// # Errors
/// `invalidParams` for a picture that is not a PNG within the limits or a destination that cannot be written.
#[tauri::command]
pub async fn save_picture(app: AppHandle, png: String) -> Result<Option<String>, CoreError> {
    let picture = vw_core_api::Picture::from_base64(&png)?;
    let Some(destination) = dialogs::save_diagram_picture(&app, "Diagram.png").await else {
        return Ok(None);
    };
    saved_from_picker(picture.save_to(destination).await)
}

/// Shows a session's folder in the file manager. The host refuses any path no session works in.
///
/// # Errors
/// `denied` for an unknown folder, `internal` when the file manager cannot start.
#[tauri::command]
pub async fn reveal_folder(host: State<'_, HostHandle>, path: String) -> Result<(), CoreError> {
    host.get().await.reveal_folder(&path)
}

/// Opens a confirmed web link in the system browser. The host checks it again.
///
/// # Errors
/// `invalidParams` for a link that may not be opened, `internal` when no browser can start.
#[tauri::command]
pub async fn open_link(host: State<'_, HostHandle>, url: String) -> Result<(), CoreError> {
    host.get().await.open_link(&url)
}

/// Opens a `mailto:` link to one address in the system's mail program (Settings › About contact).
///
/// # Errors
/// `invalidParams` for anything but a plain `mailto:` link, `internal` when no opener can start.
#[tauri::command]
pub async fn open_mail_link(host: State<'_, HostHandle>, url: String) -> Result<(), CoreError> {
    host.get().await.open_mail_link(&url)
}

/// Shows the app's own Vibe config file in its folder. The command takes no argument:
/// the core names the file, and any argument a script adds is ignored, so no path can be chosen from the page.
///
/// # Errors
/// `notFound` when the file is missing, `denied` when it is not an ordinary file inside the app's folder or changed,
/// `internal` when the file manager cannot be started.
#[tauri::command]
pub async fn open_config_file(
    host: State<'_, HostHandle>,
) -> Result<vw_host::ConfigFileOpened, CoreError> {
    host.get().await.open_config_file()
}

/// Shows the app's own vault folder in the file manager. It takes no path: the core names the folder.
/// # Errors
/// `notFound` (no vault folder), `denied` (non-local path), `internal` (the file manager cannot start).
#[tauri::command]
pub async fn open_vault_folder(host: State<'_, HostHandle>) -> Result<(), CoreError> {
    host.get().await.open_vault_folder()
}

/// Shows an OS notification for a session; a click comes back as a host event.
///
/// # Errors
/// `invalidParams`, `denied` (rate cap) or `internal` (no notification service).
#[tauri::command]
pub async fn notify_session(
    app: tauri::AppHandle,
    host: State<'_, HostHandle>,
    request: NotifyRequest,
) -> Result<(), CoreError> {
    // The person is looking at the app (its own confirmation window has the focus, which the webview cannot see):
    // nothing to announce, and a toast would take the foreground from that window.
    if request.skip_when_app_in_front && crate::in_front::app_in_front(&app) {
        tracing::debug!(session = %request.session_id, "OS notification skipped: the app is in front");
        return Ok(());
    }
    host.get().await.notify(&request)
}

/// Removes an app-owned OS notification whose ask no longer needs an answer.
///
/// # Errors
/// None; the bridge uses the same result type as the other notification command.
#[tauri::command]
pub async fn dismiss_notification(
    host: State<'_, HostHandle>,
    notification_id: u32,
) -> Result<(), CoreError> {
    host.get().await.dismiss_notification(notification_id);
    Ok(())
}

/// Brings the waiting confirmation window of ask `ask_id` (an agent's request, a window of its own) to the front;
/// false when none is open. It only moves a window: nothing is answered, and the webview never sees its text.
///
/// # Errors
/// None; the signature allows the bridge's error type like its siblings.
#[tauri::command]
pub async fn show_prompt(ask_id: String) -> Result<bool, CoreError> {
    Ok(dialogs::raise_prompt(&ask_id))
}

/// Attaches the window's terminal view to a terminal's output: the scrollback, then live output, as
/// raw bytes on `output` (an `ArrayBuffer` per chunk in JS; no JSON number arrays, ShellX
/// `terminal.rs:658-668`). Flow control: the view acknowledges rendered bytes with `terminal_ack`.
///
/// # Errors
/// `notFound` for an unknown terminal.
#[tauri::command]
pub async fn terminal_attach(
    host: State<'_, HostHandle>,
    terminal_id: String,
    output: Channel<InvokeResponseBody>,
) -> Result<TerminalAttached, CoreError> {
    host.get()
        .await
        .terminal_attach(&terminal_id, move |bytes| {
            output.send(InvokeResponseBody::Raw(bytes.to_vec())).is_ok()
        })
}

/// The view rendered `bytes` more bytes of the terminal (flow control).
///
/// # Errors
/// `serverUnavailable` without a core.
#[tauri::command]
pub async fn terminal_ack(
    host: State<'_, HostHandle>,
    terminal_id: String,
    viewer: u64,
    bytes: u64,
) -> Result<(), CoreError> {
    host.get().await.terminal_ack(&terminal_id, viewer, bytes)
}

/// The view stopped showing the terminal; it keeps running and buffering.
///
/// # Errors
/// `serverUnavailable` without a core.
#[tauri::command]
pub async fn terminal_detach(
    host: State<'_, HostHandle>,
    terminal_id: String,
    viewer: u64,
) -> Result<(), CoreError> {
    host.get().await.terminal_detach(&terminal_id, viewer)
}

/// The manager, or the error every `update_*` command returns in a build without an update channel.
fn updates(handle: &UpdatesHandle) -> Result<&UpdateManager, CoreError> {
    handle.get().ok_or_else(|| {
        CoreError::new(
            ErrorCode::Denied,
            "this build has no update channel".to_owned(),
        )
    })
}

/// Why this build makes no update check although it carries a channel (the refused channel's text), for Settings;
/// `None` when the build has no channel or an accepted one.
#[allow(clippy::needless_pass_by_value)] // Tauri injects State by value.
#[tauri::command]
pub fn update_off_reason(refused: State<'_, crate::updater::UpdatesRefused>) -> Option<String> {
    refused.0.clone()
}

/// Starts the stream of update views into `events` (the current one first, then every change) and says whether
/// this build has an update channel at all (`false`: the UI shows no update section).
///
/// # Errors
/// None today; the result type is the bridge's.
#[tauri::command]
pub async fn update_subscribe(
    handle: State<'_, UpdatesHandle>,
    events: Channel<UpdateView>,
) -> Result<bool, CoreError> {
    let Some(manager) = handle.get() else {
        return Ok(false);
    };
    let mut receiver = manager.subscribe();
    tauri::async_runtime::spawn(async move {
        let first = receiver.borrow_and_update().clone();
        if events.send(first).is_err() {
            return;
        }
        while receiver.changed().await.is_ok() {
            let view = receiver.borrow_and_update().clone();
            if events.send(view).is_err() {
                break;
            }
        }
    });
    Ok(true)
}

/// Checks for a newer version now ("Check for updates", "Try again"). Returns when the check, and the download it
/// starts in the automatic mode, has finished; progress arrives on the `update_subscribe` stream.
///
/// # Errors
/// `denied` without a channel or while another update step runs.
#[tauri::command]
pub async fn update_check(handle: State<'_, UpdatesHandle>) -> Result<(), CoreError> {
    updates(&handle)?.check().await.map_err(CoreError::from)
}

/// Downloads the offered update (the "ask before downloading" mode, or a retry). A `ui/updates download` request is
/// carried out through this same window command: the request is the Debug API's agreement as the click is the user's.
///
/// # Errors
/// `denied`, `confirmationDeclined` (dialog declined), `internal` (the download failed).
#[tauri::command]
pub async fn update_download(handle: State<'_, UpdatesHandle>) -> Result<(), CoreError> {
    updates(&handle)?
        .download(UpdateRequester::Window)
        .await
        .map_err(CoreError::from)
}

/// "Install and restart": records the user's agreement and installs. The click is the agreement (a
/// `ui/updates install` request clicks it). The core installs nothing without a recorded agreement
/// (`vw_host::update_flow`).
///
/// # Errors
/// `denied` (nothing ready, busy, no agreement), `confirmationDeclined`, `internal` (the install failed).
#[tauri::command]
pub async fn update_install(handle: State<'_, UpdatesHandle>) -> Result<(), CoreError> {
    updates(&handle)?
        .request_install(UpdateRequester::Window)
        .await
        .map_err(CoreError::from)
}

/// Saves the "Download updates automatically" switch.
///
/// # Errors
/// `denied` without a channel, `internal` when the setting cannot be saved.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri hands `State` over by value
pub async fn update_set_auto_download(
    handle: State<'_, UpdatesHandle>,
    enabled: bool,
) -> Result<(), CoreError> {
    updates(&handle)?
        .set_auto_download(enabled)
        .map_err(CoreError::from)
}

/// Opens the offered version's release page in the system browser: always the official repository's tag for that
/// version (`vw_host::update_flow::release_page_for`), never a link from the update manifest.
///
/// # Errors
/// `denied` when there is no link, `invalidParams`/`internal` from the browser launch.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)] // Tauri hands `State` over by value
pub async fn update_open_release_page(handle: State<'_, UpdatesHandle>) -> Result<(), CoreError> {
    let Some(url) = updates(&handle)?.view().release_page else {
        return Err(CoreError::new(
            ErrorCode::Denied,
            "this update has no release page".to_owned(),
        ));
    };
    vw_platform::open_web_url(&url)
        .map_err(|error| CoreError::new(ErrorCode::InvalidParams, error.to_string()))
}

/// Tells the window (an empty message) whenever hand-overs wait, at once when some already do. A second call
/// replaces the first (a reload).
#[tauri::command]
pub async fn hand_over_subscribe(
    inbox: State<'_, std::sync::Arc<vw_host::hand_over::HandOverInbox>>,
    events: Channel<()>,
) -> Result<(), CoreError> {
    inbox.subscribe(move || events.send(()).is_ok());
    Ok(())
}

/// Takes every waiting hand-over, oldest first.
#[tauri::command]
pub async fn hand_over_take(
    host: State<'_, HostHandle>,
    inbox: State<'_, std::sync::Arc<vw_host::hand_over::HandOverInbox>>,
) -> Result<Vec<vw_host::hand_over::HandOverView>, CoreError> {
    host.get().await.take_hand_overs(&inbox).await
}

/// Reads or changes the "Right-click menus" switch, or answers the one-time question.
///
/// # Errors
/// `internal` with the sentence the window shows when an entry could not be written or removed.
#[tauri::command]
pub async fn send_to(
    host: State<'_, HostHandle>,
    request: vw_host::send_to::SendToRequest,
) -> Result<vw_host::send_to::SendToView, CoreError> {
    let host = host.get().await;
    tauri::async_runtime::spawn_blocking(move || host.send_to(request))
        .await
        .map_err(|error| CoreError::new(ErrorCode::Internal, error.to_string()))?
}

/// Reads or saves the General close switch; availability always includes a fresh tray-host check.
///
/// # Errors
/// The settings file could not be written.
#[tauri::command]
pub async fn desktop_settings(
    app: AppHandle,
    enabled: Option<bool>,
) -> Result<vw_host::tray::TrayView, String> {
    crate::tray::view(&app, enabled).await
}

/// Returns the Linux startup accessibility condition for the main window's retained notice.
/// Other systems have no such startup condition. The window receives only the condition, never the bus address.
#[allow(clippy::needless_pass_by_value)] // Tauri injects State by value.
#[tauri::command]
pub fn desktop_startup_accessibility_notice(
    notice: State<'_, crate::a11y_notice::A11yNoticeState>,
) -> Option<crate::a11y_notice::A11yNotice> {
    notice.0
}

/// Reads the native proxy lookup notice, or retries the current episode. The window cannot supply a URL.
#[tauri::command]
pub async fn proxy_lookup_notice(retry_id: Option<u64>) -> Option<ProxyLookupNotice> {
    use vw_netguard::upstream::lookup_notice;
    if let Some(id) = retry_id {
        lookup_notice::retry(id).await;
    }
    let notice = lookup_notice::current()?;
    Some(ProxyLookupNotice {
        id: notice.id,
        host: notice.host,
        can_turn_off: !vw_mistral::network::current()
            .proxy_route(Some(
                &vw_mistral::network::NetworkSettings::from_environment(),
            ))
            .forced(),
    })
}

/// The episode and destination host shown in the app window.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyLookupNotice {
    id: u64,
    host: String,
    can_turn_off: bool,
}

/// Connects window-close voice cleanup and the user's notification preference.
// Tauri injects AppHandle by value into commands.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn desktop_subscribe(app: AppHandle, closing: Channel<()>, notifications: bool) {
    crate::tray::subscribe(&app, closing, notifications);
}

/// A chat that uses the built-in browser, as the window lists it for the tray.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayChat {
    id: String,
    name: String,
}

/// Lists the chats using the built-in browser for the tray's tooltip and its Pause and Stop items, and connects the
/// channel that carries the person's picks back to the window (which carries them out with its own controls).
// Tauri injects AppHandle by value into commands.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn desktop_browser_use(
    app: AppHandle,
    chats: Vec<TrayChat>,
    actions: Channel<crate::tray::BrowserAction>,
) {
    let chats = chats
        .into_iter()
        .take(8)
        .map(|chat| (chat.id, chat.name))
        .collect();
    crate::tray::set_browser_use(&app, chats, actions);
}

/// Reports native window activation separately from document/child-view focus.
///
/// # Errors
/// The main window is unavailable or the channel cannot receive its initial state.
#[allow(clippy::needless_pass_by_value)] // Tauri injects AppHandle by value.
#[tauri::command]
pub fn desktop_focus_subscribe(app: AppHandle, focused: Channel<bool>) -> Result<(), String> {
    crate::window_focus::subscribe(&app, focused)
}

/// Moves the OS keyboard focus to the calling webview, the app's own content (the capability grants it to the main
/// webview only), out of a native page view beside one of its prompts. Nothing of the page is focused or read.
// Tauri injects the calling Webview by value into commands.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn desktop_focus_app(webview: tauri::Webview) -> Result<(), String> {
    webview.set_focus().map_err(|error| error.to_string())
}

/// Draws the main window's title bar dark or light like the app's theme (Windows; a no-op elsewhere). The web view's
/// `prefers-color-scheme` is not touched, so "follow the system theme" keeps reading the system.
// Tauri injects AppHandle by value into commands.
#[allow(clippy::needless_pass_by_value)]
#[cfg_attr(not(windows), allow(clippy::unnecessary_wraps))]
#[tauri::command]
pub fn desktop_title_bar(app: AppHandle, dark: bool) -> Result<(), String> {
    #[cfg(windows)]
    if let Some(window) = crate::main_window(&app) {
        let hwnd = window.hwnd().map_err(|e| e.to_string())?;
        vw_platform::set_title_bar_dark(hwnd.0 as isize, dark)?;
    }
    #[cfg(not(windows))]
    let _ = (app, dark);
    Ok(())
}

/// Explicit Quit, shared with the tray menu and the Debug API.
// Tauri injects AppHandle by value into commands.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub fn app_quit(app: AppHandle) {
    // Asks the person first while agent work runs; the Debug API can ask to quit but never answer the question.
    crate::quit_guard::request(&app, crate::quit_guard::End::Quit);
}

/// Reads or replaces ordinary UI preferences independently of the browser's sensitive profile.
///
/// # Errors
/// The existing settings file cannot be read or atomically written, or a key is not an ordinary preference.
#[tauri::command]
pub async fn desktop_preferences(
    app: AppHandle,
    update: Option<std::collections::BTreeMap<String, String>>,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let path = crate::startup::data_dir(&app)?.join("settings.json");
    tauri::async_runtime::spawn_blocking(move || vw_host::settings::ui_preferences(&path, update))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}
