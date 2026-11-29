//! Capture-specific wording for a failed native document load. Called only after a capture step fails.
//! Uses current-mount native request records; page text and native error strings never enter the answer.

use serde_json::Value;

use crate::driver::Browser;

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

fn fixed_reason(error: &str) -> Option<&'static str> {
    let text = error.to_ascii_lowercase();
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
            "The page did not load because the proxy connection failed. No complete capture was saved. Check the proxy in Settings > Network. Reload the page, then try again."
        } else if text.contains("err_name_not_resolved")
            || text.contains("name not resolved")
            || text.contains("name or service not known")
            || text.contains("dns")
            || text.contains("cannot find host")
        {
            "The page did not load because the site address could not be found. No complete capture was saved. Check the address and your network. Reload the page, then try again."
        } else if text.contains("err_timed_out")
            || text.contains("err_connection_timed_out")
            || text.contains("timed out")
            || text.contains("timeout")
        {
            "The page did not load because the connection timed out. No complete capture was saved. Check your network or proxy settings. Reload the page, then try again."
        } else {
            "The page did not load because its network connection failed. No complete capture was saved. Check your network or proxy settings. Reload the page, then try again."
        },
    )
}

pub(super) async fn message(browser: &Browser, session_id: &str, error: &str) -> Option<String> {
    let chrome_error = error.contains("chrome-error:");
    let missing_main = error.contains("the main document is unavailable");
    if !chrome_error && !missing_main {
        return None;
    }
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
        return Some("The page is still loading, so capture could not read it yet. No complete capture was saved. Wait for the page to finish or reload it, then try again.".into());
    }
    if let Some(reason) = records
        .as_ref()
        .and_then(|records| recorded_main_failure(records, before.url.as_deref()))
        && let Some(sentence) = fixed_reason(reason)
    {
        return Some(sentence.to_owned());
    }
    if chrome_error {
        Some("The browser returned an error page, so capture could not read it. No complete capture was saved. Check your network or proxy settings, reload the page, then try again.".into())
    } else {
        Some("The page could not be read; it may still be loading or may have failed to load. No complete capture was saved. Reload the page. If it still fails to load, check your network or proxy settings.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::{fixed_reason, recorded_main_failure};
    use serde_json::json;

    #[test]
    fn all_three_native_log_shapes_find_only_the_current_main_failure() {
        let url = "https://example.test/";
        let windows = json!({"requests":[{"url":url,"type":"Document","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true}]});
        let mac = json!({"requests":[{"url":url,"type":0,"error":"Could not connect to proxy","finished":true}]});
        let linux =
            json!({"requests":[{"url":url,"error":"Name or service not known","finished":true}]});
        assert!(
            fixed_reason(recorded_main_failure(&windows, Some(url)).unwrap())
                .unwrap()
                .contains("proxy connection failed")
        );
        assert!(
            fixed_reason(recorded_main_failure(&mac, Some(url)).unwrap())
                .unwrap()
                .contains("proxy connection failed")
        );
        assert!(
            fixed_reason(recorded_main_failure(&linux, Some(url)).unwrap())
                .unwrap()
                .contains("site address could not be found")
        );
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
        assert!(
            !fixed_reason("upstream secret=fixture-key")
                .unwrap()
                .contains("fixture-key")
        );
        assert!(fixed_reason("net::ERR_ABORTED").is_none());
        assert!(fixed_reason("NSURLErrorCancelled -999").is_none());
        assert!(
            fixed_reason("net::ERR_NAME_NOT_RESOLVED")
                .unwrap()
                .contains("site address could not be found")
        );
        assert!(
            fixed_reason("net::ERR_TIMED_OUT")
                .unwrap()
                .contains("connection timed out")
        );
        assert!(
            fixed_reason("net::ERR_CONNECTION_TIMED_OUT")
                .unwrap()
                .contains("connection timed out")
        );
    }
}
