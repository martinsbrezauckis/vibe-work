//! Thin native attention wiring. Artwork/count policy lives in vw-host; Linux indicator ownership in vw-platform.
use tauri::AppHandle;

/// Updates the app badge and tray from one count supplied by the session state controller.
#[tauri::command]
#[allow(clippy::needless_pass_by_value)]
pub fn desktop_attention(app: AppHandle, count: u32) -> tauri::Result<()> {
    #[cfg(target_os = "linux")]
    {
        app.run_on_main_thread(move || vw_platform::tray::indicator::set_attention(count > 0))?;
    }
    // The count is drawn into the Dock icon itself: macOS hides `NSDockTile` labels while the app's notifications
    // are not allowed, which is the state after the first notification banner goes unanswered.
    #[cfg(target_os = "macos")]
    {
        let icon = tauri::include_image!("icons/128x128@2x.png");
        let (width, height) = (icon.width(), icon.height());
        let marked = vw_host::attention::dock_icon(icon.rgba(), width, height, count);
        app.run_on_main_thread(move || {
            if let Err(error) =
                vw_platform::dock_icon::show(marked.as_deref().map(|rgba| (rgba, width, height)))
            {
                tracing::warn!(%error, "Dock icon count not shown");
            }
        })?;
    }
    #[cfg(windows)]
    if let Some(window) = crate::main_window(&app) {
        let size = tauri::LogicalSize::new(
            vw_host::attention::BADGE_SIZE,
            vw_host::attention::BADGE_SIZE,
        )
        .to_physical::<u32>(window.scale_factor()?)
        .width
        .clamp(16, 128);
        window.set_overlay_icon(
            vw_host::attention::badge_at_size(count, size)
                .map(|rgba| tauri::image::Image::new_owned(rgba, size, size)),
        )?;
    }
    #[cfg(not(target_os = "linux"))]
    if let Some(tray) = app.tray_by_id("main") {
        #[cfg(windows)]
        let normal = tauri::include_image!("icons/tray-windows.ico");
        #[cfg(target_os = "macos")]
        let normal = tauri::include_image!("icons/tray-template@2x.png");
        let marked = vw_host::attention::tray(
            normal.rgba(),
            normal.width(),
            normal.height(),
            cfg!(target_os = "macos"),
            count > 0,
        );
        let icon = Some(tauri::image::Image::new_owned(
            marked,
            normal.width(),
            normal.height(),
        ));
        // macOS draws the icon as a template (the menu bar recolours it); Windows shows it as it is.
        #[cfg(target_os = "macos")]
        tray.set_icon_templated(icon)?;
        #[cfg(not(target_os = "macos"))]
        tray.set_icon(icon)?;
        tray.set_tooltip(Some(vw_host::attention::description(count)))?;
    }
    Ok(())
}
