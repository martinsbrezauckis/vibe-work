//! Native window focus preservation during checked keyboard actions, through the final receipt or refusal.
//! Called by the engine before the preview can run page preparation. Tauri owns the UI-thread handoff.
use std::time::Duration;

use tauri::{Manager, Webview, Wry};
use vw_preview::{EngineError, KeyboardFocus};

// A window has one focused responder. A second chat must wait until the first action has restored it.
static KEYBOARD_ACT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn preserve(webview: Webview<Wry>) -> Result<KeyboardFocus, EngineError> {
    let lock = KEYBOARD_ACT.lock().await;
    let view = webview.clone();
    let guard = KeyboardFocus::new(move |cancelled| {
        let (send, receive) = tokio::sync::oneshot::channel();
        let finish = move |view: &Webview<Wry>| {
            let _ = view.app_handle().run_on_main_thread(move || {
                #[cfg(target_os = "macos")]
                vw_platform::native_click::restore_macos_focus();
                #[cfg(target_os = "linux")]
                vw_platform::native_click::restore_linux_focus();
                drop(lock);
                let _ = send.send(());
            });
        };
        if cancelled {
            tauri::async_runtime::spawn(async move {
                // A dropped request may already have sent preparation to WebKit. Keep protecting
                // the person's keys until a later read has passed that work in the renderer.
                let _ = crate::agent_frames::evaluate(&view, None, "true".to_owned()).await;
                finish(&view);
            });
        } else {
            finish(&view);
        }
        receive
    });
    crate::platform::with_native(
        &webview,
        "saving the person's keyboard focus",
        Duration::from_secs(5),
        move |native, reply| {
            if !reply.is_closed() {
                #[cfg(target_os = "macos")]
                let result = vw_platform::native_click::preserve_macos_focus(native.inner());
                #[cfg(target_os = "linux")]
                let result = vw_platform::native_click::preserve_linux_focus(&native.inner());
                let _ = reply.send(result);
            }
        },
    )
    .await?;
    Ok(guard)
}
