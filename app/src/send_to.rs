//! macOS "Send to Vibe Work": the services provider that turns Finder's and other apps' service requests into
//! hand-overs (`vw_host::hand_over`) in the app's inbox; the window takes them (`commands::hand_over_take`).
//!
//! Depends on: vw-host (`hand_over`), vw-platform (`send_to::mac`). Called by: `lib.rs` setup.
//! Invariant: a request only becomes chips in the message box; nothing is sent.

use std::sync::Arc;

use vw_host::hand_over::HandOverInbox;

/// macOS: makes the app the provider of its two services; each request becomes a hand-over and the window comes
/// to the front. Call on the main thread in setup.
pub fn register_services(app: &tauri::AppHandle, inbox: Arc<HandOverInbox>) {
    use vw_host::hand_over::{HandOver, HandOverText};
    use vw_platform::send_to::mac::{ServiceRequest, register_provider};
    let app = app.clone();
    let registered = register_provider(move |request| {
        let hand_over = match request {
            ServiceRequest::Files(paths) => HandOver {
                paths,
                ..HandOver::default()
            },
            ServiceRequest::Text { text, from } => HandOver {
                text: Some(HandOverText { text, from }),
                ..HandOver::default()
            },
        };
        // The services provider has no reply channel to the sender, so a refused request is told to the window.
        let hand_over = hand_over.admit();
        if !inbox.push(hand_over.clone()) {
            inbox.refuse(&hand_over);
        }
        let _ = crate::tray::reveal_main_window(&app);
    });
    if !registered {
        tracing::warn!("the Send to Vibe Work services were not registered");
    }
}
