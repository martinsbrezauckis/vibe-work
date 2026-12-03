//! Capture manifests are required commit records; failure never publishes an unusable Before.
//! Depends on the real page fixture and filesystem fault injection; called by cargo test.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;

use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use support::{NoFetch, Rig, SESSION, URL};
use vw_browser::capture::{Fetch, FetchFuture, Target, parse};
use vw_browser::{ActError, Actor, Outcome};
use vw_preview::PageEvent;

const PROXY_SENTENCE: &str = "The page did not load because the proxy connection failed. No complete capture was saved. Ask the user to check the proxy address and its port in Settings > Network, and that this computer is on the company network or VPN. Then reload the page and try again.";
const NAME_SENTENCE: &str = "The page did not load because the site address could not be found. No complete capture was saved. Check that the address is spelled right, and ask the user to check their network. Then reload the page and try again.";
const TIMEOUT_SENTENCE: &str = "The page did not load because the connection timed out. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";
const OTHER_SENTENCE: &str = "The page did not load because its network connection failed. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";
const ERROR_PAGE_SENTENCE: &str = "The page did not load: the browser showed its own error page instead of the site. No complete capture was saved. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and try again.";
const UNREAD_SENTENCE: &str = "The page could not be read: it may still be loading, or it may have failed to load. No complete capture was saved. Reload the page. If it still fails to load, ask the user to check their network and the proxy in Settings > Network.";
const READ_SENTENCE: &str = "The page did not load: the browser shows its own error page instead of the site. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and call browser_read again.";
const LOADING_SENTENCE: &str = "The page is still loading, so capture could not read it yet. No complete capture was saved. Wait for the page to finish or reload it, then try again.";

struct DeadProxy(AtomicBool);
impl Fetch for DeadProxy {
    fn fetch<'a>(&'a self, _: &'a str, _: &'a str, _: u64) -> FetchFuture<'a> {
        Box::pin(async move {
            self.0.store(true, Ordering::SeqCst);
            Err("refused: The proxy could not be reached.".to_owned())
        })
    }

    fn capture_refusal(&self) -> Option<String> {
        self.0
            .load(Ordering::SeqCst)
            .then(|| "refused: The proxy could not be reached.".to_owned())
    }
}

#[tokio::test]
async fn a_dead_selected_proxy_refuses_the_whole_media_capture() {
    let rig = Rig::new().await;
    rig.engine
        .eval("document.head.innerHTML += '<link rel=icon href=https://public.test/media.png>';")
        .await;
    let fetch = DeadProxy(AtomicBool::new(false));
    let result = rig
        .browser
        .capture(
            SESSION,
            parse(&json!({"what":"media"})).unwrap(),
            Actor::User,
            Target {
                session_folder: &rig.dir,
                fetch: &fetch,
            },
        )
        .await;
    assert!(
        fetch.0.load(Ordering::SeqCst),
        "the media fixture must attempt the fetch"
    );
    let error =
        result.expect_err("a dead selected proxy cannot leave a successful empty media capture");
    assert_eq!(error.outcome, Outcome::Refused);
    assert!(
        error.text.contains("proxy could not be reached"),
        "{error:?}"
    );
}

async fn capture(rig: &Rig, what: &str) -> Result<Value, ActError> {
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

fn block_new_manifests(root: &Path) {
    for entry in std::fs::read_dir(root.join("capture")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && !path.join("capture.json").exists() {
            std::fs::create_dir(path.join("capture.json")).unwrap();
        }
    }
}

#[tokio::test]
async fn before_manifest_failure_is_explicit_and_after_refuses() {
    let rig = Rig::new().await;
    let root = rig.dir.clone();
    *rig.engine.on_pin.lock().unwrap() = Some(Box::new(move || block_new_manifests(&root)));
    let error = capture(&rig, "before")
        .await
        .expect_err("the Before manifest is required");
    assert_eq!(error.outcome, Outcome::Failed);
    assert!(error.text.contains("capture.json"), "{error:?}");
    assert!(
        std::fs::read_dir(rig.dir.join("capture"))
            .unwrap()
            .any(|e| e.unwrap().path().join("before.png").is_file())
    );
    let after = capture(&rig, "after").await.unwrap_err();
    assert_eq!(after.outcome, Outcome::Refused);
    assert!(after.text.contains("there is no before shot"), "{after:?}");
}

#[tokio::test]
async fn failed_new_before_keeps_the_previous_committed_before() {
    let rig = Rig::new().await;
    let before = capture(&rig, "before").await.unwrap();
    let root = rig.dir.clone();
    *rig.engine.on_pin.lock().unwrap() = Some(Box::new(move || block_new_manifests(&root)));
    capture(&rig, "before")
        .await
        .expect_err("failed replacement must not become Before");
    let after = capture(&rig, "after").await.unwrap();
    assert_eq!(before["folder"], after["folder"]);
    for file in after["files"].as_array().unwrap() {
        assert!(
            rig.dir
                .join(after["folder"].as_str().unwrap())
                .join(file["name"].as_str().unwrap())
                .is_file()
        );
    }
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(
            rig.dir
                .join(after["folder"].as_str().unwrap())
                .join("capture.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["what"], "after");
    assert!(manifest["summary"]["before"].is_object());
}

#[tokio::test]
async fn after_manifest_failure_is_explicit_and_before_is_still_available() {
    let rig = Rig::new().await;
    let before = capture(&rig, "before").await.unwrap();
    let folder = rig.dir.join(before["folder"].as_str().unwrap());
    let original = std::fs::read(folder.join("capture.json")).unwrap();
    std::fs::create_dir(folder.join("capture.json.tmp")).unwrap();
    let error = capture(&rig, "after")
        .await
        .expect_err("the After manifest is required");
    assert_eq!(error.outcome, Outcome::Failed);
    assert!(error.text.contains("capture.json"), "{error:?}");
    assert_eq!(
        std::fs::read(folder.join("capture.json")).unwrap(),
        original
    );
    // Remove the injected obstacle and the uncommitted output so a manual retry can commit normally.
    std::fs::remove_dir(folder.join("capture.json.tmp")).unwrap();
    for name in ["after.png", "diff.png", "compare.json"] {
        std::fs::remove_file(folder.join(name)).unwrap();
    }
    assert_eq!(
        capture(&rig, "after").await.unwrap()["folder"],
        before["folder"]
    );
}

#[tokio::test]
async fn after_refuses_a_before_whose_manifest_was_removed() {
    let rig = Rig::new().await;
    let before = capture(&rig, "before").await.unwrap();
    let folder = rig.dir.join(before["folder"].as_str().unwrap());
    std::fs::remove_file(folder.join("capture.json")).unwrap();
    let error = capture(&rig, "after").await.unwrap_err();
    assert_eq!(error.outcome, Outcome::Refused);
    assert!(error.text.contains("Before capture record"), "{error:?}");
    assert!(error.text.contains("capture Before again"), "{error:?}");
    assert!(!folder.join("after.png").exists());
}

#[tokio::test]
async fn failed_page_load_capture_names_the_browser_network_failure() {
    let rig = Rig::new().await;
    *rig.engine.capture_page_url.lock().unwrap() = Some("chrome-error://chromewebdata/".to_owned());
    *rig.engine.capture_native_requests.lock().unwrap() = Some(
        json!({"requests":[{"url":support::URL,"type":"Document","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true}]}),
    );
    let error = capture(&rig, "design")
        .await
        .expect_err("the error page is not a capture");
    assert_eq!(error.text, PROXY_SENTENCE);
}

/// An engine error page with one recorded main-document failure, answered with the decided sentence for that reason.
async fn error_page_sentence(error_text: &str) -> String {
    let rig = Rig::new().await;
    *rig.engine.capture_page_url.lock().unwrap() = Some("chrome-error://chromewebdata/".to_owned());
    *rig.engine.capture_native_requests.lock().unwrap() = Some(
        json!({"requests":[{"url":support::URL,"type":"Document","error":error_text,"finished":true}]}),
    );
    capture(&rig, "design")
        .await
        .expect_err("the error page is not a capture")
        .text
}

#[tokio::test]
async fn each_recorded_network_reason_gets_its_own_decided_sentence() {
    assert_eq!(
        error_page_sentence("net::ERR_NAME_NOT_RESOLVED").await,
        NAME_SENTENCE
    );
    assert_eq!(
        error_page_sentence("net::ERR_TIMED_OUT").await,
        TIMEOUT_SENTENCE
    );
    assert_eq!(
        error_page_sentence("net::ERR_CONNECTION_TIMED_OUT").await,
        TIMEOUT_SENTENCE
    );
    assert_eq!(
        error_page_sentence("net::ERR_CONNECTION_RESET").await,
        OTHER_SENTENCE
    );
}

#[tokio::test]
async fn unavailable_main_document_capture_gives_a_recovery_step() {
    let rig = Rig::new().await;
    rig.engine
        .capture_main_missing
        .store(true, Ordering::Relaxed);
    *rig.engine.capture_native_requests.lock().unwrap() = Some(
        json!({"requests":[{"url":support::URL,"type":0,"error":"Could not connect to proxy","finished":true}]}),
    );
    let error = capture(&rig, "design")
        .await
        .expect_err("no main document is not a capture");
    assert_eq!(error.text, PROXY_SENTENCE);
}

#[tokio::test]
async fn failed_page_load_does_not_use_stale_other_chat_request() {
    let rig = Rig::new().await;
    *rig.engine.capture_page_url.lock().unwrap() = Some("chrome-error://chromewebdata/".to_owned());
    *rig.engine.capture_native_requests.lock().unwrap() = Some(json!({"requests":[
        {"url":"https://second-chat.test/","type":"Document","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true}
    ]}));
    let error = capture(&rig, "design")
        .await
        .expect_err("error page is not a capture");
    assert_eq!(error.text, ERROR_PAGE_SENTENCE);
    assert!(!error.text.contains("second-chat"), "{error:?}");
}

#[tokio::test]
async fn cancelled_page_load_is_not_reported_as_a_network_failure() {
    let rig = Rig::new().await;
    rig.engine
        .capture_main_missing
        .store(true, Ordering::Relaxed);
    *rig.engine.capture_native_requests.lock().unwrap() = Some(json!({"requests":[
        {"url":support::URL,"type":"Document","error":"net::ERR_ABORTED","finished":true}
    ]}));
    let error = capture(&rig, "design")
        .await
        .expect_err("missing document is not a capture");
    assert_eq!(error.text, UNREAD_SENTENCE);
}

#[tokio::test]
async fn same_url_reload_does_not_reuse_previous_failed_request() {
    let rig = Rig::new().await;
    rig.engine
        .capture_main_missing
        .store(true, Ordering::Relaxed);
    *rig.engine.capture_native_requests.lock().unwrap() = Some(json!({"requests":[
        {"url":URL,"type":"Document","error":"net::ERR_TUNNEL_CONNECTION_FAILED","finished":true}
    ]}));
    let mount = rig.service.page_mount(SESSION).unwrap();
    assert!(
        rig.engine
            .hooks()
            .page_event(&mount.label, PageEvent::Started(URL.parse().unwrap()))
    );
    assert!(rig.service.load_state(SESSION).unwrap().loading);
    let error = capture(&rig, "design")
        .await
        .expect_err("an unfinished reload has no document to capture");
    assert_eq!(error.text, LOADING_SENTENCE);
}

#[tokio::test]
async fn the_browsers_own_error_page_reads_as_a_page_that_did_not_load() {
    let rig = Rig::new().await;
    let page = rig.service.page_accessor(SESSION).unwrap();
    assert_eq!(
        rig.service
            .frame_reading_allowed(SESSION, &page, "chrome-error://chromewebdata/")
            .unwrap_err(),
        READ_SENTENCE
    );
    // Any other refused scheme keeps its own sentence.
    let other = rig
        .service
        .frame_reading_allowed(SESSION, &page, "ftp://example.test/file")
        .unwrap_err();
    assert!(
        other.starts_with("the page that answered is not one this browser reads here"),
        "{other}"
    );
}
