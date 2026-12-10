//! The failure the app's own network guard reports for a page's main document.
//!
//! When the guard cannot open the connection a top-level navigation needs (the selected proxy is down), it answers
//! the engine with its own error page, which the engine commits and loads like any document. Nothing in that page
//! tells the app it is an error page: a site can serve the same words. So the app records the guard's typed
//! failure instead, and only for the address of the top-level navigation it admitted itself.
//!
//! Depends on: `local_access` (the address of a navigation), `service` (the registry). Called by: `hooks`
//! (a navigation admitted, a document committed), vw-core-api (the guard's page context), vw-browser (capture).
//! The record matches reports to an admitted navigation by host and port, before a connection to that address.
//! It cannot distinguish a delayed earlier request or a concurrent frame or subresource to the same host and port.
//! Other addresses and mounts do not match. Nothing here holds page text; the only text is the guard's refusal.

use url::Url;

use crate::local_access::navigation_target;
use crate::service::PreviewService;

/// How the guard could not load a page's main document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkFailure {
    /// The selected proxy could not be reached.
    Proxy,
    /// The connection to the proxy, or the proxy or name lookup, timed out.
    TimedOut,
    /// The host name has no address.
    NameNotFound,
    /// Any other failure of the selected route: its settings, sign-in, certificate, refusal or answer.
    Other,
}

/// Why the app's own guard answered a page's main document with its own page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadFailure {
    /// The page could not be reached.
    Network(NetworkFailure),
    /// The policy refused the address. Holds the refusal sentence the guard's page shows: the app's own words.
    Refused(String),
    /// A new navigation is pending while the previous guard failure document is still shown.
    Loading,
}

/// The newest admitted top-level navigation: its address, whether the guard connected for it, and the failure it
/// reported.
struct Navigating {
    /// Host in lowercase without brackets, and port.
    host: String,
    port: u16,
    /// The guard opened a connection to this address; later failures are not recorded for this navigation.
    connected: bool,
    failure: Option<LoadFailure>,
}

impl Navigating {
    fn is(&self, host: &str, port: u16) -> bool {
        self.port == port && self.host.eq_ignore_ascii_case(host.trim_end_matches('.'))
    }
}

/// One preview entry's record of the guard's failures for its main documents.
#[derive(Default)]
pub(crate) struct LoadRecord {
    /// The confirmed (or first) top-level candidate. Ambiguous frame admissions never replace it.
    navigating: Option<Navigating>,
    /// Other ambiguous admissions, retained until the engine identifies the committed document.
    candidates: Vec<Navigating>,
    /// The failure behind the committed document, when the guard's own error page is what it shows.
    document: Option<LoadFailure>,
    /// The engine could not finish the last main-frame navigation (`PreviewHooks::main_load_failed_for`): the webview
    /// still shows the previous page, not the one asked for. Cleared when another load starts.
    engine_failed: bool,
}

impl LoadRecord {
    /// An app-confirmed top navigation starts clean; frame admissions cannot replace its slot.
    pub(crate) fn navigation_admitted(&mut self, url: &Url) {
        self.navigation_ambiguous(url, true);
    }

    /// The engine may also report frame admissions here; keep the first candidate until commit.
    pub(crate) fn navigation_ambiguous(&mut self, url: &Url, confirmed: bool) {
        let Some((host, port, _)) = navigation_target(url) else {
            return;
        };
        let next = Navigating {
            host,
            port,
            connected: false,
            failure: None,
        };
        if confirmed || self.navigating.is_none() {
            self.navigating = Some(next);
            self.candidates.clear();
        } else if !self
            .navigating
            .as_ref()
            .is_some_and(|first| first.is(&next.host, next.port))
        {
            // Bound memory without ever evicting the first/confirmed candidate.
            self.candidates
                .retain(|candidate| !candidate.is(&next.host, next.port));
            if self.candidates.len() == 7 {
                self.candidates.remove(0);
            }
            self.candidates.push(next);
        }
    }

    /// The guard could not open the connection for a request to `host:port`.
    pub(crate) fn guard_failed(&mut self, host: &str, port: u16, failure: LoadFailure) {
        let failure = Some(failure);
        for navigating in self.navigating.iter_mut().chain(&mut self.candidates) {
            if navigating.is(host, port) && !navigating.connected {
                navigating.failure.clone_from(&failure);
            }
        }
    }

    /// The guard opened a connection to `host:port`: clear and stop recording failures for that address.
    /// The connection may be for another request to the same address.
    pub(crate) fn guard_connected(&mut self, host: &str, port: u16) {
        for navigating in self.navigating.iter_mut().chain(&mut self.candidates) {
            if navigating.is(host, port) {
                navigating.connected = true;
                navigating.failure = None;
            }
        }
    }

    /// A new main document committed at `url`: it carries the failure reported for the navigation to that address.
    pub(crate) fn document_committed(&mut self, url: &Url) {
        let (host, port) = navigation_target(url).map_or((String::new(), 0), |(h, p, _)| (h, p));
        self.document = self
            .navigating
            .take()
            .into_iter()
            .chain(self.candidates.drain(..))
            .find(|candidate| candidate.is(&host, port))
            .and_then(|candidate| candidate.failure);
    }

    /// The engine could not finish the main-frame navigation. The guard failure of the page shown before is not what
    /// this navigation is: it must neither keep the record "loading" over a navigation that has ended nor lend its
    /// reason to the next one. A failure the guard reported for this navigation itself stays (it is on `navigating`).
    pub(crate) fn engine_failed(&mut self) {
        self.engine_failed = true;
        self.document = None;
    }

    /// A new load starts: the earlier failure is no longer what the webview's page is about.
    pub(crate) fn engine_failure_cleared(&mut self) {
        self.engine_failed = false;
    }

    /// Whether the page the webview shows is not the one the last navigation asked for, because the engine failed it.
    pub(crate) fn engine_failure_shown(&self) -> bool {
        self.engine_failed
    }

    /// A pending navigation must not inherit the previous document's failure or save its guard page.
    pub(crate) fn current(&self) -> Option<LoadFailure> {
        if self.navigating.is_some() && self.document.is_some() {
            return Some(LoadFailure::Loading);
        }
        self.document
            .clone()
            .or_else(|| self.navigating.as_ref()?.failure.clone())
    }

    /// Frame admissions can use the same callback as a top navigation. Only use a pending record for an address
    /// matching the engine's shown document or an app-requested top-level open.
    fn current_for(&self, shown: Option<&Url>, opening: Option<&Url>) -> Option<LoadFailure> {
        if self.document.is_some() {
            return self.current();
        }
        [opening, shown].into_iter().flatten().find_map(|url| {
            let (host, port, _) = navigation_target(url)?;
            self.navigating
                .iter()
                .chain(&self.candidates)
                .find(|candidate| candidate.is(&host, port))
                .and_then(|candidate| candidate.failure.clone())
        })
    }
}

impl PreviewService {
    /// The guard could not load a request to `host:port`, for `failure`; `labels` are the live mounts whose page
    /// could have sent it. Unknown labels and addresses no admitted navigation is waiting for are ignored.
    pub fn note_load_failure(
        &self,
        labels: &[String],
        host: &str,
        port: u16,
        failure: &LoadFailure,
    ) {
        let mut state = self.inner.lock();
        let pages: Vec<String> = labels
            .iter()
            .filter_map(|label| state.session_of(label).map(str::to_owned))
            .collect();
        for page in pages {
            if let Some(entry) = state.entries.get_mut(&page) {
                entry.load_failure.guard_failed(host, port, failure.clone());
            }
        }
    }

    /// A guard failure for the admitted address, or a pending navigation over a guard failure document.
    /// Matching is by host and port, not request identity; a same-address request may have caused the failure.
    #[must_use]
    pub fn load_failure(&self, session_id: &str) -> Option<LoadFailure> {
        let state = self.inner.lock();
        let entry = state.entries.get(session_id)?;
        entry.ready_mount()?;
        entry
            .load_failure
            .current_for(entry.url.as_ref(), entry.pending_open.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::{LoadFailure, LoadRecord, NetworkFailure};
    use url::Url;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    fn net(failure: NetworkFailure) -> LoadFailure {
        LoadFailure::Network(failure)
    }

    fn proxy() -> LoadFailure {
        net(NetworkFailure::Proxy)
    }

    #[test]
    fn a_failure_for_the_admitted_address_marks_the_document_that_commits_there() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://Example.com/page"));
        record.guard_failed("example.com", 80, proxy());
        record.document_committed(&url("http://example.com/page"));
        assert_eq!(record.current(), Some(proxy()));
    }

    #[test]
    fn a_frame_admission_does_not_erase_the_main_failure_before_commit() {
        for failure_before_frame in [true, false] {
            let mut record = LoadRecord::default();
            record.navigation_admitted(&url("http://main.test/"));
            if failure_before_frame {
                record.guard_failed("main.test", 80, proxy());
            }
            record.navigation_ambiguous(&url("http://frame.test/"), false);
            if !failure_before_frame {
                record.guard_failed("main.test", 80, proxy());
            }
            record.document_committed(&url("http://main.test/"));
            assert_eq!(
                record.current(),
                Some(proxy()),
                "failure_before_frame={failure_before_frame}"
            );
        }
    }

    #[test]
    fn a_page_that_loaded_has_no_failure() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.document_committed(&url("http://example.com/"));
        assert_eq!(record.current(), None);
    }

    #[test]
    fn a_navigation_that_never_commits_keeps_its_failure_until_the_next_navigation() {
        // An HTTPS page behind a dead proxy: the engine shows its own error page or nothing, and no document commits.
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("https://example.com/"));
        assert_eq!(record.current(), None, "nothing failed yet");
        record.guard_failed("example.com", 443, proxy());
        assert_eq!(record.current(), Some(proxy()));
        record.navigation_admitted(&url("https://example.com/again"));
        assert_eq!(record.current(), None, "a new navigation starts clean");
    }

    #[test]
    fn a_failure_for_another_address_or_port_is_not_the_documents() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.guard_failed("images.example.com", 80, proxy());
        record.guard_failed("example.com", 8080, proxy());
        assert_eq!(record.current(), None);
        record.document_committed(&url("http://example.com/"));
        assert_eq!(record.current(), None);
    }

    #[test]
    fn a_failure_after_the_commit_never_marks_the_loaded_document() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("https://example.com/"));
        record.document_committed(&url("https://example.com/"));
        record.guard_failed("example.com", 443, net(NetworkFailure::TimedOut));
        assert_eq!(record.current(), None);
        record.document_committed(&url("https://example.com/"));
        assert_eq!(
            record.current(),
            None,
            "a failure with no navigation waiting"
        );
    }

    #[test]
    fn a_failure_of_an_earlier_navigation_does_not_follow_the_next_one() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.guard_failed("example.com", 80, net(NetworkFailure::Other));
        record.navigation_admitted(&url("http://example.com/again"));
        record.document_committed(&url("http://example.com/again"));
        assert_eq!(record.current(), None);
    }

    #[test]
    fn the_next_document_replaces_the_failure_of_the_last() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.guard_failed("example.com", 80, proxy());
        record.document_committed(&url("http://example.com/"));
        assert_eq!(record.current(), Some(proxy()));
        record.navigation_admitted(&url("http://other.test/"));
        record.document_committed(&url("http://other.test/"));
        assert_eq!(record.current(), None);
    }

    #[test]
    fn a_failure_after_the_guard_connected_for_that_address_is_a_sub_request() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.guard_connected("example.com", 80);
        record.guard_failed("example.com", 80, proxy());
        record.document_committed(&url("http://example.com/"));
        assert_eq!(record.current(), None);
    }

    #[test]
    fn a_retry_that_connected_after_a_failure_clears_it() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.guard_failed("example.com", 80, proxy());
        record.guard_connected("example.com", 80);
        assert_eq!(record.current(), None, "the page is being served after all");
        record.document_committed(&url("http://example.com/"));
        assert_eq!(record.current(), None);
    }

    #[test]
    fn a_pending_navigation_never_uses_the_previous_documents_failure() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("https://first.test/"));
        record.guard_failed("first.test", 443, proxy());
        record.document_committed(&url("https://first.test/"));
        record.navigation_admitted(&url("https://second.test/"));
        assert_eq!(record.current(), Some(LoadFailure::Loading));
        record.guard_failed("second.test", 443, net(NetworkFailure::TimedOut));
        assert_eq!(record.current(), Some(LoadFailure::Loading));
        record.document_committed(&url("https://second.test/"));
        assert_eq!(record.current(), Some(net(NetworkFailure::TimedOut)));
    }

    #[test]
    fn a_connection_to_another_address_does_not_clear_the_failure() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.guard_failed("example.com", 80, proxy());
        record.guard_connected("cdn.example.net", 80);
        record.document_committed(&url("http://example.com/"));
        assert_eq!(record.current(), Some(proxy()));
    }

    #[test]
    fn a_document_at_another_address_than_the_admitted_one_takes_no_failure() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.guard_failed("example.com", 80, proxy());
        record.document_committed(&url("http://elsewhere.test/"));
        assert_eq!(record.current(), None);
    }

    #[test]
    fn an_engine_failed_navigation_is_not_loading_over_the_previous_pages_guard_failure() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://gone.test/"));
        record.guard_failed("gone.test", 80, net(NetworkFailure::NameNotFound));
        record.document_committed(&url("http://gone.test/"));
        record.navigation_admitted(&url("https://127.0.0.1:18443/"));
        assert_eq!(record.current(), Some(LoadFailure::Loading));
        // The engine fails the new navigation: it has ended, and the old page's failure is not its reason.
        record.engine_failed();
        assert_eq!(record.current(), None);
    }

    #[test]
    fn a_failure_the_guard_reported_for_the_engine_failed_navigation_itself_is_kept() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("https://refused.test/"));
        record.guard_failed(
            "refused.test",
            443,
            LoadFailure::Refused("a network access rule".to_owned()),
        );
        record.engine_failed();
        assert_eq!(
            record.current(),
            Some(LoadFailure::Refused("a network access rule".to_owned()))
        );
    }

    #[test]
    fn a_policy_refusal_keeps_its_own_sentence() {
        let own =
            "Vibe Work's browser does not open this address: private.test resolves to 10.20.30.40.";
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://private.test/"));
        record.guard_failed("private.test", 80, LoadFailure::Refused(own.to_owned()));
        record.document_committed(&url("http://private.test/"));
        assert_eq!(record.current(), Some(LoadFailure::Refused(own.to_owned())));
    }

    #[test]
    fn a_redirect_target_owns_only_the_failures_reported_after_its_admission() {
        // Before the target was admitted the report belonged to the first address: it never reaches the target.
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://first.test/"));
        record.guard_failed("second.test", 80, proxy());
        record.navigation_admitted(&url("http://second.test/"));
        record.document_committed(&url("http://second.test/"));
        assert_eq!(record.current(), None);
        // After its admission the target's failure is the document's.
        record.navigation_admitted(&url("http://first.test/"));
        record.navigation_admitted(&url("http://second.test/"));
        record.guard_failed("second.test", 80, proxy());
        record.document_committed(&url("http://second.test/"));
        assert_eq!(record.current(), Some(proxy()));
    }

    #[test]
    fn a_frames_failure_at_the_page_address_comes_after_the_commit_and_is_ignored() {
        // A frame's document is requested after the main document committed, whichever order the reports arrive in.
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.guard_connected("example.com", 80);
        record.document_committed(&url("http://example.com/"));
        record.guard_failed("example.com", 80, proxy());
        record.guard_connected("example.com", 80);
        assert_eq!(record.current(), None);
    }

    #[test]
    fn the_last_failure_of_the_admitted_address_stands() {
        let mut record = LoadRecord::default();
        record.navigation_admitted(&url("http://example.com/"));
        record.guard_failed("example.com", 80, net(NetworkFailure::TimedOut));
        record.guard_failed("example.com", 80, proxy());
        record.document_committed(&url("http://example.com/"));
        assert_eq!(record.current(), Some(proxy()));
    }
}
