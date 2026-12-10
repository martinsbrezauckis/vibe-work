//! A `browser_read` of a page that did not load names the engine's confirmed reason, as a capture does.
//!
//! PREDICT (before the change): the read answers only "the main document is unavailable" or the generic error-page
//! sentence, whatever reason the engine's request records confirm; the capture of the same page names it.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;

use serde_json::json;
use std::sync::atomic::Ordering;
use support::{NoFetch, Rig, SESSION, URL};
use vw_browser::capture::{Target, parse};
use vw_browser::{ActError, Actor, ReadOptions};

const PROXY_READ: &str = "The page did not load because the proxy connection failed. Ask the user to check the proxy address and its port in Settings > Network, and that this computer is on the company network or VPN. Then reload the page and call browser_read again.";
const NAME_READ: &str = "The page did not load because the site address could not be found. Check that the address is spelled right, and ask the user to check their network. Then reload the page and call browser_read again.";
const GENERIC_ERROR_PAGE: &str = "The page did not load: the browser shows its own error page instead of the site. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and call browser_read again.";

async fn read_error(rig: &Rig) -> String {
    rig.browser
        .observe(SESSION, ReadOptions::default())
        .await
        .expect_err("a page that did not load is not a read")
}

#[tokio::test]
async fn missing_main_document_read_names_the_windows_style_reason() {
    let rig = Rig::new().await;
    rig.engine.read_main_missing.store(true, Ordering::Relaxed);
    *rig.engine.capture_native_requests.lock().unwrap() = Some(
        json!({"requests":[{"url":URL,"type":"Document","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true}]}),
    );
    assert_eq!(read_error(&rig).await, PROXY_READ);
}

#[tokio::test]
async fn missing_main_document_read_names_the_macos_style_reason() {
    let rig = Rig::new().await;
    rig.engine.read_main_missing.store(true, Ordering::Relaxed);
    *rig.engine.capture_native_requests.lock().unwrap() = Some(
        json!({"requests":[{"url":URL,"type":0,"error":"Could not connect to proxy","finished":true}]}),
    );
    assert_eq!(read_error(&rig).await, PROXY_READ);
}

#[tokio::test]
async fn error_page_read_names_the_recorded_reason() {
    let rig = Rig::new().await;
    *rig.engine.read_page_url.lock().unwrap() = Some("chrome-error://chromewebdata/".to_owned());
    *rig.engine.capture_native_requests.lock().unwrap() = Some(
        json!({"requests":[{"url":URL,"type":"Document","error":"net::ERR_NAME_NOT_RESOLVED","finished":true}]}),
    );
    assert_eq!(read_error(&rig).await, NAME_READ);
}

#[tokio::test]
async fn without_a_recorded_reason_the_read_keeps_its_generic_sentence() {
    let rig = Rig::new().await;
    *rig.engine.read_page_url.lock().unwrap() = Some("chrome-error://chromewebdata/".to_owned());
    *rig.engine.capture_native_requests.lock().unwrap() = Some(json!({"requests":[
        {"url":"https://second-chat.test/","type":"Document","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true}
    ]}));
    assert_eq!(read_error(&rig).await, GENERIC_ERROR_PAGE);
}

#[tokio::test]
async fn a_missing_main_document_without_a_reason_keeps_its_earlier_sentence() {
    let rig = Rig::new().await;
    rig.engine.read_main_missing.store(true, Ordering::Relaxed);
    assert_eq!(
        read_error(&rig).await,
        "the main frame changed while it was read"
    );
}

#[tokio::test]
async fn a_load_still_running_is_not_given_a_failure_reason() {
    let rig = Rig::new().await;
    rig.engine.read_main_missing.store(true, Ordering::Relaxed);
    *rig.engine.capture_native_requests.lock().unwrap() = Some(
        json!({"requests":[{"url":URL,"type":"Document","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true}]}),
    );
    let mount = rig.service.page_mount(SESSION).unwrap();
    assert!(rig.engine.hooks().page_event(
        &mount.label,
        vw_preview::PageEvent::Started(URL.parse().unwrap())
    ));
    let text = read_error(&rig).await;
    assert!(!text.contains("did not load"), "{text}");
}

const NETWORK_READ: &str = "The page did not load because its network connection failed. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and call browser_read again.";
const NETWORK_CAPTURE: &str = "The page did not load because its network connection failed. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";

/// The row the macOS engine records for a main document `WebKit` could not load (`request_log::macos`).
fn refused_row() -> serde_json::Value {
    json!({"requests":[{"url":URL,"finalUrl":URL,"type":"Document","method":"GET","finished":true,
        "error":"Could not connect to the server. (NSURLErrorDomain -1004)"}]})
}

fn label(rig: &Rig) -> String {
    rig.service.page_mount(SESSION).unwrap().label
}

/// The engine reports its failure of the load that is running (it named the navigation itself).
fn fail(rig: &Rig) -> bool {
    rig.engine
        .hooks()
        .main_load_failed_for(&label(rig), None, &mut || {})
}

/// A load of the fixture's address is running (as the app's own open leaves it).
fn loading(rig: &Rig) {
    assert!(rig.engine.hooks().page_event(
        &label(rig),
        vw_preview::PageEvent::Started(URL.parse().unwrap())
    ));
    assert!(rig.service.load_state(SESSION).unwrap().loading);
}

async fn capture(rig: &Rig) -> Result<serde_json::Value, ActError> {
    rig.browser
        .capture(
            SESSION,
            parse(&json!({"what":"page", "shotMethod":"stitch"})).unwrap(),
            Actor::User,
            Target {
                session_folder: &rig.dir,
                fetch: &NoFetch,
            },
        )
        .await
}

/// PREDICT (before the change): no engine callback ends a load `WebKit` failed, so the load stays "loading" for good
/// and a read of a new tab says "the main frame changed while it was read".
#[tokio::test]
async fn a_navigation_the_engine_failed_ends_the_load_and_a_read_names_the_reason() {
    let rig = Rig::new().await;
    rig.engine.read_main_missing.store(true, Ordering::Relaxed);
    *rig.engine.capture_native_requests.lock().unwrap() = Some(refused_row());
    loading(&rig);
    fail(&rig);
    assert!(!rig.service.load_state(SESSION).unwrap().loading);
    assert_eq!(read_error(&rig).await, NETWORK_READ);
}

/// The previous page stays on screen after a failed navigation and answers a read at the same address: it is never
/// given back as the page that failed.
#[tokio::test]
async fn the_page_still_on_screen_is_not_read_as_the_one_that_failed() {
    let rig = Rig::new().await;
    *rig.engine.capture_native_requests.lock().unwrap() = Some(refused_row());
    loading(&rig);
    fail(&rig);
    assert_eq!(read_error(&rig).await, NETWORK_READ);
    let text = capture(&rig)
        .await
        .expect_err("a failed page is not captured")
        .text;
    assert_eq!(text, NETWORK_CAPTURE);
}

#[tokio::test]
async fn a_failure_without_a_pending_load_changes_nothing_and_the_next_load_reads_again() {
    let rig = Rig::new().await;
    *rig.engine.capture_native_requests.lock().unwrap() = Some(refused_row());
    fail(&rig);
    rig.browser
        .observe(SESSION, ReadOptions::default())
        .await
        .expect("no load was pending, so nothing failed");
    loading(&rig);
    fail(&rig);
    assert_eq!(read_error(&rig).await, NETWORK_READ);
    loading(&rig);
    // The row is of the failed load; the page of the new load reads again (the engine's log resets with its request).
    *rig.engine.capture_native_requests.lock().unwrap() = Some(json!({"requests":[]}));
    let mount = label(&rig);
    let url: url::Url = URL.parse().unwrap();
    assert!(rig.engine.hooks().page_event(
        &mount,
        vw_preview::PageEvent::NativeCommitted {
            url: url.clone(),
            document: "0".repeat(31) + "1"
        }
    ));
    assert!(rig.engine.hooks().page_event(
        &mount,
        vw_preview::PageEvent::NativeFinished {
            url,
            document: "0".repeat(31) + "1"
        }
    ));
    rig.browser
        .observe(SESSION, ReadOptions::default())
        .await
        .expect("the next load that finished reads again");
}

/// A certificate refusal that names no navigation is the page's only while the page's own load is pending and has not
/// committed: a loaded page's sub-resources (nothing pending, even while the page still shows `loading`) never are.
#[tokio::test]
async fn a_loaded_pages_subresource_load_is_never_an_uncommitted_main_load() {
    let rig = Rig::new().await;
    let mount = label(&rig);
    assert_eq!(rig.engine.hooks().main_load_uncommitted(&mount), None);
    loading(&rig);
    assert_eq!(rig.engine.hooks().main_load_uncommitted(&mount), None);
}

/// The failure step is conditional: with a token it applies only to the load that token names, and the row is written
/// by the same step (never for a load that was reopened or already ended).
#[tokio::test]
async fn a_failure_reported_for_an_earlier_load_changes_nothing_and_writes_no_row() {
    let rig = Rig::new().await;
    let hooks = rig.engine.hooks();
    let mut rows = 0;
    // No load is pending: nothing fails, no row.
    assert!(!hooks.main_load_failed_for(&label(&rig), Some(1), &mut || rows += 1));
    loading(&rig);
    // A load is running, but not an open this token names (a loaded page's own load never has one).
    assert!(!hooks.main_load_failed_for(&label(&rig), Some(99), &mut || rows += 1));
    assert_eq!(rows, 0);
    assert!(rig.service.load_state(SESSION).unwrap().loading);
    // The engine's own report names the navigation: it applies, once, with its row.
    assert!(hooks.main_load_failed_for(&label(&rig), None, &mut || rows += 1));
    assert!(!hooks.main_load_failed_for(&label(&rig), None, &mut || rows += 1));
    assert_eq!(rows, 1);
}

/// The engine's failure of a load that the app's own guard refused (an https tunnel answered with a refusal) is
/// recorded by the engine as "tunnel connection failed". That is not the reason (the refusal is the app's own answer),
/// so now that the engine's failure ends the load on every platform, the read must not turn it into the proxy sentence.
///
/// PREDICT (before the change): the read answers "the proxy connection failed" for a policy refusal.
#[tokio::test]
async fn a_load_the_guard_refused_is_not_given_the_engines_tunnel_reason() {
    let rig = Rig::new().await;
    *rig.engine.capture_native_requests.lock().unwrap() = Some(json!({"requests":[
        {"url":URL,"finalUrl":URL,"type":"Document","finished":true,"error":"net::ERR_TUNNEL_CONNECTION_FAILED"}
    ]}));
    let url: url::Url = URL.parse().unwrap();
    assert!(rig.engine.hooks().allow_navigation(&label(&rig), &url));
    rig.service.note_load_failure(
        &[label(&rig)],
        url.host_str().unwrap(),
        url.port_or_known_default().unwrap(),
        &vw_preview::LoadFailure::Refused("a network access rule".to_owned()),
    );
    loading(&rig);
    assert!(fail(&rig));
    assert_eq!(read_error(&rig).await, GENERIC_ERROR_PAGE);
}
