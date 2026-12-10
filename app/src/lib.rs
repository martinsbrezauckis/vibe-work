//! Vibe Work Tauri application: thin wiring only.
//!
//! Depends on: tauri, `vw-host` (all behaviour: core, Debug API, event forwarding, UI-control
//! broker, navigation policy). Called by: `main.rs`.
//! Invariants:
//! - Linux: the accessibility bus check ([`vw_platform::a11y_bus`]) runs first, before GTK starts; it turns
//!   GTK's accessibility bridge off for the run only when the advertised bus refuses this process,
//!   and gives the main window the condition for one retained bell notice.
//! - The dialog plugin is registered for Rust's own use only: no capability grants it to the webview.
//! - No logic here: commands forward to [`vw_host::Host`], and the
//!   navigation hook forwards to [`vw_host::navigation::navigation_allowed`].
//! - The window opens before Vibe is ready; the host starts in the background and commands wait
//!   for it ([`vw_host::HostHandle`]).
//! - File paths reach the core only from the native picker; a drop on the composer sends the
//!   dropped files' bytes, never a path (Tauri's own drop handler is disabled). "Send to Vibe Work"
//!   (`send_to.rs`, `instance.rs`) gives the window the absolute paths another program handed over, for reference
//!   chips the user sends or removes; the core does not read them.
//! - The main window is a trusted surface: it may only navigate within the app's own
//!   origin, and it may not open other windows. Its only web permission is the microphone, for dictation
//!   (`vw_host::media`); every other permission request is refused.
//!   Preview webviews live inside it as children with no capability (`capabilities/main.json` names
//!   the `main` webview only) and their own navigation policy.
//! - The updater plugin is registered only when the build carries an accepted update channel
//!   (`updater.rs`); user builds then check after start and every 24 hours and follow the update policy (always a
//!   notification; download in the background unless `settings.json` says `autoDownload: false`; install and
//!   restart only after the user's agreement, `vw_host::update_flow`). The plugin is for Rust's own use: no
//!   capability grants it to the webview, which reaches the flow only through the `update_*` commands.

// The e2e runs' in-page channel is for debug test builds only (vw-debug-api refuses it too).
#[cfg(all(feature = "e2e-script", not(debug_assertions)))]
compile_error!(
    "the e2e-script feature is for debug test builds only; it must never be in a release build"
);

mod a11y_notice;
mod attention;
mod browser_video;
mod commands;
mod cut_desktop;
mod dialog_plugin;
mod dialogs;
mod feedback_entry;
mod hand_over_commands;
mod in_front;
mod install_notice;
mod instance;
mod live_profile;
#[cfg(target_os = "macos")]
mod mac_menu;
mod notifications;
mod page_crash;
mod picked_files;
mod quit_guard;
#[cfg(target_os = "macos")]
mod send_to;
mod setup;
mod start_watch;
mod startup;
mod startup_market;
mod tray;
mod updater;
mod window_api;
mod window_focus;

use tauri::webview::{PageLoadEvent, PermissionResponse};
use tauri::{Manager, RunEvent};
#[cfg(not(target_os = "linux"))]
use vw_core_api::{Command, PreviewRequest};
use vw_host::HostHandle;
use vw_host::navigation::navigation_allowed;

/// The main window's label.
pub(crate) const MAIN_WINDOW: &str = "main";

/// The main window, whatever webviews it holds. Tauri's `get_webview_window("main")` finds it only while the main
/// webview is its only webview (tauri 2.12 `Window::is_webview_window`): with a preview or Browser page open as a
/// child it returns `None`, and its callers did nothing (a notification click left the window minimized, a second
/// launch could not focus it, confirmations lost their owner window, Read aloud reported the window hidden).
pub(crate) fn main_window<R: tauri::Runtime, M: Manager<R>>(app: &M) -> Option<tauri::Window<R>> {
    app.get_window(MAIN_WINDOW)
}

fn main_permission(kind: &str) -> PermissionResponse {
    let granted = vw_host::media::main_window_grants(kind);
    tracing::info!(%kind, granted, "main window permission request");
    if granted {
        PermissionResponse::Allow
    } else {
        PermissionResponse::Deny
    }
}

/// Keeps the main webview on the app's own origin: a refused navigation never happens. Plugin navigation hooks run
/// for every webview (tauri `manager/webview.rs`), so the decision is per label: `main` gets the app-origin policy,
/// a preview webview is decided by its own handler (the preview's URL policy), any other label is
/// refused. Each main-document load resets child placements before new window commands may place them, and the
/// placements of commands the replaced document started place nothing after that reset.
fn navigation_guard() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("navigation-guard")
        .on_navigation(|webview, url| match webview.label() {
            "main" => navigation_allowed(url, startup::DEV_BUILD),
            label => vw_preview::is_preview_label(label),
        })
        .on_page_load(|webview, payload| {
            if webview.label() == MAIN_WINDOW {
                if payload.event() == PageLoadEvent::Started {
                    let host = webview.app_handle().state::<HostHandle>();
                    host.main_ui_load_started(&tauri::async_runtime::handle().inner().clone());
                    #[cfg(all(windows, target_arch = "x86_64"))]
                    if navigation_allowed(payload.url(), startup::DEV_BUILD) {
                        cut_desktop::publish_document(webview, &host);
                    }
                }
                tray::main_page_event(webview.app_handle(), payload.event());
            }
        })
        .build()
}

/// Files dropped on the window: the OS gives the paths to Rust; they go straight to the
/// core, which tells the UI (`documentsAdded`). The webview never sees a path.
/// NOT ACTIVE: the window config sets `dragDropEnabled: false` (Tauri's handler swallowed every OLE drop
/// on Windows), so Tauri never sends this event; drops reach the composer's HTML drop, which routes each file by
/// type (`ui/src/features/files/drop.ts`: pictures inline, everything else `documents addDropped`).
/// Kept for the day the Tauri drop is turned back on (then both paths must not add the same file twice).
fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    if window.label() == MAIN_WINDOW
        && let tauri::WindowEvent::Focused(focused) = event
    {
        window_focus::report(window, *focused);
    }
    if window.label() == MAIN_WINDOW
        && let tauri::WindowEvent::CloseRequested { api, .. } = event
    {
        tray::close(window, api);
    }
    #[cfg(not(target_os = "linux"))]
    if window.label() == "main"
        && matches!(
            event,
            tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Focused(_)
        )
    {
        report_native_window_visibility(window);
    }
    if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event
        && window.label() == "main"
        && !paths.is_empty()
    {
        let host = window.app_handle().state::<HostHandle>().inner().clone();
        let paths = paths.clone();
        tauri::async_runtime::spawn(async move {
            let host = host.get().await;
            if let Err(error) = host
                .add_documents(paths, vw_core_api::DocumentSource::Drop)
                .await
            {
                tracing::warn!(%error, "dropped files were not added");
            }
        });
    }
}

/// Sends native minimize/show changes to the core; the document's visibility report cannot see every OS transition.
#[cfg(not(target_os = "linux"))]
pub(crate) fn report_native_window_visibility<R: tauri::Runtime>(window: &tauri::Window<R>) {
    let (Ok(minimized), Ok(visible)) = (window.is_minimized(), window.is_visible()) else {
        return;
    };
    let host = window.app_handle().state::<HostHandle>().inner().clone();
    tauri::async_runtime::spawn(async move {
        let _ = host
            .get()
            .await
            .execute(Command::Preview {
                request: PreviewRequest::NativeWindowVisibility {
                    visible: visible && !minimized,
                },
            })
            .await;
    });
}

fn initialize_process() -> Option<a11y_notice::A11yNotice> {
    // Windows, first, before any WebView2 environment exists: the WebView2 loader's own variables (which anything
    // running as the user can set with `setx`, and which could take previews off the network guard's proxy) are
    // removed from this process; admin policies stay in force.
    #[cfg(windows)]
    let webview2_env = vw_platform::webview2_env::remove_loader_variables();
    // First, before GTK starts and before any thread exists: the check may set `NO_AT_BRIDGE` for this run.
    #[cfg(target_os = "linux")]
    let a11y_bus = vw_platform::a11y_bus::check_accessibility_bus();
    // Logs go to stderr; the filter comes from RUST_LOG. Secrets are never logged by the crates
    // underneath (they redact at the source), so no filtering is needed here. A RUST_LOG that cannot be read
    // falls back to info and says so (otherwise the asked-for debug lines are missing without a word).
    let (filter, unreadable) = match tracing_subscriber::EnvFilter::try_from_default_env() {
        Ok(filter) => (filter, None),
        Err(error) => (
            tracing_subscriber::EnvFilter::new("info"),
            std::env::var("RUST_LOG")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|_| error.to_string()),
        ),
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
    if let Some(error) = unreadable {
        tracing::warn!(%error, "RUST_LOG could not be read; logging at info");
    }
    #[cfg(target_os = "linux")]
    log_a11y_bus(&a11y_bus);
    #[cfg(target_os = "linux")]
    let accessibility_notice = a11y_notice::notice_for_check(&a11y_bus);
    // Names only, never values (a value can carry a path or a switch the user set).
    #[cfg(windows)]
    if !webview2_env.removed.is_empty() {
        tracing::info!(removed = ?webview2_env.removed, "WebView2 loader variables removed from this process (previews keep the network guard's proxy)");
    } else if !webview2_env.kept.is_empty() {
        tracing::warn!(kept = ?webview2_env.kept, "WebView2 loader variables kept (VW_DEV_KEEP_WEBVIEW2_ENV, development build)");
    }
    // The core will hold the Mistral key in memory: no core dumps, and on Linux
    // no ptrace or /proc reads by other same-user processes.
    let hardening = vw_platform::harden_process();
    tracing::info!(?hardening, "process hardening");
    #[cfg(target_os = "linux")]
    {
        accessibility_notice
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Logs the accessibility bus check: one warning when the bridge is off for this run.
#[cfg(target_os = "linux")]
fn log_a11y_bus(check: &vw_platform::a11y_bus::A11yBusCheck) {
    use vw_platform::a11y_bus::BusState;
    let elapsed_us = check.elapsed.as_micros();
    let reason = match &check.state {
        BusState::Refused(reason) => reason.as_str(),
        BusState::NoAnswer => "no answer in time",
        _ => "",
    };
    if check.bridge_turned_off {
        tracing::warn!(
            reason,
            elapsed_us,
            "accessibility is off for this run: the desktop's accessibility service did not answer, so screen \
             readers cannot reach Vibe Work until that service or the desktop session is restarted"
        );
    } else if check.left_on_threads {
        tracing::warn!(
            reason,
            elapsed_us,
            "the desktop's accessibility service did not answer; accessibility was left on"
        );
    } else {
        tracing::debug!(state = ?check.state, elapsed_us, "accessibility bus check");
    }
}

/// The bridge commands the window may call (`build.rs` lists the same names; `capabilities/main.json` grants them).
fn bridge_commands() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        commands::core_execute,
        cut_desktop::desktop_shellx_cut,
        cut_desktop::desktop_shellx_cut_connector,
        commands::desktop_settings,
        commands::desktop_preferences,
        commands::desktop_startup_accessibility_notice,
        commands::proxy_lookup_notice,
        attention::desktop_attention,
        commands::desktop_subscribe,
        commands::desktop_browser_use,
        commands::desktop_focus_subscribe,
        commands::app_quit,
        commands::desktop_focus_app,
        commands::desktop_title_bar,
        commands::core_subscribe,
        commands::browser_video_subscribe,
        commands::browser_video_reply,
        commands::ui_control_next,
        commands::ui_control_reply,
        commands::debug_api_set,
        commands::cli_sharing,
        commands::debug_api_token_item,
        commands::host_subscribe,
        commands::pick_folder,
        commands::pick_documents,
        commands::pick_attachments,
        commands::pick_certificate,
        commands::pick_library_files,
        commands::export_page,
        commands::export_session,
        commands::save_picture,
        commands::reveal_folder,
        commands::open_link,
        commands::open_mail_link,
        commands::open_config_file,
        commands::open_vault_folder,
        commands::notify_session,
        commands::dismiss_notification,
        commands::show_prompt,
        commands::terminal_attach,
        commands::terminal_ack,
        commands::terminal_detach,
        commands::update_subscribe,
        commands::update_off_reason,
        commands::update_check,
        commands::update_download,
        commands::update_install,
        commands::update_set_auto_download,
        commands::update_open_release_page,
        hand_over_commands::hand_over_subscribe,
        hand_over_commands::hand_over_take,
        commands::send_to,
    ]
}

/// Builds the Tauri application and runs it until the last window closes.
///
/// # Errors
///
/// Returns Tauri's error when the runtime cannot start (for example no display is available) or
/// the embedded context is invalid. The caller reports it and exits non-zero.
pub fn run() -> tauri::Result<()> {
    let accessibility_notice = initialize_process();
    #[cfg(feature = "e2e-script")]
    tracing::warn!(
        "test build: the Debug API's /e2e/script channel is compiled in; not for everyday use"
    );
    let handle = HostHandle::new();
    let Some((context, hand_over)) = instance::context() else {
        return Ok(());
    };
    let updater = updater::plugin_if_configured(context.config());
    let update_checks = updater.is_some();
    let updates_refused = updater::refusal(context.config().plugins.0.get("updater"));
    let mut builder = tauri::Builder::default()
        .plugin(navigation_guard())
        .plugin(dialog_plugin::init());
    // Raw device events are unused. On Windows, the foreground raw keyboard registration can bypass the
    // low-level keyboard hook that blocks the person's input in a browser view the agent controls.
    #[cfg(windows)]
    {
        builder = builder.device_event_filter(tauri::DeviceEventFilter::Always);
    }
    if let Some(plugin) = updater {
        builder = builder.plugin(plugin);
    }
    // macOS: a webview's page process that ended. The main window is reloaded and the person told; a preview is
    // reloaded once and asked about when it ends again soon (page_crash). This hook replaces Tauri's own silent
    // reload for every webview.
    #[cfg(target_os = "macos")]
    {
        builder = builder.on_web_content_process_terminate(|webview| {
            if webview.label() == MAIN_WINDOW {
                page_crash::crashed(webview.app_handle(), vw_webview::PageCrash::Ended);
            } else {
                page_crash::preview_crashed(webview);
            }
        });
    }
    // macOS: Cmd+Q and the app menu's Quit ask about running work like the tray's Quit (see mac_menu).
    #[cfg(target_os = "macos")]
    {
        builder = builder
            .menu(mac_menu::build)
            .on_menu_event(|app, event| mac_menu::on_event(app, &event));
    }
    let app = builder
        .manage(handle.clone())
        .manage(a11y_notice::A11yNoticeState(accessibility_notice))
        .manage(browser_video::BrowserVideo::default())
        .manage(window_focus::WindowFocus::default())
        .manage(updater::UpdatesHandle::default())
        .manage(updates_refused)
        .manage(updater::VibeSlot::default())
        .invoke_handler(bridge_commands())
        .on_window_event(on_window_event)
        .setup(move |app| {
            quit_guard::take_from_pages(app.handle());
            if let Err(error) = setup::start(app, &handle, hand_over, update_checks) {
                // Tauri panics if this callback returns Err, including across AppKit's event callback.
                vw_platform::startup_error::show(&error.to_string());
                app.handle().exit(1);
            } else {
                // After the main window exists: the notice is a dialog over it.
                #[cfg(not(windows))]
                install_notice::check(app.handle());
                // The start after a restart from a stuck start says so (once).
                start_watch::notice(app.handle());
            }
            // Setup is over: the UI thread can answer the start watch from here (it cannot while this runs).
            start_watch::setup_finished(app.handle());
            Ok(())
        })
        .build(context)?;
    app.run(move |app_handle, event| {
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen { .. } = event {
            let _ = tray::reveal_main_window(app_handle);
            // An agent's question waiting in a window of its own comes forward over the main window just shown (queued
            // after the reveal's own main-thread work).
            let _ = app_handle.run_on_main_thread(|| {
                let _ = vw_platform::confirm_window::raise_shown();
            });
        }
        // An exit the OS requests for the person asks first while agent work runs (Quit's question).
        if let RunEvent::ExitRequested { code, api, .. } = &event {
            quit_guard::hold_exit(app_handle, *code, api);
        }
        // On this (UI) thread, bounded even when a runtime task waits for this thread (`vw_host::exit`).
        if let RunEvent::Exit = event
            && let Some(host) = app_handle.state::<HostHandle>().try_get()
        {
            host.shutdown_at_exit(
                tauri::async_runtime::handle().inner(),
                vw_host::exit::EXIT_LIMIT,
            );
        }
    });
    Ok(())
}

// The test builds a mock Tauri app. On Windows that pulls code into the test program which needs the common-controls
// v6 manifest, and Windows then refuses to start the whole test program (STATUS_ENTRYPOINT_NOT_FOUND), so
// `cargo test --workspace` would fail there. The window lookup is the same Tauri code on every system.
#[cfg(all(test, not(windows)))]
mod tests {
    use tauri::{
        LogicalPosition, LogicalSize, Manager, WebviewBuilder, WebviewUrl, WebviewWindowBuilder,
    };

    #[cfg(target_os = "linux")]
    #[test]
    fn broken_accessibility_service_becomes_a_startup_notice() {
        use vw_platform::a11y_bus::{A11yBusCheck, BusState};

        let check = A11yBusCheck {
            state: BusState::Refused("dead socket".to_owned()),
            bridge_turned_off: true,
            left_on_threads: false,
            elapsed: std::time::Duration::ZERO,
        };
        assert_eq!(
            crate::a11y_notice::notice_for_check(&check),
            Some(crate::a11y_notice::A11yNotice::Off)
        );
        let working = A11yBusCheck {
            state: BusState::Registered,
            bridge_turned_off: false,
            ..check
        };
        assert_eq!(crate::a11y_notice::notice_for_check(&working), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unanswered_service_left_on_threads_becomes_a_cautious_notice() {
        use vw_platform::a11y_bus::{A11yBusCheck, BusState};

        let check = A11yBusCheck {
            state: BusState::NoAnswer,
            bridge_turned_off: false,
            left_on_threads: true,
            elapsed: std::time::Duration::ZERO,
        };
        assert_eq!(
            crate::a11y_notice::notice_for_check(&check),
            Some(crate::a11y_notice::A11yNotice::Unavailable)
        );
    }

    /// A preview or Browser page is a child webview of the main window: the window must still be found then.
    #[test]
    fn the_main_window_is_found_while_it_holds_a_child_webview() {
        let app = tauri::test::mock_app();
        let main = WebviewWindowBuilder::new(&app, crate::MAIN_WINDOW, WebviewUrl::default())
            .build()
            .expect("the main window");
        assert!(crate::main_window(app.handle()).is_some());
        main.as_ref()
            .window()
            .add_child(
                WebviewBuilder::new("preview", WebviewUrl::default()),
                LogicalPosition::new(0.0, 0.0),
                LogicalSize::new(10.0, 10.0),
            )
            .expect("a child webview");
        // Tauri's own lookup loses the window here (the regression this helper fixes) ...
        assert!(app.get_webview_window(crate::MAIN_WINDOW).is_none());
        // ... the helper keeps finding it.
        assert!(crate::main_window(app.handle()).is_some());
    }
}
