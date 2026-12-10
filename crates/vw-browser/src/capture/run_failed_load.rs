//! Capture-specific wording for a failed native document load. Called only after a capture step fails, and by
//! the capture's own check of a document the app's network guard could not load.
//! Uses current-mount native request records and the guard's typed failure; page text never enters the answer and
//! a page or a server cannot choose the reason.

use serde_json::Value;
use vw_preview::{LoadFailure, NetworkFailure};

use crate::driver::{ActError, Browser, failed, refused};

const PROXY: &str = "The page did not load because the proxy connection failed. No complete capture was saved. Ask the user to check the proxy address and its port in Settings > Network, and that this computer is on the company network or VPN. Then reload the page and try again.";
const NAME_NOT_FOUND: &str = "The page did not load because the site address could not be found. No complete capture was saved. Check that the address is spelled right, and ask the user to check their network. Then reload the page and try again.";
const TIMED_OUT: &str = "The page did not load because the connection timed out. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";
const NETWORK: &str = "The page did not load because its network connection failed. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";
const ERROR_PAGE: &str = "The page did not load: the browser showed its own error page instead of the site. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";
const STILL_LOADING: &str = "The page is still loading, so capture could not read it yet. No complete capture was saved. Wait for the page to finish or reload it, then try again.";
const UNREAD: &str = "The page could not be read: it may still be loading, or it may have failed to load. No complete capture was saved. Reload the page. If it still fails to load, ask the user to check their network and the proxy in Settings > Network.";

// The guard knows the address and the failure, not which request to that address caused it.
const GUARD_PROXY: &str = "While the page was loading, a connection to its address could not be opened because the proxy connection failed. No complete capture was saved. Ask the user to check the proxy address and its port in Settings > Network, and that this computer is on the company network or VPN. Then reload the page and try again.";
const GUARD_NAME: &str = "While the page was loading, a connection to its address could not be opened because the site address could not be found. No complete capture was saved. Check that the address is spelled right, and ask the user to check their network. Then reload the page and try again.";
const GUARD_TIMEOUT: &str = "While the page was loading, an operation for its address timed out. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";
const GUARD_NETWORK: &str = "While the page was loading, the network connection to its address failed. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";

/// The answer for a page the app's own network guard answered itself: chosen from the guard's typed failure. A
/// network failure gets the decided sentence of its reason; a policy refusal keeps its own sentence.
pub(super) fn guard_error(failure: LoadFailure) -> ActError {
    match failure {
        LoadFailure::Network(NetworkFailure::Proxy) => failed(GUARD_PROXY),
        LoadFailure::Network(NetworkFailure::TimedOut) => failed(GUARD_TIMEOUT),
        LoadFailure::Network(NetworkFailure::NameNotFound) => failed(GUARD_NAME),
        LoadFailure::Network(NetworkFailure::Other) => failed(GUARD_NETWORK),
        LoadFailure::Refused(sentence) => refused(sentence),
        LoadFailure::Loading => failed(STILL_LOADING),
    }
}

fn recorded_main_failure<'a>(records: &'a Value, current_url: Option<&str>) -> Option<&'a str> {
    let requests = records["requests"].as_array()?;
    requests.iter().enumerate().find_map(|(index, row)| {
        let error = row["error"].as_str()?;
        if row["finished"] != true || error.is_empty() {
            return None;
        }
        let document = row["type"] == "Document";
        let first_untyped = index == 0 && (row.get("type").is_none() || row["type"].is_number());
        if !document && !first_untyped {
            return None;
        }
        let same_url = current_url.is_some_and(|url| {
            row["url"].as_str() == Some(url) || row["finalUrl"].as_str() == Some(url)
        });
        same_url.then_some(error)
    })
}

/// The engine's error text without the page's own address. A host name is chosen by the page, a link or a
/// redirect and some engines write it into their error text, so a name such as `err_timed_out.example` must not be
/// able to choose the reason. An address the engine spells another way (an international name) is not removed.
fn without_address(text: &str, url: Option<&str>) -> String {
    let mut text = text.to_ascii_lowercase();
    let Some(url) = url.and_then(|url| url::Url::parse(url).ok()) else {
        return text;
    };
    for part in [url.as_str(), url.host_str().unwrap_or_default()] {
        if !part.is_empty() {
            text = text.replace(&part.to_ascii_lowercase(), " ");
        }
    }
    text
}

/// The sentence for an engine's own error text of the main document, or `None` for a cancelled load.
fn fixed_reason(error: &str, url: Option<&str>) -> Option<&'static str> {
    let text = without_address(error, url);
    if text.contains("aborted")
        || text.contains("cancelled")
        || text.contains("canceled")
        || text.contains("-999")
    {
        return None;
    }
    Some(
        if text.contains("err_proxy_connection_failed")
            || text.contains("err_tunnel_connection_failed")
            || text.contains("could not connect to proxy")
            || text.contains("proxy server could not be reached")
        {
            PROXY
        } else if text.contains("err_name_not_resolved")
            || text.contains("name not resolved")
            || text.contains("name or service not known")
            || text.contains("dns")
            || text.contains("cannot find host")
            || text.contains("hostname could not be found")
            || text.contains("nsurlerrordomain -1003)")
            || text.contains("nsurlerrordomain -1006)")
        {
            NAME_NOT_FOUND
        } else if text.contains("err_timed_out")
            || text.contains("err_connection_timed_out")
            || text.contains("timed out")
            || text.contains("timeout")
            || text.contains("nsurlerrordomain -1001)")
        {
            TIMED_OUT
        } else {
            NETWORK
        },
    )
}

/// A failure from the current main document, established by the producer.
#[derive(Clone, Copy)]
pub(super) enum Unreadable {
    MissingMain,
    ErrorPage,
}

pub(super) async fn message(
    browser: &Browser,
    session_id: &str,
    kind: Unreadable,
) -> Option<String> {
    let chrome_error = matches!(kind, Unreadable::ErrorPage);
    let before = browser.service().load_state(session_id)?;
    let mount = browser.read_mount.as_ref()?;
    let records = tokio::time::timeout(
        std::time::Duration::from_millis(800),
        browser.service().network_records(mount),
    )
    .await
    .ok()
    .and_then(Result::ok);
    if browser.check_read_mount().is_err()
        || browser.service().load_state(session_id) != Some(before.clone())
    {
        return None;
    }
    if before.loading && !chrome_error {
        return Some(STILL_LOADING.into());
    }
    if let Some(reason) = records
        .as_ref()
        .and_then(|records| recorded_main_failure(records, before.url.as_deref()))
        && let Some(sentence) = fixed_reason(reason, before.url.as_deref())
    {
        return Some(sentence.to_owned());
    }
    Some(if chrome_error { ERROR_PAGE } else { UNREAD }.into())
}

/// A capture sentence as a read's: a read saves nothing and its retry is `browser_read`.
fn for_read(sentence: &str) -> String {
    sentence
        .replace(" No complete capture was saved.", "")
        .replace(
            "Then reload the page and try again.",
            "Then reload the page and call browser_read again.",
        )
}

/// The confirmed reason a read of this page found nothing readable, for the agent; `None` when no engine or guard
/// reason is confirmed for the current main document (the read keeps its own generic sentence). Same sources and
/// guards as [`message`]: the guard's typed failure, else the current mount's native request record of the main
/// document. A policy refusal or a load still running never becomes a read reason here.
pub(crate) async fn read_reason(browser: &Browser, session_id: &str) -> Option<String> {
    let service = browser.service();
    match service.load_failure(session_id) {
        Some(LoadFailure::Network(failure)) => {
            let sentence = match failure {
                NetworkFailure::Proxy => GUARD_PROXY,
                NetworkFailure::TimedOut => GUARD_TIMEOUT,
                NetworkFailure::NameNotFound => GUARD_NAME,
                NetworkFailure::Other => GUARD_NETWORK,
            };
            return Some(for_read(sentence));
        }
        // The guard's own refusal is the app's answer, never the engine's reason: the engine only says its tunnel failed.
        // A navigation pending over the guard's earlier page has no reason yet.
        Some(LoadFailure::Refused(_) | LoadFailure::Loading) => return None,
        None => {}
    }
    let before = service.load_state(session_id)?;
    let mount = service.page_mount(session_id)?;
    let records = tokio::time::timeout(
        std::time::Duration::from_millis(800),
        service.network_records(&mount),
    )
    .await
    .ok()
    .and_then(Result::ok)?;
    if service.page_mount(session_id).as_ref() != Some(&mount)
        || service.load_state(session_id) != Some(before.clone())
        || before.loading
    {
        return None;
    }
    let reason = recorded_main_failure(&records, before.url.as_deref())?;
    fixed_reason(reason, before.url.as_deref()).map(for_read)
}

#[cfg(test)]
mod tests {
    use super::{
        ERROR_PAGE, GUARD_NAME, GUARD_NETWORK, GUARD_PROXY, GUARD_TIMEOUT, NAME_NOT_FOUND, NETWORK,
        PROXY, TIMED_OUT, fixed_reason, guard_error, recorded_main_failure,
    };
    use crate::sessions::Outcome;
    use serde_json::json;
    use vw_preview::{LoadFailure, NetworkFailure};

    #[test]
    fn guard_network_wording_covers_connection_and_response_failures() {
        assert_eq!(
            GUARD_NETWORK,
            "While the page was loading, the network connection to its address failed. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again."
        );
    }

    #[test]
    fn all_three_native_log_shapes_find_only_the_current_main_failure() {
        let url = "https://example.test/";
        let windows = json!({"requests":[{"url":url,"type":"Document","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true}]});
        let mac = json!({"requests":[{"url":url,"type":0,"error":"Could not connect to proxy","finished":true}]});
        let linux =
            json!({"requests":[{"url":url,"error":"Name or service not known","finished":true}]});
        let sentence = |records| {
            fixed_reason(
                recorded_main_failure(records, Some(url)).unwrap(),
                Some(url),
            )
            .unwrap()
        };
        assert_eq!(sentence(&windows), PROXY);
        assert_eq!(sentence(&mac), PROXY);
        assert_eq!(sentence(&linux), NAME_NOT_FOUND);
    }

    #[test]
    fn second_chat_subresource_and_missing_native_reason_cannot_select_a_cause() {
        let records = json!({"requests":[
            {"url":"https://other.test/","type":"Document","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true},
            {"url":"https://example.test/logo.png","type":"Image","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true}
        ]});
        assert!(recorded_main_failure(&records, Some("https://example.test/")).is_none());
        assert!(
            recorded_main_failure(&json!({"requests":[]}), Some("https://example.test/")).is_none()
        );
        assert!(recorded_main_failure(&json!({"requests":[{"url":"https://example.test/","type":"Document","error":"secret","finished":false}]}),Some("https://example.test/")).is_none());
        assert_eq!(
            fixed_reason("upstream secret=fixture-key", None),
            Some(NETWORK)
        );
        assert!(fixed_reason("net::ERR_ABORTED", None).is_none());
        assert!(fixed_reason("NSURLErrorCancelled -999", None).is_none());
        assert_eq!(
            fixed_reason("net::ERR_NAME_NOT_RESOLVED", None),
            Some(NAME_NOT_FOUND)
        );
        assert_eq!(fixed_reason("net::ERR_TIMED_OUT", None), Some(TIMED_OUT));
        assert_eq!(
            fixed_reason("net::ERR_CONNECTION_TIMED_OUT", None),
            Some(TIMED_OUT)
        );
    }

    /// The rows the macOS engine records for a main document `WebKit` could not load carry its own error text and
    /// stable code (`vw-webview` `request_log::macos::failed_document`); the localized words are not what decides.
    #[test]
    fn a_wkwebview_failed_navigation_row_names_its_reason() {
        let url = "http://127.0.0.1:8099/new";
        let row = |error: &str| json!({"requests":[{"url":url,"finalUrl":url,"type":"Document","error":error,"finished":true}]});
        let sentence = |error: &str| {
            let records = row(error);
            fixed_reason(
                recorded_main_failure(&records, Some(url)).unwrap(),
                Some(url),
            )
        };
        assert_eq!(
            sentence("Could not connect to the server. (NSURLErrorDomain -1004)"),
            Some(NETWORK)
        );
        assert_eq!(
            sentence("The certificate for this server is invalid. (NSURLErrorDomain -1202)"),
            Some(NETWORK)
        );
        assert_eq!(
            sentence(
                "A server with the specified hostname could not be found. (NSURLErrorDomain -1003)"
            ),
            Some(NAME_NOT_FOUND)
        );
        assert_eq!(
            sentence("Ein Server mit dem angegebenen Hostnamen (NSURLErrorDomain -1003)"),
            Some(NAME_NOT_FOUND)
        );
        assert_eq!(
            sentence("The request timed out. (NSURLErrorDomain -1001)"),
            Some(TIMED_OUT)
        );
        assert_eq!(
            sentence("Zeitüberschreitung (NSURLErrorDomain -1001)"),
            Some(TIMED_OUT)
        );
        assert_eq!(sentence("cancelled (NSURLErrorDomain -999)"), None);
        // The fixed labels the macOS row carries (`request_log::macos::failure_label`).
        assert_eq!(
            sentence("site address could not be found (NSURLErrorDomain -1003)"),
            Some(NAME_NOT_FOUND)
        );
        assert_eq!(
            sentence("connection timed out (NSURLErrorDomain -1001)"),
            Some(TIMED_OUT)
        );
        assert_eq!(
            sentence("untrusted certificate (NSURLErrorDomain -1202)"),
            Some(NETWORK)
        );
        assert_eq!(
            sentence("network connection failed (NSURLErrorDomain -1004)"),
            Some(NETWORK)
        );
    }

    #[test]
    fn a_host_name_chosen_by_the_page_cannot_choose_the_reason() {
        // Some engines write the address into their error text: the name is the page's choice, not the engine's.
        let url = "http://err_proxy_connection_failed.example/";
        let error =
            "Error resolving 'err_proxy_connection_failed.example': Name or service not known";
        assert_eq!(fixed_reason(error, Some(url)), Some(NAME_NOT_FOUND));
        let url = "http://dns-timed-out.test:8080/start";
        assert_eq!(
            fixed_reason(
                "could not connect to dns-timed-out.test:8080/start: timeout",
                Some(url)
            ),
            Some(TIMED_OUT)
        );
        // Without the address the engine's own words still choose.
        assert_eq!(
            fixed_reason("Could not connect to proxy", Some("http://example.test/")),
            Some(PROXY)
        );
    }

    #[test]
    fn each_guard_failure_has_its_own_decided_sentence() {
        for (failure, sentence) in [
            (NetworkFailure::Proxy, GUARD_PROXY),
            (NetworkFailure::TimedOut, GUARD_TIMEOUT),
            (NetworkFailure::NameNotFound, GUARD_NAME),
            (NetworkFailure::Other, GUARD_NETWORK),
        ] {
            let error = guard_error(LoadFailure::Network(failure));
            assert_eq!(
                (error.outcome, error.text.as_str()),
                (Outcome::Failed, sentence)
            );
        }
        let own =
            "Vibe Work's browser does not open this address: private.test resolves to 10.20.30.40.";
        let error = guard_error(LoadFailure::Refused(own.to_owned()));
        assert_eq!(
            (error.outcome, error.text.as_str()),
            (Outcome::Refused, own)
        );
        for sentence in [PROXY, NAME_NOT_FOUND, TIMED_OUT, NETWORK, ERROR_PAGE] {
            assert!(
                sentence.starts_with("The page did not load")
                    && sentence.contains("No complete capture was saved.")
                    && sentence.ends_with("Then reload the page and try again."),
                "{sentence}"
            );
            assert!(!sentence.contains("Check your"), "{sentence}");
        }
    }
}
