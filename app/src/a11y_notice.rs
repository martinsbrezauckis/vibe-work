//! Linux accessibility startup state for the webview's retained notice.
//! Depends on: the pre-GTK bus check and Tauri state. Called by app startup and the desktop bridge.
use serde::Serialize;

/// The accessibility condition the person needs to know about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum A11yNotice {
    /// This run's accessibility bridge was turned off.
    #[cfg(target_os = "linux")]
    Off,
    /// The service did not answer, but the bridge could not safely be turned off.
    #[cfg(target_os = "linux")]
    Unavailable,
}

/// State read by the main window after it starts.
pub(crate) struct A11yNoticeState(pub(crate) Option<A11yNotice>);

/// Converts the bus check to a person-visible notice after logging.
#[cfg(target_os = "linux")]
pub(crate) fn notice_for_check(check: &vw_platform::a11y_bus::A11yBusCheck) -> Option<A11yNotice> {
    if check.bridge_turned_off {
        Some(A11yNotice::Off)
    } else if check.left_on_threads {
        Some(A11yNotice::Unavailable)
    } else {
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::A11yNotice;

    #[test]
    fn notice_kinds_match_the_window_wire_names() {
        assert_eq!(
            serde_json::to_string(&A11yNotice::Off).ok().as_deref(),
            Some("\"off\"")
        );
        assert_eq!(
            serde_json::to_string(&A11yNotice::Unavailable)
                .ok()
                .as_deref(),
            Some("\"unavailable\"")
        );
    }
}
