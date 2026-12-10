//! The window's "Send to Vibe Work" commands: it subscribes to the hand-over inbox and takes what waits, in batches.
//! Depends on: `vw_host::hand_over` (the inbox), the host handle. Called by: the webview (`hand_over_*`), registered in
//! `lib.rs` and listed in `build.rs`.
//! Invariant: a batch's names are forgotten only when the window names that batch in `shown`.

use tauri::State;
use tauri::ipc::Channel;
use vw_core_api::CoreError;
use vw_host::HostHandle;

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

/// Takes every waiting hand-over, oldest first, as one batch (each view carries its `batch`). With `shown` (a list of
/// batch ids) it instead tells the inbox the person dealt with those batches' notes: only their names are forgotten
/// (unknown ids are ignored) and nothing is returned.
#[tauri::command]
pub async fn hand_over_take(
    host: State<'_, HostHandle>,
    inbox: State<'_, std::sync::Arc<vw_host::hand_over::HandOverInbox>>,
    shown: Option<Vec<u64>>,
) -> Result<Vec<vw_host::hand_over::HandOverView>, CoreError> {
    if let Some(batches) = shown {
        inbox.shown(&batches);
        return Ok(Vec::new());
    }
    host.get().await.take_hand_overs(&inbox).await
}
