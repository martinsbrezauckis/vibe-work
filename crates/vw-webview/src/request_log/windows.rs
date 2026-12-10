//! `WebView2` Network events provide request metadata, response status and native failure text.
//! Observation is enabled and acknowledged before navigation; page execution and mutation are untouched.
//!
//! A main-frame navigation the engine fails before any response (an untrusted certificate, a refused or reset
//! connection) never reaches Tauri's page-load callback, so the load would stay "loading" for good and the recorded
//! engine reason could never be used. The failure event of the main document's request ends the load here
//! (`PreviewHooks::main_load_failed_for`), as macOS does from its navigation delegate (`request_log::macos`).
//! Compiled for tests on every platform: only [`install`] needs `WebView2`.
use super::{Shared, lock};
use serde_json::{Value, json};
use std::collections::HashMap;
#[cfg(windows)]
use std::{cell::RefCell, rc::Rc};
#[cfg(windows)]
use vw_platform::webview::devtools_win::{Controller, DevTools};

/// The main frame's current document request, as far as its failure can end the load.
#[derive(Default)]
pub(super) struct MainDocument {
    request: Option<String>,
    /// A response arrived for it: the document committed, so a later failure of its body is not a failed navigation.
    responded: bool,
}

/// Whether the engine's error text for a main document is its own failure of the navigation. A cancelled load (the
/// page moved on, a download) and a request the app's own barrier blocked are not: those ends have their own paths.
fn engine_failure(error: &str, canceled: bool) -> bool {
    !canceled
        && ![
            "ERR_ABORTED",
            "ERR_BLOCKED_BY_CLIENT",
            "ERR_BLOCKED_BY_RESPONSE",
        ]
        .iter()
        .any(|code| error.contains(code))
}
fn headers(value: &Value) -> Value {
    value.as_object().map_or_else(
        || json!({}),
        |map| {
            json!(
                map.iter()
                    .take(32)
                    .map(|(name, value)| (
                        name.chars().take(128).collect::<String>(),
                        value
                            .as_str()
                            .unwrap_or_default()
                            .chars()
                            .take(512)
                            .collect::<String>()
                    ))
                    .collect::<std::collections::BTreeMap<_, _>>()
            )
        },
    )
}
fn response(row: &Value) -> Value {
    json!({"status":row["status"],"finalUrl":row["url"],"responseHeaders":headers(&row["headers"]),"responseHeadersTruncated":row["headers"].as_object().is_some_and(|m|m.len()>32 || m.values().any(|v|v.as_str().is_some_and(|s|s.len()>512)))})
}
/// Records one network event. `true` when it is the failure of the main document's request before any response: the
/// navigation the engine could not finish.
fn record(
    log: &Shared,
    ids: &mut HashMap<String, String>,
    main: &mut MainDocument,
    frame: &str,
    method: &str,
    event: &Value,
) -> bool {
    let Some(request) = event["requestId"].as_str() else {
        return false;
    };
    let mut failed = false;
    if method == "Network.requestWillBeSent" {
        if event["type"] == "Document"
            && event["frameId"].as_str() == Some(frame)
            && event.get("redirectResponse").is_none()
        {
            lock(log).reset();
            ids.clear();
            *main = MainDocument {
                request: Some(request.to_owned()),
                responded: false,
            };
        }
        if let Some(redirect) = event.get("redirectResponse")
            && let Some(id) = ids.get(request)
        {
            let mut fields = response(redirect);
            fields["finished"] = json!(true);
            lock(log).update(id, fields);
        }
        if ids.len() >= 512 {
            ids.clear();
        }
        let row = &event["request"];
        let started_at_ms = event["wallTime"]
            .as_f64()
            .filter(|seconds| seconds.is_finite() && (0.0..1e12).contains(seconds))
            .and_then(|seconds| {
                u64::try_from(std::time::Duration::from_secs_f64(seconds).as_millis()).ok()
            });
        let id=lock(log).start(json!({"url":row["url"],"method":row["method"],"type":event["type"],"requestHeaders":headers(&row["headers"]),"requestHeadersTruncated":row["headers"].as_object().is_some_and(|m|m.len()>32 || m.values().any(|v|v.as_str().is_some_and(|s|s.len()>512))),"finished":false,"startedAtMs":started_at_ms}));
        ids.insert(request.into(), id);
    } else if let Some(id) = ids.get(request) {
        let ours = main.request.as_deref() == Some(request);
        let fields = match method {
            "Network.responseReceived" => {
                if ours {
                    main.responded = true;
                }
                response(&event["response"])
            }
            "Network.loadingFailed" => {
                let error = event["errorText"]
                    .as_str()
                    .unwrap_or("Native request failed");
                failed = ours
                    && !main.responded
                    && engine_failure(error, event["canceled"].as_bool().unwrap_or(false));
                json!({"error":error.chars().take(500).collect::<String>(),"finished":true})
            }
            "Network.loadingFinished" => json!({"finished":true}),
            _ => return false,
        };
        lock(log).update(id, fields);
        if matches!(method, "Network.loadingFailed" | "Network.loadingFinished") {
            ids.remove(request);
        }
    }
    failed
}
#[cfg(windows)]
pub(super) fn install(
    controller: &Controller,
    records: Shared,
    label: &str,
    hooks: std::sync::Arc<dyn vw_preview::PreviewHooks>,
    done: Box<dyn FnOnce(Result<(), String>)>,
) {
    let tools = match DevTools::new(controller) {
        Ok(tools) => tools,
        Err(error) => {
            done(Err(error));
            return;
        }
    };
    let ids = Rc::new(RefCell::new(HashMap::<String, String>::new()));
    let document = Rc::new(RefCell::new(MainDocument::default()));
    let label = label.to_owned();
    let frame = Rc::new(RefCell::new(String::new()));
    let main = frame.clone();
    if let Err(error) = tools.listen(
        &[
            "Network.requestWillBeSent",
            "Network.responseReceived",
            "Network.loadingFailed",
            "Network.loadingFinished",
            "Page.frameNavigated",
        ],
        Box::new(move |session, method, text| {
            if !session.is_empty() {
                return;
            }
            let Ok(event) = serde_json::from_str::<Value>(text) else {
                return;
            };
            if method == "Page.frameNavigated" {
                if event["frame"].get("parentId").is_none() {
                    *frame.borrow_mut() = event["frame"]["id"].as_str().unwrap_or_default().into();
                }
            } else if record(
                &records,
                &mut ids.borrow_mut(),
                &mut document.borrow_mut(),
                &frame.borrow(),
                method,
                &event,
            ) {
                // The row with the engine's error text is stored; now the load ends (nothing else will end it).
                hooks.main_load_failed_for(&label, None, &mut || {});
            }
        }),
    ) {
        done(Err(error));
        return;
    }
    let channel = tools.clone();
    tools.call("","Page.getFrameTree","{}",Box::new(move |answer|{
        let frame=answer.and_then(|text|serde_json::from_str::<Value>(&text).map_err(|e|e.to_string()));
        let Ok(frame)=frame else {done(Err("The main frame could not be identified; reload the browser tab before reading requests.".into()));return;};
        *main.borrow_mut()=frame["frameTree"]["frame"]["id"].as_str().unwrap_or_default().into();
        channel.call("","Network.enable",r#"{"maxTotalBufferSize":0,"maxResourceBufferSize":0}"#,Box::new(move |result|done(result.map(|_|()))));
    }));
}

#[cfg(test)]
mod tests {
    use super::{MainDocument, record};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    /// What the install listener keeps for one webview.
    struct Feed {
        log: super::Shared,
        ids: HashMap<String, String>,
        main: MainDocument,
    }

    impl Feed {
        fn new() -> Self {
            Self {
                log: Arc::new(Mutex::new(super::super::Log::default())),
                ids: HashMap::new(),
                main: MainDocument::default(),
            }
        }

        /// One event of the main target; `true` when it ends the load.
        fn event(&mut self, method: &str, event: &Value) -> bool {
            record(
                &self.log,
                &mut self.ids,
                &mut self.main,
                "main",
                method,
                event,
            )
        }

        fn will_send(&mut self, request: &str, kind: &str, frame: &str, redirect: bool) -> bool {
            let mut event = json!({"requestId":request,"type":kind,"frameId":frame,
                "request":{"url":"https://127.0.0.1:18443/","method":"GET","headers":{}}});
            if redirect {
                event["redirectResponse"] =
                    json!({"status":302,"url":"https://127.0.0.1:18443/","headers":{}});
            }
            self.event("Network.requestWillBeSent", &event)
        }

        fn failed(&mut self, request: &str, error: &str, canceled: bool) -> bool {
            self.event(
                "Network.loadingFailed",
                &json!({"requestId":request,"errorText":error,"canceled":canceled}),
            )
        }

        fn responded(&mut self, request: &str) -> bool {
            self.event(
                "Network.responseReceived",
                &json!({"requestId":request,"response":{"status":200,"url":"https://127.0.0.1:18443/","headers":{}}}),
            )
        }

        fn row_error(&self) -> Option<String> {
            let log = super::lock(&self.log);
            let rows = log.snapshot().unwrap();
            rows["requests"][0]["error"].as_str().map(str::to_owned)
        }
    }

    #[test]
    fn a_main_document_the_engine_fails_before_any_response_ends_the_load_after_its_row_is_stored()
    {
        let mut feed = Feed::new();
        assert!(!feed.will_send("r1", "Document", "main", false));
        assert!(feed.failed("r1", "net::ERR_CERT_AUTHORITY_INVALID", false));
        assert_eq!(
            feed.row_error().as_deref(),
            Some("net::ERR_CERT_AUTHORITY_INVALID")
        );
        // Reported once: a repeat of the event finds the request already finished.
        assert!(!feed.failed("r1", "net::ERR_CERT_AUTHORITY_INVALID", false));
    }

    #[test]
    fn a_redirected_document_that_then_fails_is_the_same_navigation() {
        let mut feed = Feed::new();
        feed.will_send("r1", "Document", "main", false);
        feed.will_send("r1", "Document", "main", true);
        assert!(feed.failed("r1", "net::ERR_CONNECTION_RESET", false));
    }

    #[test]
    fn a_failure_after_a_response_is_a_failed_body_not_a_failed_navigation() {
        let mut feed = Feed::new();
        feed.will_send("r1", "Document", "main", false);
        feed.responded("r1");
        assert!(!feed.failed("r1", "net::ERR_INCOMPLETE_CHUNKED_ENCODING", false));
    }

    #[test]
    fn a_cancelled_or_blocked_document_is_not_the_engines_failure() {
        for (error, canceled) in [
            ("net::ERR_ABORTED", true),
            ("net::ERR_ABORTED", false),
            ("net::ERR_BLOCKED_BY_CLIENT", false),
            ("net::ERR_BLOCKED_BY_RESPONSE", false),
        ] {
            let mut feed = Feed::new();
            feed.will_send("r1", "Document", "main", false);
            assert!(!feed.failed("r1", error, canceled), "{error} {canceled}");
        }
    }

    #[test]
    fn only_the_main_frames_document_request_can_fail_the_load() {
        let mut feed = Feed::new();
        feed.will_send("r1", "Document", "main", false);
        feed.will_send("img", "Image", "main", false);
        feed.will_send("frame", "Document", "child", false);
        assert!(!feed.failed("img", "net::ERR_CERT_AUTHORITY_INVALID", false));
        assert!(!feed.failed("frame", "net::ERR_CERT_AUTHORITY_INVALID", false));
        assert!(feed.failed("r1", "net::ERR_CERT_AUTHORITY_INVALID", false));
    }

    #[test]
    fn a_failure_of_an_earlier_navigation_never_ends_the_next_one() {
        let mut feed = Feed::new();
        feed.will_send("old", "Document", "main", false);
        feed.will_send("new", "Document", "main", false);
        assert!(!feed.failed("old", "net::ERR_CERT_AUTHORITY_INVALID", false));
        assert!(feed.failed("new", "net::ERR_CERT_AUTHORITY_INVALID", false));
    }
}
