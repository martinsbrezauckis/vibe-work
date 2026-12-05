//! Publishes the Linux main window's mapped and iconified state to preview capture admission.
//! Called before the first show, so initial, tray and compositor transitions share one reporter.

use gtk::{gdk::WindowState, prelude::WidgetExt};
use tauri::WebviewWindow;
use tokio::sync::watch;
use vw_core_api::{Command, PreviewRequest};
use vw_host::HostHandle;

pub(super) fn track(window: &WebviewWindow, handle: &HostHandle) -> tauri::Result<()> {
    let native = window.gtk_window()?;
    let (report, mut latest) = watch::channel(current_visibility(&native));
    let mapped = report.clone();
    native.connect_map(move |widget| {
        mapped.send_replace(current_visibility(widget));
    });
    let unmapped = report.clone();
    native.connect_unmap(move |_| {
        unmapped.send_replace(false);
    });
    native.connect_window_state_event(move |widget, event| {
        report.send_replace(capture_visible(
            widget.is_mapped(),
            event.new_window_state(),
        ));
        gtk::glib::Propagation::Proceed
    });

    // Mapping can finish before the host starts. Deliver its newest state instead of queuing the
    // hidden startup sample behind the mapped one. Later callbacks use the same serial publisher.
    latest.mark_changed();
    let handle = handle.clone();
    tauri::async_runtime::spawn(async move {
        let host = handle.get().await;
        while let Some(visible) = next_visibility(&mut latest).await {
            let _ = host
                .execute(Command::Preview {
                    request: PreviewRequest::NativeWindowVisibility { visible },
                })
                .await;
        }
    });
    Ok(())
}

fn current_visibility(widget: &gtk::ApplicationWindow) -> bool {
    widget
        .window()
        .is_some_and(|surface| capture_visible(widget.is_mapped(), surface.state()))
}

fn capture_visible(mapped: bool, state: WindowState) -> bool {
    mapped && !state.contains(WindowState::ICONIFIED)
}

async fn next_visibility(latest: &mut watch::Receiver<bool>) -> Option<bool> {
    latest.changed().await.ok()?;
    Some(*latest.borrow_and_update())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_state_wins_at_startup_and_hidden_state_still_arrives() {
        let (report, mut latest) = watch::channel(false);
        latest.mark_changed();
        report.send_replace(capture_visible(true, WindowState::FOCUSED));

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        runtime.block_on(async {
            assert_eq!(next_visibility(&mut latest).await, Some(true));
            assert!(!latest.has_changed().unwrap());

            report.send_replace(capture_visible(true, WindowState::ICONIFIED));
            assert_eq!(next_visibility(&mut latest).await, Some(false));
            report.send_replace(capture_visible(true, WindowState::FOCUSED));
            assert_eq!(next_visibility(&mut latest).await, Some(true));
            report.send_replace(capture_visible(false, WindowState::empty()));
            assert_eq!(next_visibility(&mut latest).await, Some(false));
        });
    }
}
