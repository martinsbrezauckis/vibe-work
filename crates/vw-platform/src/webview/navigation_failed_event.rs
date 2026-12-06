//! A main-frame navigation `WebKit` could not finish (a refused connection, a certificate it does not trust, a lookup
//! or a timeout), delivered to the watcher of that webview.
//!
//! macOS reports it through the public navigation-delegate methods `webView:didFailProvisionalNavigation:withError:`
//! (nothing committed yet: the old page stays on screen) and `webView:didFailNavigation:withError:` (after commit).
//! Neither reaches the resource-load watch (`request_watch_mac`) or the page-load callback of Tauri's own delegate,
//! so without this event a failed load stays "loading" for good and the previous page remains readable.
//!
//! Depends on: nothing native here; the macOS delegate (`dialogs::macos`) parses the `NSError`. Called by: vw-webview's
//! request log (registers a sink per webview label).
//! Invariants: the registry lives on the native UI thread (the thread that installs delegates and receives their
//! calls); a label's sink is removed when its webview closes ([`forget`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

/// One failed main-frame navigation. Holds the engine's own error facts only, never page text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavigationFailure {
    /// The `NSError` domain (`NSURLErrorDomain` for network failures).
    pub domain: String,
    /// The `NSError` code (`-1004` cannot connect, `-1202` untrusted certificate, ...).
    pub code: i64,
    /// The system's description of the error in the person's language.
    pub description: String,
    /// The address that failed (`NSURLErrorFailingURLStringErrorKey`), when the error names one.
    pub url: Option<String>,
    /// `host:port` of the server whose certificate the engine refused, set only for a failure the delegate found in
    /// the server-trust challenge itself (such a challenge can also come from a sub-resource: the receiver compares
    /// it with the address of the page it is loading).
    pub origin: Option<String>,
}

thread_local! {
    /// The `WKNavigation` (by address) of each webview's main-frame navigation in progress: the newest started one.
    static ACTIVE: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
}

/// A main-frame navigation `id` (the `WKNavigation` object's address) started in webview `label`; it replaces the
/// one before, whose failure or finish is then no longer the active load's.
pub fn navigation_started(label: &str, id: usize) {
    ACTIVE.with(|active| active.borrow_mut().insert(label.to_owned(), id));
}

/// Navigation `id` finished: it is no longer the active one.
pub fn navigation_finished(label: &str, id: usize) {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        if active.get(label) == Some(&id) {
            active.remove(label);
        }
    });
}

/// Navigation `id` failed: whether it is the active main-frame navigation of `label` (and so a failure of the page
/// being loaded). A failure of any other navigation, or of one the delegate never saw start, is not. The navigation
/// ends here either way for the active one.
#[must_use]
pub fn navigation_failed(label: &str, id: usize) -> bool {
    ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let current = active.get(label) == Some(&id);
        if current {
            active.remove(label);
        }
        current
    })
}

/// Receives a webview's failed navigations on the native UI thread; must return quickly.
pub type NavigationFailureSink = Arc<dyn Fn(NavigationFailure)>;

thread_local! {
    static SINKS: RefCell<HashMap<String, NavigationFailureSink>> = RefCell::new(HashMap::new());
}

/// Sends the failed navigations of webview `label` to `sink` (replaces an earlier sink of that label).
pub fn watch(label: &str, sink: NavigationFailureSink) {
    SINKS.with(|sinks| sinks.borrow_mut().insert(label.to_owned(), sink));
}

/// Stops delivering failures of the closed webview `label`.
pub fn forget(label: &str) {
    SINKS.with(|sinks| sinks.borrow_mut().remove(label));
    ACTIVE.with(|active| active.borrow_mut().remove(label));
}

/// Hands `failure` to the sink of webview `label`; nothing happens for a webview without one.
pub fn deliver(label: &str, failure: NavigationFailure) {
    let sink = SINKS.with(|sinks| sinks.borrow().get(label).cloned());
    if let Some(sink) = sink {
        sink(failure);
    }
}

/// Reads an `NSError` `WebKit` passed to a navigation-failure callback.
#[cfg(target_os = "macos")]
pub(crate) fn from_native(error: &objc2_foundation::NSError) -> NavigationFailure {
    use objc2_foundation::NSString;
    let info = error.userInfo();
    let url = info
        .objectForKey(&NSString::from_str("NSErrorFailingURLStringKey"))
        .and_then(|value| value.downcast::<NSString>().ok())
        .map(|value| value.to_string());
    NavigationFailure {
        domain: error.domain().to_string(),
        code: error.code() as i64,
        description: error.localizedDescription().to_string(),
        url,
        origin: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn failure(code: i64) -> NavigationFailure {
        NavigationFailure {
            domain: "NSURLErrorDomain".into(),
            code,
            description: "Could not connect to the server.".into(),
            url: Some("http://127.0.0.1:1/".into()),
            origin: None,
        }
    }

    #[test]
    fn only_the_active_main_navigation_can_fail_the_page() {
        navigation_started("nav-9", 100);
        // A failure of a navigation the delegate never saw start, or of an older one, is not the page's.
        assert!(!navigation_failed("nav-9", 7));
        navigation_started("nav-9", 200);
        assert!(!navigation_failed("nav-9", 100));
        assert!(navigation_failed("nav-9", 200));
        // It ends with its failure: a second callback for it is not a new failure.
        assert!(!navigation_failed("nav-9", 200));
        navigation_started("nav-9", 300);
        navigation_finished("nav-9", 300);
        assert!(!navigation_failed("nav-9", 300));
        // Another webview's navigation never counts.
        navigation_started("nav-9", 400);
        assert!(!navigation_failed("nav-8", 400));
        forget("nav-9");
        assert!(!navigation_failed("nav-9", 400));
    }

    #[test]
    fn failures_reach_only_their_own_webview_until_it_closes() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (a, b) = (seen.clone(), seen.clone());
        watch(
            "nav-1",
            Arc::new(move |f| a.lock().unwrap().push(("1", f.code))),
        );
        watch(
            "nav-2",
            Arc::new(move |f| b.lock().unwrap().push(("2", f.code))),
        );
        deliver("nav-1", failure(-1004));
        deliver("nav-3", failure(-1003));
        forget("nav-1");
        deliver("nav-1", failure(-1001));
        deliver("nav-2", failure(-1202));
        assert_eq!(*seen.lock().unwrap(), [("1", -1004), ("2", -1202)]);
        forget("nav-2");
    }
}
