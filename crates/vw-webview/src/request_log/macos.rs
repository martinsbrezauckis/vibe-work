//! Converts `WKWebView` request events into the shared bounded log. Native callbacks belong to one webview.
//! Keeps native-to-tool ids only for active requests; top-document navigation discards previous observations.
use super::{Shared, lock};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use vw_platform::webview::content_rule_event::ContentRuleAction;
use vw_platform::webview::request_event::{RequestEvent, RequestStep};

#[derive(Default)]
struct Requests {
    ids: HashMap<u64, String>,
    retired: VecDeque<u64>,
}
impl Requests {
    /// The page's in-flight requests end here: a late step of one (a redirect of the old page) is ignored, so it
    /// cannot put a row back after the log restarted.
    fn retire_all(&mut self) {
        self.retired.extend(self.ids.keys().copied());
        while self.retired.len() > 512 {
            self.retired.pop_front();
        }
        self.ids.clear();
    }
    fn record(&mut self, log: &Shared, event: &RequestEvent) {
        if self.retired.contains(&event.id) {
            return;
        }
        let cached = event.step == RequestStep::Completed
            && event.from_cache
            && !self.ids.contains_key(&event.id);
        if event.main_document && (event.step == RequestStep::Sent || cached) {
            lock(log).reset();
            self.retire_all();
        }
        if event.step == RequestStep::Redirected {
            if let Some(id) = self.ids.remove(&event.id) {
                let mut fields = response(event);
                fields["finished"] = json!(true);
                lock(log).update(&id, fields);
            } else {
                return;
            }
        }
        if matches!(event.step, RequestStep::Sent | RequestStep::Redirected) || cached {
            if self.ids.len() >= 512 {
                self.ids.clear();
            }
            let mut row = json!({"url":event.url,"method":event.method,"type":event.resource_type,"finished":false});
            if let Some(headers) = &event.request_headers {
                row["requestHeaders"] = json!(headers.values);
                row["requestHeadersTruncated"] = json!(headers.truncated);
            }
            let id = lock(log).start(row);
            self.ids.insert(event.id, id);
        }
        if matches!(event.step, RequestStep::Response | RequestStep::Completed)
            && let Some(id) = self.ids.get(&event.id)
        {
            let mut fields = response(event);
            if event.step == RequestStep::Completed {
                fields["finished"] = json!(true);
                if let Some(error) = &event.error {
                    fields["error"] = json!(error.chars().take(500).collect::<String>());
                }
            }
            lock(log).update(id, fields);
            if event.step == RequestStep::Completed {
                self.ids.remove(&event.id);
            }
        }
    }
}

/// The own-address refusal in a content-rule action of webview `label`: a load that `label`'s own network-policy list
/// (its identifier is the label) stopped, to this Mac's non-loopback interface address. Other lists (Browser shields)
/// and other targets are not this refusal.
fn own_address_block(
    action: &ContentRuleAction,
    label: &str,
    own: &[std::net::IpAddr],
) -> Option<(String, u16)> {
    if !action.blocked_load || action.list != label {
        return None;
    }
    let url = url::Url::parse(&action.url).ok()?;
    if !matches!(url.scheme(), "http" | "https" | "ws" | "wss") {
        return None;
    }
    let ip = match url.host()? {
        url::Host::Ipv4(ip) => std::net::IpAddr::V4(ip),
        url::Host::Ipv6(ip) => std::net::IpAddr::V6(ip),
        url::Host::Domain(_) => return None,
    }
    .to_canonical();
    if ip.is_loopback() || !own.contains(&ip) {
        return None;
    }
    Some((ip.to_string(), url.port_or_known_default()?))
}

/// Whether a server named by a certificate refusal (`host:port`) is the server of `url`.
fn same_server(origin: &str, url: &url::Url) -> bool {
    url.host_str()
        .zip(url.port_or_known_default())
        .is_some_and(|(host, port)| {
            let host = host.trim_start_matches('[').trim_end_matches(']');
            format!("{host}:{port}").eq_ignore_ascii_case(origin)
        })
}

/// How long a certificate refusal waits for the page's own navigation to commit before it counts as the page's failure.
#[cfg(target_os = "macos")]
const CANDIDATE_WAIT: std::time::Duration = std::time::Duration::from_millis(1200);

/// Whether a certificate refusal of server `origin` is the failure of the page's own main navigation: an `https` load
/// is pending and uncommitted when the refusal arrived and still the same open (the same open token: reopening the
/// same address is another open) after the wait, and it is a load of that server. A sub-resource of a loaded page
/// (nothing pending, or the load committed) never is, and a page over plain http is never failed by an https
/// sub-resource. The navigation generation is not compared: the engine's own start event of the same load moves it
/// during the wait.
///
/// ACCEPTED RESIDUAL (LOW, availability only): the challenge names only host and port, so an https sub-resource of
/// the OLD page to the same host:port as a NEW https load that stays uncommitted for longer than the wait is
/// indistinguishable from that load's own refusal. Then the new load is ended as failed (fail-closed: reads and
/// captures are refused with a fixed reason, never the old page's content); the next open clears it. No sound fix
/// exists with this challenge API (it carries no request identity).
fn candidate_confirmed(
    at_refusal: Option<&(url::Url, u64)>,
    after_wait: Option<&(url::Url, u64)>,
    origin: &str,
) -> bool {
    matches!((at_refusal, after_wait), (Some(first), Some(later))
        if first.1 == later.1
            && first.0 == later.0
            && first.0.scheme() == "https"
            && same_server(origin, &first.0))
}

/// A stable label for the engine's error code, so no engine text (which may name an address) reaches the log.
fn failure_label(code: i64) -> &'static str {
    match code {
        -1003 | -1006 => "site address could not be found",
        -1001 => "connection timed out",
        -1204..=-1201 => "untrusted certificate",
        -1206 | -1205 => "client certificate not accepted",
        -1200 => "secure connection failed",
        _ => "network connection failed",
    }
}

/// The request row of a main document `WebKit` could not load: the address that failed (and the page's address, for a
/// redirect that failed on the way) with a fixed label and the engine's stable code, never engine or page text. No
/// method: the engine did not say which.
fn failed_document(
    failure: &vw_platform::webview::navigation_failed_event::NavigationFailure,
    current: Option<&url::Url>,
) -> Value {
    let error = format!(
        "{} ({} {})",
        failure_label(failure.code),
        failure.domain,
        failure.code
    );
    let url = failure
        .url
        .clone()
        .or_else(|| current.map(ToString::to_string))
        .unwrap_or_default();
    let mut row = json!({
        "url": url,
        "type": "Document",
        "finished": true,
        "error": error,
    });
    if let Some(current) = current {
        row["finalUrl"] = json!(current.as_str());
    }
    row
}

/// A confirmed failure of the page's main navigation: the rows of the page before it no longer describe this
/// document, so the log starts again with the failed document alone, and the page's in-flight requests are retired
/// (their late steps are ignored). Same lock order as a request step: request state, then the log.
fn record_failure(requests: &Mutex<Requests>, log: &Shared, row: Value) {
    let mut requests = requests.lock().unwrap_or_else(PoisonError::into_inner);
    requests.retire_all();
    let mut log = lock(log);
    log.reset();
    log.start(row);
}

fn response(event: &RequestEvent) -> Value {
    let mut fields = json!({"fromCache":event.from_cache});
    if event.status > 0 {
        fields["status"] = json!(event.status);
        fields["finalUrl"] = json!(event.response_url.as_ref().unwrap_or(&event.url));
    }
    if let Some(headers) = &event.response_headers {
        fields["responseHeaders"] = json!(headers.values);
        fields["responseHeadersTruncated"] = json!(headers.truncated);
    }
    fields
}

#[cfg(target_os = "macos")]
pub(super) fn install(
    view: *mut std::ffi::c_void,
    log: Shared,
    label: &str,
    hooks: std::sync::Arc<dyn vw_preview::PreviewHooks>,
) -> Result<(), String> {
    use std::sync::Arc;
    // A content-rule block never starts a resource load, so the request watch below never sees it; WebKit reports it
    // to the navigation delegate instead (`content_rule_event`).
    let rule_label = label.to_owned();
    let failure_hooks = hooks.clone();
    let failure_log = log.clone();
    vw_platform::webview::content_rule_event::watch(
        label,
        Arc::new(move |action| {
            if let Some((host, port)) =
                own_address_block(&action, &rule_label, &vw_netguard::own::own_addresses())
            {
                hooks.content_rule_refused_own_address(&rule_label, &host, port);
            }
        }),
    );
    // A main-frame navigation that failed (refused connection, untrusted certificate, lookup, timeout) never reaches the
    // resource-load watch below, and Tauri's page-load callback never reports its end: the engine's own failure is
    // recorded here as the main document's request, then the load ends (`main_load_failed`).
    let failure_label = label.to_owned();
    let requests = Arc::new(Mutex::new(Requests::default()));
    let failure_requests = requests.clone();
    vw_platform::webview::navigation_failed_event::watch(
        label,
        Arc::new(move |failure| {
            let hooks = failure_hooks.clone();
            let log = failure_log.clone();
            let label = failure_label.clone();
            let requests = failure_requests.clone();
            let Some(origin) = failure.origin.clone() else {
                // The engine's own report for the active main navigation (the delegate checked its identity). The
                // row is written by the same step that ends the load, and only if a load is still running.
                let current = hooks.current_url(&label);
                let row = failed_document(&failure, current.as_ref());
                hooks.main_load_failed_for(&label, None, &mut || {
                    record_failure(&requests, &log, row.clone());
                });
                return;
            };
            // A certificate refusal names no navigation: a sub-resource of a loaded page gets the same challenge. It
            // counts only when the page's own https load is pending and uncommitted now and still the same open
            // after a wait (see `candidate_confirmed`).
            let Some(first) = hooks.main_load_uncommitted(&label) else {
                return;
            };
            if first.0.scheme() != "https" || !same_server(&origin, &first.0) {
                return;
            }
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(CANDIDATE_WAIT).await;
                let later = hooks.main_load_uncommitted(&label);
                if candidate_confirmed(Some(&first), later.as_ref(), &origin) {
                    // Confirmed against the open token and applied in ONE step: a load reopened since (even the same
                    // address) is not failed, and no row is written for it.
                    let row = failed_document(&failure, Some(&first.0));
                    hooks.main_load_failed_for(&label, Some(first.1), &mut || {
                        record_failure(&requests, &log, row.clone());
                    });
                }
            });
        }),
    );
    let watch_requests = requests.clone();
    let attached = vw_platform::webview::request_watch_mac::attach(
        view,
        Arc::new(move |event| {
            let mut requests = watch_requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            requests.record(&log, &event);
        }),
    );
    if attached {
        Ok(())
    } else {
        Err("macOS did not expose its request observation interface. Update macOS and restart Vibe Work, then retry network.list; inspect the page in developer tools if it still fails.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use vw_platform::webview::request_event::HeaderFields;

    fn log() -> Shared {
        Arc::new(Mutex::new(super::super::Log::default()))
    }
    fn event(id: u64, step: RequestStep) -> RequestEvent {
        RequestEvent {
            id,
            step,
            url: format!("https://example.test/{id}"),
            response_url: None,
            method: "GET".into(),
            resource_type: 5,
            status: 0,
            from_cache: false,
            main_document: false,
            request_headers: None,
            response_headers: None,
            error: None,
        }
    }
    fn nav(url: &str, token: u64) -> (url::Url, u64) {
        (url::Url::parse(url).unwrap(), token)
    }
    /// A certificate refusal names no navigation: only the page's own pending, uncommitted load can make it a failure.
    #[test]
    fn a_certificate_refusal_is_the_pages_only_while_its_own_load_is_uncommitted() {
        let page = nav("https://127.0.0.1:18443/ordinary", 4);
        let origin = "127.0.0.1:18443";
        // The page's own load never committed: the refusal is its failure.
        assert!(candidate_confirmed(Some(&page), Some(&page), origin));
        // A sub-resource of a loaded page: nothing pending when it arrived, or the load committed meanwhile.
        assert!(!candidate_confirmed(None, None, origin));
        assert!(!candidate_confirmed(Some(&page), None, origin));
        assert!(!candidate_confirmed(None, Some(&page), origin));
        // The same address opened or reloaded again during the wait is another open (a new token): not that load.
        assert!(!candidate_confirmed(
            Some(&page),
            Some(&nav("https://127.0.0.1:18443/ordinary", 5)),
            origin
        ));
        // Another navigation took over.
        assert!(!candidate_confirmed(
            Some(&page),
            Some(&nav("https://127.0.0.1:18443/other", 4)),
            origin
        ));
        // Another server's refusal while the page loads.
        assert!(!candidate_confirmed(
            Some(&page),
            Some(&page),
            "cdn.example:443"
        ));
        // A page over plain http is never failed by an https sub-resource of the same host and port.
        let plain = nav("http://127.0.0.1:18445/page", 2);
        assert!(!candidate_confirmed(
            Some(&plain),
            Some(&plain),
            "127.0.0.1:18445"
        ));
    }
    #[test]
    fn a_failed_main_navigation_is_a_finished_document_row_with_a_fixed_label() {
        use vw_platform::webview::navigation_failed_event::NavigationFailure;
        let failure = NavigationFailure {
            domain: "NSURLErrorDomain".into(),
            code: -1004,
            description: "Could not connect to http://user:secret@127.0.0.1:8099/new?token=abc"
                .into(),
            url: Some("http://127.0.0.1:8099/new".into()),
            origin: None,
        };
        let current = url::Url::parse("http://127.0.0.1:8099/new").unwrap();
        let log = log();
        record_failure(
            &Mutex::new(Requests::default()),
            &log,
            failed_document(&failure, Some(&current)),
        );
        let rows = lock(&log).snapshot().unwrap();
        let row = &rows["requests"][0];
        assert_eq!(row["type"], "Document");
        assert_eq!(row["finished"], true);
        assert_eq!(row["url"], "http://127.0.0.1:8099/new");
        assert_eq!(row["finalUrl"], "http://127.0.0.1:8099/new");
        // The label is fixed by the code: the engine's own text (which may name an address) never reaches the row.
        assert_eq!(
            row["error"],
            "network connection failed (NSURLErrorDomain -1004)"
        );
        assert!(row.get("method").is_none(), "{row}");
        for (code, label) in [
            (-1003, "site address could not be found"),
            (-1006, "site address could not be found"),
            (-1001, "connection timed out"),
            (-1202, "untrusted certificate"),
            (-1201, "untrusted certificate"),
            (-1205, "client certificate not accepted"),
            (-1206, "client certificate not accepted"),
            (-1200, "secure connection failed"),
            (-1005, "network connection failed"),
        ] {
            assert_eq!(failure_label(code), label, "{code}");
        }
        // Without the error's own address the page's address names the failed document.
        let bare = NavigationFailure {
            url: None,
            ..failure
        };
        assert_eq!(
            failed_document(&bare, Some(&current))["url"],
            "http://127.0.0.1:8099/new"
        );
    }
    /// The old page's in-flight request ends with the failure: its late redirect or completion adds no row after the
    /// failed document.
    #[test]
    fn a_late_step_of_the_old_pages_request_cannot_re_add_a_row_after_a_failure() {
        use vw_platform::webview::navigation_failed_event::NavigationFailure;
        let log = log();
        let requests = Mutex::new(Requests::default());
        {
            let mut watch = requests.lock().unwrap();
            let mut page = event(1, RequestStep::Sent);
            page.main_document = true;
            watch.record(&log, &page);
            watch.record(&log, &event(2, RequestStep::Sent));
        }
        let failure = NavigationFailure {
            domain: "NSURLErrorDomain".into(),
            code: -1004,
            description: String::new(),
            url: Some("http://127.0.0.1:8099/b".into()),
            origin: None,
        };
        record_failure(&requests, &log, failed_document(&failure, None));
        {
            let mut watch = requests.lock().unwrap();
            let mut redirect = event(2, RequestStep::Redirected);
            redirect.url = "https://example.test/late".into();
            redirect.status = 302;
            watch.record(&log, &redirect);
            let mut done = event(1, RequestStep::Completed);
            done.status = 200;
            watch.record(&log, &done);
            assert!(watch.ids.is_empty());
        }
        let rows = lock(&log).snapshot().unwrap();
        let rows = rows["requests"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["type"], "Document");
    }
    /// The earlier page's rows do not stay beside a confirmed failure of the next navigation.
    #[test]
    fn a_confirmed_failure_leaves_only_the_failed_document_in_the_log() {
        use vw_platform::webview::navigation_failed_event::NavigationFailure;
        let log = log();
        let mut watch = Requests::default();
        let mut page = event(1, RequestStep::Sent);
        page.main_document = true;
        watch.record(&log, &page);
        watch.record(&log, &event(2, RequestStep::Sent));
        assert_eq!(
            lock(&log).snapshot().unwrap()["requests"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let failure = NavigationFailure {
            domain: "NSURLErrorDomain".into(),
            code: -1004,
            description: String::new(),
            url: Some("http://127.0.0.1:8099/b".into()),
            origin: None,
        };
        let requests = Mutex::new(Requests::default());
        record_failure(&requests, &log, failed_document(&failure, None));
        let rows = lock(&log).snapshot().unwrap();
        let rows = rows["requests"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["url"], "http://127.0.0.1:8099/b");
        assert_eq!(rows[0]["type"], "Document");
    }
    #[test]
    fn mac_requests_keep_real_headers_status_errors_and_redirects_in_their_own_view() {
        let (a, b) = (log(), log());
        let mut watch = Requests::default();
        let mut sent = event(1, RequestStep::Sent);
        sent.request_headers = Some(HeaderFields {
            values: [("Accept".into(), "application/json".into())].into(),
            truncated: false,
        });
        watch.record(&a, &sent);
        let mut redirect = event(1, RequestStep::Redirected);
        redirect.url = "https://example.test/final".into();
        redirect.response_url = Some("https://example.test/1".into());
        redirect.status = 302;
        watch.record(&a, &redirect);
        let mut response = event(1, RequestStep::Response);
        response.url = "https://example.test/final".into();
        response.status = 503;
        response.response_headers = Some(HeaderFields {
            values: [("Content-Type".into(), "application/json".into())].into(),
            truncated: true,
        });
        watch.record(&a, &response);
        let mut done = event(1, RequestStep::Completed);
        done.status = 503;
        done.error = Some("connection closed".into());
        watch.record(&a, &done);
        let rows = lock(&a).snapshot().unwrap();
        assert_eq!(
            rows["requests"][0]["requestHeaders"]["Accept"],
            "application/json"
        );
        assert_eq!(rows["requests"][0]["status"], 302);
        assert_eq!(rows["requests"][0]["finalUrl"], "https://example.test/1");
        assert_eq!(rows["requests"][1]["status"], 503);
        assert_eq!(
            rows["requests"][1]["responseHeaders"]["Content-Type"],
            "application/json"
        );
        assert_eq!(rows["requests"][1]["responseHeadersTruncated"], true);
        assert_eq!(rows["requests"][1]["error"], "connection closed");
        assert_eq!(rows["requests"][1]["finished"], true);
        assert_eq!(lock(&b).snapshot().unwrap()["requests"], json!([]));
        assert!(watch.ids.is_empty());
    }
    #[test]
    fn mac_navigation_resets_rows_and_late_old_callbacks_do_not_reappear() {
        let log = log();
        let mut watch = Requests::default();
        watch.record(&log, &event(1, RequestStep::Sent));
        let mut nav = event(2, RequestStep::Sent);
        nav.main_document = true;
        watch.record(&log, &nav);
        let mut late = event(1, RequestStep::Completed);
        late.from_cache = true;
        late.main_document = true;
        watch.record(&log, &late);
        assert_eq!(
            lock(&log).snapshot().unwrap()["requests"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            lock(&log).snapshot().unwrap()["requests"][0]["url"],
            "https://example.test/2"
        );
    }
    #[test]
    fn mac_cached_completions_without_a_send_are_observed_and_logs_are_bounded() {
        let log = log();
        let mut watch = Requests::default();
        let mut cached = event(1, RequestStep::Completed);
        cached.from_cache = true;
        cached.status = 200;
        watch.record(&log, &cached);
        assert_eq!(
            lock(&log).snapshot().unwrap()["requests"][0]["fromCache"],
            true
        );
        for id in 2..900 {
            watch.record(&log, &event(id, RequestStep::Sent));
        }
        let snapshot = lock(&log).snapshot().unwrap();
        assert_eq!(snapshot["requests"].as_array().unwrap().len(), 256);
        assert!(snapshot["dropped"].as_u64().unwrap() > 0);
        assert!(watch.ids.len() <= 512);
    }

    /// PREDICT (written before the change): `own_address_block` did not exist (compile red); the old classifier read
    /// request-watch completions, which a content-rule block never produces.
    #[test]
    fn own_list_block_of_this_macs_address_is_the_own_address_refusal() {
        let own = ["10.55.5.19".parse().unwrap(), "fd00::5".parse().unwrap()];
        let action = |list: &str, url: &str, blocked_load: bool| ContentRuleAction {
            list: list.into(),
            url: url.into(),
            blocked_load,
        };
        let label = "preview-7";
        let check = |a: ContentRuleAction| own_address_block(&a, label, &own);
        assert_eq!(
            check(action(
                label,
                "http://10.55.5.19:18115/p.txt?secret=1",
                true
            )),
            Some(("10.55.5.19".to_owned(), 18115))
        );
        assert_eq!(
            check(action(label, "https://10.55.5.19/", true)),
            Some(("10.55.5.19".to_owned(), 443))
        );
        assert_eq!(
            check(action(label, "http://[fd00::5]:81/", true)),
            Some(("fd00::5".to_owned(), 81))
        );
        assert_eq!(
            check(action(label, "http://[::ffff:10.55.5.19]:81/", true)),
            Some(("10.55.5.19".to_owned(), 81))
        );
        // Not this refusal: another list, no block, loopback, another address, a name, another scheme.
        assert_eq!(
            check(action("shields", "http://10.55.5.19:81/", true)),
            None
        );
        assert_eq!(check(action(label, "http://10.55.5.19:81/", false)), None);
        assert_eq!(check(action(label, "http://127.0.0.1:81/", true)), None);
        assert_eq!(check(action(label, "http://10.55.5.20:81/", true)), None);
        assert_eq!(check(action(label, "http://host.local:81/", true)), None);
        assert_eq!(check(action(label, "ftp://10.55.5.19/", true)), None);
        assert_eq!(check(action(label, "not a url", true)), None);
    }
}
