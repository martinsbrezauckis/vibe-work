//! Native `WKWebView` history availability for the Project tab. Called on the webview's UI thread by vw-webview.
//! Depends on: objc2-web-kit. A missing native webview leaves both toolbar directions unavailable.
use objc2_web_kit::WKWebView;

/// Returns whether the webview can go back and forward.
///
/// # Errors
/// The native webview pointer is unavailable.
pub fn history_availability(view: *mut std::ffi::c_void) -> Result<(bool, bool), String> {
    // SAFETY: Tauri supplies the live WKWebView pointer on the UI thread for this synchronous read.
    let view =
        unsafe { view.cast::<WKWebView>().as_ref() }.ok_or("Project page view is unavailable")?;
    // SAFETY: The view is live on its UI thread; both selectors only read its back-forward list.
    Ok(unsafe { (view.canGoBack(), view.canGoForward()) })
}
