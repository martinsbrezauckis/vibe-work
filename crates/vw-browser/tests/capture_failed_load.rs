//! A capture of a page the app's network guard answered itself says so, and why, from the guard's own record.
//! The guard answers a page it could not load (a dead proxy, a name that does not resolve, a refused address) with an
//! error page that the engine loads like any document, so a capture of it used to succeed. Uses the real page
//! fixture; no network.
//!
//! PREDICT (before the change): every capture below of a page the guard answered itself is saved as a successful
//! capture of the guard's page.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;

use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use support::{NoFetch, Rig, SESSION, URL};
use url::Url;
use vw_browser::capture::{Target, parse};
use vw_browser::{ActError, Actor, Outcome};
use vw_preview::{LoadFailure, NetworkFailure, PageEvent};

const PROXY_SENTENCE: &str = "While the page was loading, a connection to its address could not be opened because the proxy connection failed. No complete capture was saved. Ask the user to check the proxy address and its port in Settings > Network, and that this computer is on the company network or VPN. Then reload the page and try again.";
const NAME_SENTENCE: &str = "While the page was loading, a connection to its address could not be opened because the site address could not be found. No complete capture was saved. Check that the address is spelled right, and ask the user to check their network. Then reload the page and try again.";
const TIMEOUT_SENTENCE: &str = "While the page was loading, an operation for its address timed out. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";
const OTHER_SENTENCE: &str = "While the page was loading, the network connection to its address failed. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";
const REFUSAL: &str = "Vibe Work's browser does not open this address: 93.184.215.14 resolves to 10.20.30.40, a private network address.";

/// The address and port of the fixture's page (`support::URL`).
const HOST: &str = "93.184.215.14";
const PORT: u16 = 443;

fn network(failure: NetworkFailure) -> LoadFailure {
    LoadFailure::Network(failure)
}

async fn capture(rig: &Rig, what: &str) -> Result<serde_json::Value, ActError> {
    rig.browser
        .capture(
            SESSION,
            parse(&json!({"what":what, "shotMethod":"stitch"})).unwrap(),
            Actor::User,
            Target {
                session_folder: &rig.dir,
                fetch: &NoFetch,
            },
        )
        .await
}

fn label(rig: &Rig) -> String {
    rig.service.page_mount(SESSION).unwrap().label
}

/// The engine admits a navigation to the fixture's address.
fn admit(rig: &Rig) {
    let url: Url = URL.parse().unwrap();
    assert!(rig.engine.hooks().allow_navigation(&label(rig), &url));
}

/// The guard reports `failure` for a request to `host:port` for the fixture's page.
fn report(rig: &Rig, host: &str, port: u16, failure: &LoadFailure) {
    rig.service
        .note_load_failure(&[label(rig)], host, port, failure);
}

/// The engine commits and finishes a new main document at the fixture's address.
fn commit(rig: &Rig) {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let token = format!("{:032x}", NEXT.fetch_add(1, Ordering::Relaxed));
    let url: Url = URL.parse().unwrap();
    let hooks = rig.engine.hooks();
    assert!(hooks.page_event(
        &label(rig),
        PageEvent::NativeCommitted {
            url: url.clone(),
            document: token.clone(),
        }
    ));
    assert!(hooks.page_event(
        &label(rig),
        PageEvent::NativeFinished {
            url,
            document: token
        }
    ));
}

/// The guard answered a page it could not load: admitted, reported, committed.
fn guard_page(rig: &Rig, failure: &LoadFailure) {
    admit(rig);
    report(rig, HOST, PORT, failure);
    commit(rig);
}

fn nothing_saved(rig: &Rig) {
    let saved = std::fs::read_dir(rig.dir.join("capture")).map_or(0, Iterator::count);
    assert_eq!(saved, 0, "a failed load must leave no capture folder");
}

#[tokio::test]
async fn a_page_the_guard_answered_itself_is_not_a_capture() {
    let rig = Rig::new().await;
    guard_page(&rig, &network(NetworkFailure::Proxy));
    let error = capture(&rig, "design")
        .await
        .expect_err("the guard's page is not a capture");
    assert_eq!(error.outcome, Outcome::Failed);
    assert_eq!(error.text, PROXY_SENTENCE);
    nothing_saved(&rig);
}

#[tokio::test]
async fn each_guard_failure_is_said_in_its_own_decided_words() {
    for (failure, sentence) in [
        (NetworkFailure::Proxy, PROXY_SENTENCE),
        (NetworkFailure::NameNotFound, NAME_SENTENCE),
        (NetworkFailure::TimedOut, TIMEOUT_SENTENCE),
        (NetworkFailure::Other, OTHER_SENTENCE),
    ] {
        let rig = Rig::new().await;
        guard_page(&rig, &network(failure));
        let error = capture(&rig, "page").await.expect_err("not a capture");
        assert_eq!(error.text, sentence, "{failure:?}");
    }
}

#[tokio::test]
async fn a_policy_refusal_keeps_its_own_sentence_and_is_not_saved() {
    let rig = Rig::new().await;
    guard_page(&rig, &LoadFailure::Refused(REFUSAL.to_owned()));
    let error = capture(&rig, "design")
        .await
        .expect_err("a refusal is not a capture");
    assert_eq!(error.outcome, Outcome::Refused);
    assert_eq!(error.text, REFUSAL);
    nothing_saved(&rig);
}

#[tokio::test]
async fn a_navigation_that_never_produced_a_document_is_not_saved_either() {
    // HTTPS behind a dead proxy: the guard failed, the engine committed nothing.
    let rig = Rig::new().await;
    admit(&rig);
    report(&rig, HOST, PORT, &network(NetworkFailure::Proxy));
    let error = capture(&rig, "design").await.expect_err("nothing loaded");
    assert_eq!(error.text, PROXY_SENTENCE);
    nothing_saved(&rig);
}

#[tokio::test]
async fn the_guards_record_comes_before_the_engines_error_text() {
    let rig = Rig::new().await;
    *rig.engine.capture_page_url.lock().unwrap() = Some("chrome-error://chromewebdata/".to_owned());
    *rig.engine.capture_native_requests.lock().unwrap() = Some(
        json!({"requests":[{"url":URL,"type":"Document","error":"net::ERR_NAME_NOT_RESOLVED","finished":true}]}),
    );
    admit(&rig);
    report(&rig, HOST, PORT, &network(NetworkFailure::Proxy));
    let error = capture(&rig, "design").await.expect_err("an error page");
    assert_eq!(
        error.text, PROXY_SENTENCE,
        "the engine's words do not outrank the guard's record"
    );
}

#[tokio::test]
async fn a_page_that_loaded_is_still_captured() {
    let rig = Rig::new().await;
    admit(&rig);
    commit(&rig);
    let saved = capture(&rig, "design")
        .await
        .expect("a loaded page captures");
    assert_eq!(saved["ok"], true);
}

#[tokio::test]
async fn a_page_that_loaded_after_an_earlier_try_failed_is_a_normal_capture() {
    let rig = Rig::new().await;
    admit(&rig);
    report(&rig, HOST, PORT, &network(NetworkFailure::Proxy));
    // The engine retried, the guard connected, and the page came.
    let address: std::net::SocketAddr = format!("{HOST}:{PORT}").parse().unwrap();
    rig.service
        .record_connected_addresses(&label(&rig), HOST, PORT, &[address]);
    rig.service.record_guard_response(&label(&rig), HOST, PORT);
    commit(&rig);
    capture(&rig, "design").await.expect("the page loaded");
}

#[tokio::test]
async fn a_site_that_serves_the_guards_own_words_is_still_a_page() {
    // Only the guard's record makes a failure: a page with the same title and text is the site's own page.
    let rig = Rig::new().await;
    rig.engine
        .eval("document.title = 'Not reachable'; document.body.innerHTML = '<p>The proxy could not be reached.</p><p>Vibe Work&#39;s browser does not open this address.</p>';")
        .await;
    admit(&rig);
    commit(&rig);
    let saved = capture(&rig, "design")
        .await
        .expect("a site's own words are not a failed load");
    assert_eq!(saved["ok"], true);
}

#[tokio::test]
async fn a_failure_of_another_navigation_or_address_or_mount_never_decides_this_capture() {
    // Reported before this navigation was admitted (an earlier navigation's), in either order.
    let rig = Rig::new().await;
    // The open's own document finished, so no confirmed top-level slot is waiting for this report.
    commit(&rig);
    report(&rig, HOST, PORT, &network(NetworkFailure::Proxy));
    admit(&rig);
    commit(&rig);
    capture(&rig, "design")
        .await
        .expect("an earlier navigation's failure");
    // Another address or port (a redirect target, a frame, a subresource).
    let rig = Rig::new().await;
    admit(&rig);
    report(
        &rig,
        "images.example.test",
        PORT,
        &network(NetworkFailure::Proxy),
    );
    report(&rig, HOST, 8080, &network(NetworkFailure::Proxy));
    commit(&rig);
    capture(&rig, "design")
        .await
        .expect("a subresource's failure");
    // After the document committed (a subresource of the loaded page).
    let rig = Rig::new().await;
    admit(&rig);
    commit(&rig);
    report(&rig, HOST, PORT, &network(NetworkFailure::Proxy));
    capture(&rig, "design").await.expect("a late failure");
    // Another mount or chat: a label that is not this page's.
    let rig = Rig::new().await;
    admit(&rig);
    rig.service.note_load_failure(
        &["another-mount".to_owned()],
        HOST,
        PORT,
        &network(NetworkFailure::Proxy),
    );
    commit(&rig);
    capture(&rig, "design")
        .await
        .expect("another mount's failure");
}

#[tokio::test]
async fn another_capture_failure_keeps_its_own_answer_even_with_a_guard_record() {
    let plain = Rig::new().await;
    *plain.engine.capture_page_url.lock().unwrap() = Some("https://other.example/".to_owned());
    let expected = capture(&plain, "design")
        .await
        .expect_err("page identity changed");
    assert!(!expected.text.contains("did not load"), "{expected:?}");

    let rig = Rig::new().await;
    guard_page(&rig, &network(NetworkFailure::Proxy));
    *rig.engine.capture_page_url.lock().unwrap() = Some("https://other.example/".to_owned());
    let error = capture(&rig, "design")
        .await
        .expect_err("page identity changed");
    assert_eq!(error.outcome, expected.outcome);
    assert_eq!(error.text, expected.text);
    nothing_saved(&rig);
}

#[tokio::test]
async fn same_address_delayed_failure_only_claims_a_connection_failure_in_both_orders() {
    for report_first in [true, false] {
        let rig = Rig::new().await;
        admit(&rig);
        let barrier = Arc::new(Barrier::new(2));
        let worker_barrier = barrier.clone();
        let service = rig.service.clone();
        let labels = vec![label(&rig)];
        let worker = std::thread::spawn(move || {
            if !report_first {
                worker_barrier.wait();
            }
            service.note_load_failure(&labels, HOST, PORT, &network(NetworkFailure::Proxy));
            if report_first {
                worker_barrier.wait();
            }
        });
        if report_first {
            barrier.wait();
            admit(&rig);
        } else {
            admit(&rig);
            barrier.wait();
        }
        worker.join().unwrap();
        if report_first {
            // A re-admission cannot erase a failure; the retry's valid response head does.
            rig.service.record_guard_response(&label(&rig), HOST, PORT);
        }
        commit(&rig);
        if report_first {
            capture(&rig, "design")
                .await
                .expect("earlier report cleared");
        } else {
            let error = capture(&rig, "design")
                .await
                .expect_err("same address failure");
            assert_eq!(error.text, PROXY_SENTENCE);
            nothing_saved(&rig);
        }
    }
}

#[tokio::test]
async fn a_new_navigation_does_not_reuse_a_previous_documents_guard_failure() {
    let rig = Rig::new().await;
    guard_page(&rig, &network(NetworkFailure::Proxy));
    admit(&rig);
    let error = capture(&rig, "design")
        .await
        .expect_err("the old guard page is still shown");
    assert_eq!(
        error.text,
        "The page is still loading, so capture could not read it yet. No complete capture was saved. Wait for the page to finish or reload it, then try again."
    );
    nothing_saved(&rig);
    commit(&rig);
    capture(&rig, "design").await.expect("the new page loaded");
}

#[tokio::test]
async fn a_cross_origin_frame_admission_cannot_block_capture_of_the_settled_page() {
    let rig = Rig::new().await;
    admit(&rig);
    commit(&rig);
    let frame: Url = "https://93.184.215.15/".parse().unwrap();
    assert!(rig.engine.hooks().allow_navigation(&label(&rig), &frame));
    report(
        &rig,
        "93.184.215.15",
        443,
        &network(NetworkFailure::NameNotFound),
    );
    capture(&rig, "design")
        .await
        .expect("a frame failure must not veto the healthy top document");
}

#[tokio::test]
async fn a_withheld_capture_keeps_its_own_answer() {
    let rig = Rig::new().await;
    guard_page(&rig, &network(NetworkFailure::Proxy));
    rig.service.report_native_window_visibility(false);
    let error = capture(&rig, "before")
        .await
        .expect_err("pixels of a hidden window are withheld");
    assert!(error.capture_block.is_some(), "{error:?}");
    assert!(!error.text.contains("did not load"), "{error:?}");
}
