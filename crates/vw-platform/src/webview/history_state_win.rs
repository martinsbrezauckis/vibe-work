//! Native `WebView2` history availability for the Project tab. Called on the webview's UI thread by vw-webview.
//! Depends on: `WebView2`. A failed native read leaves both toolbar directions unavailable.
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller;
use windows::core::BOOL;

/// Returns whether the webview can go back and forward.
///
/// # Errors
/// The native webview was closed or its history could not be read.
pub fn history_availability(controller: &ICoreWebView2Controller) -> Result<(bool, bool), String> {
    // SAFETY: Tauri supplies this live controller on its UI thread; these calls only read history state.
    let core = unsafe { controller.CoreWebView2() }.map_err(|e| e.to_string())?;
    let (mut back, mut forward) = (BOOL::default(), BOOL::default());
    // SAFETY: WebView2 writes only the two BOOL outputs while called on its UI thread.
    unsafe { core.CanGoBack(&raw mut back) }.map_err(|e| e.to_string())?;
    // SAFETY: As above, the output is a live stack BOOL and no navigation is started.
    unsafe { core.CanGoForward(&raw mut forward) }.map_err(|e| e.to_string())?;
    Ok((back.as_bool(), forward.as_bool()))
}
