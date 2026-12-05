//! Main-thread startup wiring: instance, tray, host and main webview creation.
//! Depends on Tauri and the app adapters; called by lib's setup hook, which reports errors before exiting.
//! The caller must consume failures: returning them to Tauri would panic inside its event loop.

#[cfg(target_os = "linux")]
mod linux_visibility;
mod placement;

use tauri::webview::NewWindowResponse;
use tauri::{
    LogicalSize, Manager, PhysicalPosition, PhysicalSize, WebviewWindow, WebviewWindowBuilder,
};
use vw_host::HostHandle;
use vw_host::hand_over::HandOver;

use crate::{dialogs, instance, live_profile, main_permission, startup, tray, updater};

pub(crate) fn start(
    app: &mut tauri::App,
    handle: &HostHandle,
    hand_over: Option<HandOver>,
    update_checks: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if !instance::admit(app, hand_over)? {
        return Ok(());
    }
    // Before the window exists: a start whose window never comes up is reloaded or restarted, never left silent.
    crate::start_watch::start(app.handle());
    #[cfg(target_os = "macos")]
    crate::feedback_entry::setup(app.handle())?;
    tray::setup(app.handle())?;
    let live_root = live_profile::root()?;
    let confirmer = dialogs::native_confirmer(app.handle().clone());
    if update_checks && let Ok(data) = startup::data_dir(app.handle()) {
        updater::start(
            app.handle(),
            &app.state::<updater::UpdatesHandle>(),
            data,
            startup::DEV_BUILD,
        );
    }
    handle.start_in_background(
        &tauri::async_runtime::handle().inner().clone(),
        startup::host_config(app.handle(), confirmer),
    );
    let video_host = handle.clone();
    let video_bridge = app
        .state::<crate::browser_video::BrowserVideo>()
        .inner()
        .clone();
    tauri::async_runtime::spawn(async move {
        if let Some(core) = video_host.get().await.core() {
            core.set_browser_video_bridge(std::sync::Arc::new(video_bridge));
        }
    });
    // The window is created in code (its config has `create: false`) so that opening
    // further windows (`window.open`, `target=_blank`) can be refused. Its config also has
    // `dragDropEnabled: false`: Tauri's own file-drop handler took every OLE drop on Windows
    // (the page saw no drag event, so dropping an image on the composer did nothing
    // on Windows 11), and the app uses only the webview's HTML5 drop.
    let Some(config) = app.config().app.windows.first() else {
        return Err("tauri.conf.json defines no window".into());
    };
    // The main window grants the microphone (dictation) and nothing else; the
    // decision is vw_host::media's. Linux also needs WebKitGTK's media stream switched on before the first
    // document exists (vw_webview::enable_media_capture, called right after the build on this thread).
    let place_before_show = config.visible
        && !config.maximized
        && !config.fullscreen
        && config.x.zip(config.y).is_none();
    let mut builder = WebviewWindowBuilder::from_config(app.handle(), config)?;
    if place_before_show {
        builder = builder.visible(false);
    }
    // A development run with its own data folder keeps its web storage there too (Windows and Linux; WKWebView
    // keeps one store per app, which the macOS test runner separates per run).
    if live_root.is_none()
        && let Some(dev) = startup::dev_data_override()
    {
        builder = builder.data_directory(dev.join("webview"));
    }
    let window_started = std::time::Instant::now();
    tracing::info!("main window: starting native webview creation");
    let window = live_profile::window(builder, live_root)?
        .on_new_window(|_url, _features| NewWindowResponse::Deny)
        .on_permission_request(|_webview, kind| main_permission(&kind.to_string()))
        .build()?;
    tracing::info!(
        elapsed_ms = window_started.elapsed().as_millis(),
        "main window: native webview created"
    );
    vw_webview::prepare_child_views(&window)?;
    vw_webview::enable_media_capture(&window)?;
    // A page process that ends under the window is reloaded and the person told (macOS: lib's builder hook).
    let crashes = app.handle().clone();
    vw_webview::on_page_crash(
        &window,
        std::sync::Arc::new(move |crash| crate::page_crash::crashed(&crashes, crash)),
    )?;
    #[cfg(target_os = "linux")]
    if let Err(error) = linux_visibility::track(&window, handle) {
        tracing::warn!(%error, "the main window visibility observer could not start");
    }
    if place_before_show {
        if let Err(error) = fit_main_window(&window, config) {
            tracing::warn!(%error, "main window: work-area placement unavailable");
        }
        #[cfg(target_os = "linux")]
        fit_first_gtk_frame(&window, config);
        window.show()?;
    }
    #[cfg(not(target_os = "linux"))]
    if let Some(native) = app.handle().get_window("main") {
        crate::report_native_window_visibility(&native);
    }
    // Windows: a bare Alt tap put the window in menu mode, and every bridge call waited until the next key.
    // The app has no menu bar, so the tap is ignored (Alt+Space unchanged).
    #[cfg(windows)]
    if let Err(error) = window
        .hwnd()
        .map_err(|e| e.to_string())
        .and_then(|h| vw_platform::ignore_bare_alt(h.0 as isize))
    {
        tracing::warn!(%error, "the main window keeps the OS's Alt menu mode");
    }
    // Windows: a polite close (taskkill without /F, MainWindowHandle) of the minimized app hit tao's
    // event-target window and cut the event loop's route; it is now passed on to this window.
    #[cfg(windows)]
    if let Err(error) = window
        .hwnd()
        .map_err(|e| e.to_string())
        .and_then(|h| vw_platform::keep_event_target_on_close(h.0 as isize))
    {
        tracing::warn!(%error, "the event-target window keeps the OS's WM_CLOSE");
    }
    Ok(())
}

/// Read the new window's monitor before it becomes visible. The app does not persist main-window
/// geometry, so there is no previous rectangle to restore here.
fn fit_main_window(
    window: &WebviewWindow,
    config: &tauri::utils::config::WindowConfig,
) -> tauri::Result<()> {
    let Some(monitor) = window
        .current_monitor()?
        .or_else(|| window.available_monitors().ok()?.into_iter().next())
    else {
        return Ok(());
    };
    let scale = monitor.scale_factor();
    let position = monitor.position();
    let size = monitor.size();
    let work_area = monitor.work_area();
    let bounds = placement::Rect {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    };
    let work_area = placement::Rect {
        x: work_area.position.x,
        y: work_area.position.y,
        width: work_area.size.width,
        height: work_area.size.height,
    };
    let client = LogicalSize::new(config.width, config.height).to_physical::<u32>(scale);
    #[cfg(target_os = "linux")]
    let frame = gtk_frame(&window.gtk_window()?);
    #[cfg(not(target_os = "linux"))]
    let frame = {
        let outer = window.outer_size()?;
        let inner = window.inner_size()?;
        PhysicalSize::new(
            outer.width.saturating_sub(inner.width),
            outer.height.saturating_sub(inner.height),
        )
    };
    let margin = LogicalSize::new(16, 16).to_physical::<u32>(scale).width;
    let Some(rect) = placement::placement(
        bounds,
        &[],
        work_area,
        (client.width + frame.width, client.height + frame.height),
        None,
        margin,
    ) else {
        return Ok(());
    };
    let fitted = PhysicalSize::new(
        rect.width.saturating_sub(frame.width).max(1),
        rect.height.saturating_sub(frame.height).max(1),
    );
    if fitted != client {
        if let (Some(width), Some(height)) = (config.min_width, config.min_height) {
            let minimum = LogicalSize::new(width, height).to_physical::<u32>(scale);
            if fitted.width < minimum.width || fitted.height < minimum.height {
                window.set_min_size(Some(PhysicalSize::new(
                    fitted.width.min(minimum.width),
                    fitted.height.min(minimum.height),
                )))?;
            }
        }
        window.set_size(fitted)?;
    }
    window.set_position(PhysicalPosition::new(rect.x, rect.y))
}

#[cfg(target_os = "linux")]
fn gtk_frame(window: &gtk::ApplicationWindow) -> PhysicalSize<u32> {
    use gtk::prelude::WidgetExt;

    let Some(native) = window.window() else {
        return PhysicalSize::new(0, 0);
    };
    let frame = native.frame_extents();
    LogicalSize::new(
        frame.width().saturating_sub(native.width()).max(0),
        frame.height().saturating_sub(native.height()).max(0),
    )
    .to_physical(f64::from(native.scale_factor()))
}

/// The compositor supplies GTK's outer frame after mapping. Refine the initial placement on its
/// first frame so later shows from the tray and moves by the user keep their geometry.
#[cfg(target_os = "linux")]
fn fit_first_gtk_frame(window: &WebviewWindow, config: &tauri::utils::config::WindowConfig) {
    use gtk::prelude::WidgetExtManual;

    if let Ok(native) = window.gtk_window() {
        let window = window.clone();
        let config = config.clone();
        native.add_tick_callback(move |_, _| {
            if let Err(error) = fit_main_window(&window, &config) {
                tracing::warn!(%error, "main window: work-area placement unavailable after mapping");
            }
            gtk::glib::ControlFlow::Break
        });
    }
}
