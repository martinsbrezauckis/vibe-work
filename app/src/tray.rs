//! Native tray and close wiring. Decisions/persistence belong to vw-host; Linux host discovery to
//! vw-platform. Called from setup and window events; every Open path uses `reveal_main_window`.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager};
use vw_host::tray::{TrayPreferences, TrayView, WindowAction};
use vw_platform::Notifier;
use vw_vocabulary::texts;

pub(crate) const OPEN: &str = "open";
pub(crate) const RESTART: &str = "restart";
pub(crate) const QUIT: &str = "quit";
/// The tray's Restart item (only the tray says it; the shared vocabulary's sentences already say "Restart Vibe Work").
const RESTART_VIBE_WORK: &str = "Restart Vibe Work";
const MAIN_PAGE_LOAD_LIMIT: Duration = Duration::from_secs(30);

/// The tray menu's last items, in order (after Open and Feedback): Restart beside Quit. Both ask first while agent work
/// runs (`quit_guard`); Restart stops the app exactly as Quit does, then starts it again.
pub(crate) const END_ITEMS: [(&str, &str); 2] =
    [(RESTART, RESTART_VIBE_WORK), (QUIT, texts::QUIT_VIBE_WORK)];

pub(crate) struct TrayState {
    preferences: Mutex<TrayPreferences>,
    icon: AtomicBool,
    activation: ActivationGate,
    /// The tray host as the startup probe and the Linux host watch last saw it; Settings reads it without a bus probe.
    host: vw_platform::tray::HostCache,
    notifications: AtomicBool,
    pending_notice: AtomicBool,
    closing: Mutex<Option<tauri::ipc::Channel<()>>>,
    /// The chats using the built-in browser now (id, name) and where the window takes the person's tray picks.
    browser: Mutex<BrowserUse>,
}

#[derive(Default)]
struct BrowserUse {
    chats: Vec<(String, String)>,
    actions: Option<tauri::ipc::Channel<BrowserAction>>,
}

/// The tray item id that pauses browser access of every listed chat.
pub(crate) const BROWSER_PAUSE: &str = "browser-pause";
/// The prefix of the tray item id that stops one chat (followed by the chat id).
pub(crate) const BROWSER_STOP: &str = "browser-stop:";

/// A tray pick for a chat using the browser. The window carries it out with its own Pause and Stop, so the tray holds
/// no authority of its own and only names chats the window listed.
#[derive(Clone, serde::Serialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum BrowserAction {
    Pause { session_id: String },
    Stop { session_id: String },
}

/// When the tray icon is created at start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Creation {
    /// During setup, before the main window exists (macOS). On macOS 26 and later a status item is a system
    /// menu-bar scene: set up while the app finishes launching it is ready at once; created from a queued
    /// main-thread task instead, the system's scene setup waits on the main thread and can block it, so the window
    /// never paints and takes no input.
    AtSetup,
    /// After the main page's first Finished event, or after `MAIN_PAGE_LOAD_LIMIT` (Windows, Linux): a tray menu
    /// opened while the page loads would take the UI thread the page needs.
    AfterMainPage,
}

/// The creation time on `os` (`std::env::consts::OS`).
fn creation(os: &str) -> Creation {
    if os == "macos" {
        Creation::AtSetup
    } else {
        Creation::AfterMainPage
    }
}

/// A native menu needs the main page to finish loading before it can take the UI thread.
#[derive(Default)]
struct ActivationGate(AtomicBool);

impl ActivationGate {
    fn claim(&self, event: PageLoadEvent) -> bool {
        event == PageLoadEvent::Finished && self.claim_timeout()
    }

    fn claim_timeout(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }
}

/// Reveals even a window holding child webviews. macOS retains its regular Dock activation policy.
pub(crate) fn reveal_main_window<R: tauri::Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let Some(window) = crate::main_window(app) else {
        return Ok(());
    };
    window.unminimize()?;
    show(app, &window)?;
    #[cfg(target_os = "macos")]
    app.show()?;
    window.set_focus()?;
    #[cfg(not(target_os = "linux"))]
    crate::report_native_window_visibility(&window);
    Ok(())
}

/// Shows the main window and nothing inside it. On Linux, tao's `Window::show` is `gtk_widget_show_all`: it also
/// shows every child webview the preview engine hid with `gtk_widget_hide` (a Browser page of another chat or of a
/// closed panel), and GTK then draws that page over the app. So only the GTK toplevel is shown here; each child keeps
/// the visibility the preview engine gave it. Runs on the GTK main thread (at once when called there), queued before
/// the focus request that follows.
#[cfg(target_os = "linux")]
fn show<R: tauri::Runtime>(app: &AppHandle<R>, window: &tauri::Window<R>) -> tauri::Result<()> {
    use gtk::prelude::*;
    let window = window.clone();
    app.run_on_main_thread(move || match window.gtk_window() {
        Ok(native) => show_toplevel(native.upcast_ref()),
        Err(error) => tracing::warn!(%error, "the main window could not be shown"),
    })
}

#[cfg(not(target_os = "linux"))]
fn show<R: tauri::Runtime>(_app: &AppHandle<R>, window: &tauri::Window<R>) -> tauri::Result<()> {
    window.show()
}

/// Maps `window` without changing the visibility of its children (`gtk_widget_show`, never `show_all`).
#[cfg(target_os = "linux")]
fn show_toplevel(window: &gtk::Window) {
    use gtk::prelude::*;
    window.show();
}

#[cfg(all(test, target_os = "linux"))]
#[path = "tray_linux_tests.rs"]
mod linux_tests;

pub(crate) fn menu(app: &AppHandle, id: &str) -> Result<(), String> {
    match id {
        OPEN => reveal_main_window(app).map_err(|error| error.to_string()),
        "feedback" => {
            crate::feedback_entry::open(app);
            Ok(())
        }
        RESTART => {
            crate::quit_guard::request(app, crate::quit_guard::End::Restart);
            Ok(())
        }
        QUIT => {
            crate::quit_guard::request(app, crate::quit_guard::End::Quit);
            Ok(())
        }
        BROWSER_PAUSE => {
            for chat in browser_chats(app) {
                send_browser(app, BrowserAction::Pause { session_id: chat.0 });
            }
            Ok(())
        }
        other => match other.strip_prefix(BROWSER_STOP) {
            Some(session_id) if browser_chats(app).iter().any(|chat| chat.0 == session_id) => {
                send_browser(
                    app,
                    BrowserAction::Stop {
                        session_id: session_id.to_owned(),
                    },
                );
                Ok(())
            }
            // A stale item (the chat stopped using the browser meanwhile) does nothing.
            Some(_) => Ok(()),
            None => Err("unknown tray menu item".to_owned()),
        },
    }
}

fn browser_chats(app: &AppHandle) -> Vec<(String, String)> {
    app.state::<TrayState>()
        .browser
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .chats
        .clone()
}

fn send_browser(app: &AppHandle, action: BrowserAction) {
    let state = app.state::<TrayState>();
    let browser = state.browser.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(actions) = &browser.actions {
        let _ = actions.send(action);
    }
}

/// The window's list of chats using the built-in browser (every call replaces the last) and its channel for the
/// person's tray picks. The tooltip and the Pause and Stop items follow the list; without a tray nothing is drawn.
pub(crate) fn set_browser_use(
    app: &AppHandle,
    chats: Vec<(String, String)>,
    actions: tauri::ipc::Channel<BrowserAction>,
) {
    let state = app.state::<TrayState>();
    {
        let mut browser = state.browser.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = browser.chats != chats;
        browser.actions = Some(actions);
        if !changed {
            return;
        }
        browser.chats = chats;
    }
    if !state.icon.load(Ordering::Acquire) {
        return;
    }
    let app = app.clone();
    let dispatch = app.clone();
    if let Err(error) = dispatch.run_on_main_thread(move || render_browser_use(&app)) {
        tracing::warn!(%error, "tray browser items were not updated");
    }
}

/// The tooltip text: the browser line while chats use the browser, else the plain name.
fn tooltip_of(chats: &[(String, String)]) -> String {
    let names: Vec<&str> = chats.iter().map(|chat| chat.1.as_str()).collect();
    vw_host::tray::browser_tooltip(&names).unwrap_or_else(|| "Vibe Work".to_owned())
}

/// Quits as Quit does (the host shuts down at exit), then starts the app again (after `quit_guard`'s question). The restart mark lets the new process
/// wait for this one's data-folder lock instead of calling the folder "already running".
pub(crate) fn restart(app: &AppHandle) {
    match crate::startup::data_dir(app) {
        Ok(data) => {
            if let Err(error) = vw_host::instance::mark_restart(&data) {
                tracing::warn!(%error, "restart mark not written");
            }
        }
        Err(error) => tracing::warn!(%error, "restart mark not written: no data folder"),
    }
    // Linux (the AppImage): as for an update's restart, the new process must not inherit the old image's mount
    // keep-alive descriptor.
    #[cfg(target_os = "linux")]
    {
        let changed = vw_platform::stop_descriptor_inheritance();
        tracing::info!(changed, "restart: inherited descriptors closed");
    }
    app.request_restart();
}

pub(crate) fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let path = crate::startup::data_dir(app)?.join("settings.json");
    app.manage(TrayState {
        preferences: Mutex::new(TrayPreferences::load(&path)),
        icon: AtomicBool::new(false),
        activation: ActivationGate::default(),
        host: vw_platform::tray::HostCache::default(),
        notifications: AtomicBool::new(false),
        pending_notice: AtomicBool::new(false),
        closing: Mutex::new(None),
        browser: Mutex::new(BrowserUse::default()),
    });
    if creation(std::env::consts::OS) == Creation::AtSetup {
        // Claimed now: the main page's load events then create nothing more.
        app.state::<TrayState>().activation.claim_timeout();
        activate(app);
        return Ok(());
    }
    // If WebView2 reports no finished page, keep a Quit route once its load has had time to
    // recover. Dispatch through the UI loop so tray creation never interrupts window setup.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(MAIN_PAGE_LOAD_LIMIT).await;
        if app.state::<TrayState>().activation.claim_timeout() {
            queue_activation(&app);
        }
    });
    Ok(())
}

/// Runs only after the main page has loaded. Queueing on the UI loop lets window construction return first.
/// On macOS the tray already exists from setup (`Creation::AtSetup`) and this does nothing.
pub(crate) fn main_page_event(app: &AppHandle, event: PageLoadEvent) {
    if !app.state::<TrayState>().activation.claim(event) {
        return;
    }
    queue_activation(app);
}

fn queue_activation(app: &AppHandle) {
    let app = app.clone();
    let dispatch = app.clone();
    if let Err(error) = dispatch.run_on_main_thread(move || {
        activate(&app);
    }) {
        tracing::warn!(%error, "tray could not be queued; closing the window will quit");
    }
}

fn activate(app: &AppHandle) {
    if !tauri::async_runtime::block_on(vw_platform::tray::host_available()) {
        return;
    }
    // AppIndicator dlopens its library and panics if it is missing; that must leave a usable window.
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build(app)));
    if !matches!(built, Ok(Ok(()))) {
        tracing::warn!("tray could not be created; closing the window will quit");
        return;
    }
    let state = app.state::<TrayState>();
    state.host.update(true);
    state.icon.store(true, Ordering::Release);
    #[cfg(target_os = "linux")]
    {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            vw_platform::tray::watch_host(move |host| {
                if app.state::<TrayState>().host.update(host)
                    && let Some(events) = app
                        .try_state::<vw_host::HostHandle>()
                        .and_then(|handle| handle.try_get())
                {
                    events.tray_host(host);
                }
                if let Some(window) = crate::main_window(&app)
                    && vw_host::tray::must_reveal(window.is_visible().unwrap_or(true), host)
                {
                    let _ = reveal_main_window(&app);
                }
            })
            .await;
        });
    }
}

/// The Linux menu: Open, the browser items while chats use the browser, Feedback, then Restart and Quit.
#[cfg(target_os = "linux")]
fn linux_actions(
    app: &AppHandle,
    chats: &[(String, String)],
) -> Vec<vw_platform::tray::indicator::OwnedMenuAction> {
    let open = app.clone();
    let mut actions: Vec<vw_platform::tray::indicator::OwnedMenuAction> = vec![(
        texts::OPEN_VIBE_WORK.to_owned(),
        Box::new(move || {
            let _ = reveal_main_window(&open);
        }),
    )];
    if !chats.is_empty() {
        let pause = app.clone();
        actions.push((
            vw_host::tray::PAUSE_BROWSER.to_owned(),
            Box::new(move || {
                let _ = menu(&pause, BROWSER_PAUSE);
            }),
        ));
        for (id, name) in chats {
            let stop = app.clone();
            let id = format!("{BROWSER_STOP}{id}");
            actions.push((
                vw_host::tray::stop_chat_label(name),
                Box::new(move || {
                    let _ = menu(&stop, &id);
                }),
            ));
        }
    }
    {
        let feedback = app.clone();
        actions.push((
            crate::feedback_entry::LABEL.to_owned(),
            Box::new(move || crate::feedback_entry::open(&feedback)),
        ));
    }
    let restart = app.clone();
    actions.push((
        END_ITEMS[0].1.to_owned(),
        Box::new(move || crate::quit_guard::request(&restart, crate::quit_guard::End::Restart)),
    ));
    let quit = app.clone();
    actions.push((
        END_ITEMS[1].1.to_owned(),
        Box::new(move || crate::quit_guard::request(&quit, crate::quit_guard::End::Quit)),
    ));
    actions
}

#[cfg(target_os = "linux")]
fn build(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let normal = tauri::include_image!("icons/tray-linux.png");
    let marked =
        vw_host::attention::tray(normal.rgba(), normal.width(), normal.height(), false, true);
    let actions = linux_actions(app, &browser_chats(app));
    vw_platform::tray::indicator::create(
        &crate::startup::data_dir(app)?.join("tray"),
        include_bytes!("../icons/tray-linux.png"),
        (&marked, normal.width(), normal.height()),
        actions,
    )
    .map_err(Into::into)
}

/// Redraws the tooltip and the browser items from the current list (GTK's main thread).
#[cfg(target_os = "linux")]
fn render_browser_use(app: &AppHandle) {
    let chats = browser_chats(app);
    vw_platform::tray::indicator::update(&tooltip_of(&chats), linux_actions(app, &chats));
}

/// The Windows and macOS menu: Open, the browser items while chats use the browser, Feedback, then Restart and Quit.
#[cfg(not(target_os = "linux"))]
fn tauri_menu(
    app: &AppHandle,
    chats: &[(String, String)],
) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    let open = MenuItem::with_id(app, OPEN, texts::OPEN_VIBE_WORK, true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open])?;
    if !chats.is_empty() {
        menu.append(&MenuItem::with_id(
            app,
            BROWSER_PAUSE,
            vw_host::tray::PAUSE_BROWSER,
            true,
            None::<&str>,
        )?)?;
        for (id, name) in chats {
            menu.append(&MenuItem::with_id(
                app,
                format!("{BROWSER_STOP}{id}"),
                vw_host::tray::stop_chat_label(name),
                true,
                None::<&str>,
            )?)?;
        }
    }
    menu.append(&MenuItem::with_id(
        app,
        "feedback",
        crate::feedback_entry::LABEL,
        true,
        None::<&str>,
    )?)?;
    menu.append(&separator)?;
    for (id, label) in END_ITEMS {
        menu.append(&MenuItem::with_id(app, id, label, true, None::<&str>)?)?;
    }
    Ok(menu)
}

/// Redraws the tooltip and the browser items from the current list.
#[cfg(not(target_os = "linux"))]
fn render_browser_use(app: &AppHandle) {
    let chats = browser_chats(app);
    let Some(tray) = app.tray_by_id("main") else {
        return;
    };
    let _ = tray.set_tooltip(Some(tooltip_of(&chats)));
    match tauri_menu(app, &chats) {
        Ok(menu) => {
            let _ = tray.set_menu(Some(menu));
        }
        Err(error) => tracing::warn!(%error, "tray menu was not rebuilt"),
    }
}

#[cfg(not(target_os = "linux"))]
fn build(app: &AppHandle) -> tauri::Result<()> {
    use tauri::tray::TrayIconBuilder;
    let menu = tauri_menu(app, &browser_chats(app))?;
    #[cfg(windows)]
    let icon = tauri::include_image!("icons/tray-windows.ico");
    #[cfg(target_os = "macos")]
    let icon = tauri::include_image!("icons/tray-template@2x.png");
    #[cfg(not(any(windows, target_os = "macos")))]
    let icon = tauri::include_image!("icons/tray-linux.png");
    let builder = TrayIconBuilder::with_id("main");
    // macOS draws the icon as a template (the menu bar recolours it); Windows shows it as it is.
    #[cfg(target_os = "macos")]
    let builder = builder.icon_templated(icon);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.icon(icon);
    let builder = builder
        .tooltip(tooltip_of(&browser_chats(app)))
        .menu(&menu)
        // Windows and macOS: a left click brings the window back at once (as the Dock and the taskbar do); the menu is on the
        // right click. Linux tray hosts mostly show the menu on any click, so it keeps the menu there.
        .show_menu_on_left_click(cfg!(not(any(windows, target_os = "macos"))))
        .on_menu_event(|app, event| {
            let _ = self::menu(app, event.id.as_ref());
        });
    #[cfg(any(windows, target_os = "macos"))]
    let builder = builder.on_tray_icon_event(|tray, event| {
        use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        ) {
            let _ = reveal_main_window(tray.app_handle());
        }
    });
    builder.build(app)?;
    Ok(())
}

pub(crate) async fn view(app: &AppHandle, enabled: Option<bool>) -> Result<TrayView, String> {
    let state = app.state::<TrayState>();
    // Linux: the host watch's answer (it re-probes every second and on the watcher's signals), not a bus probe per
    // call. Other platforms answer at once.
    let host = if cfg!(target_os = "linux") {
        state.host.get()
    } else {
        vw_platform::tray::host_available().await
    };
    let mut preferences = state
        .preferences
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(enabled) = enabled {
        preferences
            .set_enabled(enabled)
            .map_err(|error| error.to_string())?;
    }
    Ok(TrayView {
        enabled: preferences.enabled(),
        available: host && state.icon.load(Ordering::Acquire),
    })
}

pub(crate) fn subscribe(app: &AppHandle, closing: tauri::ipc::Channel<()>, notifications: bool) {
    let state = app.state::<TrayState>();
    state.notifications.store(notifications, Ordering::Release);
    *state.closing.lock().unwrap_or_else(PoisonError::into_inner) = Some(closing);
    first_notice(app);
}

pub(crate) fn close(window: &tauri::Window, api: &tauri::CloseRequestApi) {
    let app = window.app_handle();
    let Some(state) = app.try_state::<TrayState>() else {
        return;
    };
    let enabled = state
        .preferences
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .enabled();
    // Check on every close, including a host lost since startup. An absent icon never loads its library.
    let icon = state.icon.load(Ordering::Acquire);
    let host =
        enabled && icon && tauri::async_runtime::block_on(vw_platform::tray::host_available());
    if !vw_host::tray::hides(WindowAction::Close, enabled, icon, host) {
        // This close ends the app: while agent work runs the person is asked first.
        crate::quit_guard::hold_close(window, api);
        return;
    }
    api.prevent_close();
    if let Some(closing) = state
        .closing
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        let _ = closing.send(());
    }
    if let Err(error) = window.hide() {
        tracing::warn!(%error, "window could not hide");
        return;
    }
    #[cfg(not(target_os = "linux"))]
    crate::report_native_window_visibility(window);
    let first = state
        .preferences
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .first_hide();
    if matches!(first, Ok(true)) {
        state.pending_notice.store(true, Ordering::Release);
    }
    // Hide is queued by the runtime. Query visibility from a worker after the event handler
    // returns, so an already-subscribed UI gets its notice after the queued hide takes effect.
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || first_notice(&app));
}

/// A close can precede the webview's subscription. Wait for its actual notification preference,
/// then consume the notice only while hidden; a fast reopen must never get a hidden-mode banner.
fn first_notice(app: &AppHandle) {
    let state = app.state::<TrayState>();
    if !state.pending_notice.load(Ordering::Acquire)
        || state
            .closing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none()
        || crate::main_window(app).is_none_or(|window| window.is_visible().unwrap_or(true))
    {
        return;
    }
    if !state.pending_notice.swap(false, Ordering::AcqRel)
        || !state.notifications.load(Ordering::Acquire)
    {
        return;
    }
    let app = app.clone();
    // OS calls and notification actions never block the UI thread.
    std::thread::spawn(move || {
        let notifier = crate::notifications::notifier(&app, !crate::startup::DEV_BUILD);
        #[cfg(target_os = "macos")]
        let body = texts::TRAY_NOTICE_MAC;
        #[cfg(not(target_os = "macos"))]
        let body = texts::TRAY_NOTICE;
        let click = app.clone();
        let _ = notifier.show(
            vw_platform::NotificationRequest {
                title: texts::TRAY_NOTICE_TITLE.to_owned(),
                body: body.to_owned(),
            },
            Box::new(move || {
                let _ = reveal_main_window(&click);
            }),
        );
    });
}

#[cfg(test)]
mod tests {
    /// PREDICT: A tray activation before the main page finishes must be refused, and a repeated
    /// finish must not create a second menu. The window still needs the UI thread while it loads.
    #[test]
    fn tray_activation_waits_for_main_page() {
        use tauri::webview::PageLoadEvent;

        let gate = super::ActivationGate::default();
        assert!(!gate.claim(PageLoadEvent::Started));
        assert!(gate.claim(PageLoadEvent::Finished));
        assert!(!gate.claim(PageLoadEvent::Finished));
    }

    /// PREDICT: A failed main page load still leaves a Quit path after the startup limit.
    #[test]
    fn tray_activation_falls_back_when_page_never_finishes() {
        use tauri::webview::PageLoadEvent;

        let gate = super::ActivationGate::default();
        assert!(!gate.claim(PageLoadEvent::Started));
        assert!(gate.claim_timeout());
        assert!(!gate.claim(PageLoadEvent::Finished));
        assert!(!gate.claim_timeout());

        let loaded = super::ActivationGate::default();
        assert!(loaded.claim(PageLoadEvent::Finished));
        assert!(!loaded.claim_timeout());
    }

    /// PREDICT: macOS creates its tray icon during setup, before the main window loads. A status item
    /// created later from a queued main-thread task makes the system's menu-bar scene setup wait on the main
    /// thread (about a second on every start, and sometimes without end: the window never paints and takes no
    /// input). Windows and Linux keep the creation after the main page has loaded.
    #[test]
    fn macos_creates_the_tray_during_setup_other_systems_after_the_main_page() {
        use super::Creation;

        assert_eq!(super::creation("macos"), Creation::AtSetup);
        assert_eq!(super::creation("windows"), Creation::AfterMainPage);
        assert_eq!(super::creation("linux"), Creation::AfterMainPage);
    }

    /// Restart sits beside Quit at the end of the tray menu, worded as the owner chose, on every system.
    #[test]
    fn the_tray_offers_restart_beside_quit() {
        assert_eq!(
            super::END_ITEMS,
            [
                ("restart", "Restart Vibe Work"),
                ("quit", vw_vocabulary::texts::QUIT_VIBE_WORK)
            ]
        );
    }
}
