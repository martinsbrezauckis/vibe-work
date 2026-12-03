//! Reads the title and URL from one document in the preview webview.
//!
//! Depends on: native isolated frame evaluation and preview hooks. Called by page-load and title-change callbacks.

use std::sync::Arc;

use tauri::{Webview, Wry};
use url::Url;
use vw_preview::{PageEvent, PreviewHooks};

// The agent world has a separate global object for each document. Keep one 128-bit identifier there;
// getRandomValues also works on public HTTP pages where randomUUID is unavailable.
const DOCUMENT: &str = r"(() => {
    const key = '__vwNativeCommittedDocument';
    let token = globalThis[key];
    if (typeof token !== 'string') {
        const bytes = new Uint8Array(16);
        crypto.getRandomValues(bytes);
        token = Array.from(bytes, byte => byte.toString(16).padStart(2, '0')).join('');
        Object.defineProperty(globalThis, key, { value: token, configurable: false, writable: false });
    }
    return [String(location.href), String(document.title), String(document.readyState), token];
})()";

/// The document's URL, title and readiness (`loading`, `interactive` or `complete`).
fn pair(json: &str) -> Option<(Url, String, String, String)> {
    let (url, text, state, token): (String, String, String, String) =
        serde_json::from_str(json).ok()?;
    if token.len() != 32
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    Some((Url::parse(&url).ok()?, text, state, token))
}

/// What to do after one read of the document whose load the engine reported finished.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Report the finish with this URL and title.
    Finish(Url, String, String),
    /// Read again: the expected document is not complete yet, or the read gave nothing usable.
    Again,
    /// Stop without a finish: another document is loaded (a newer navigation reports its own finish), or the
    /// document could not be read at all.
    Stop,
}

/// Pause between reads of a document that is not complete yet.
const AGAIN_AFTER: std::time::Duration = std::time::Duration::from_millis(100);
/// Reads (2 s) before the engine's finished load counts for a document that still says it is loading: a PDF in
/// `WebKitGTK` is drawn in full while its document says `loading` for good. Other pages complete within these reads,
/// so their title is the final one.
const READS: u32 = 20;

fn next(json: &str, expected: &Url, attempt: u32) -> Next {
    match pair(json) {
        Some((url, _, _, _)) if &url != expected => Next::Stop,
        Some((url, text, state, token)) if state == "complete" || attempt >= READS => {
            Next::Finish(url, text, token)
        }
        Some(_) => Next::Again,
        None if attempt < READS => Next::Again,
        None => Next::Stop,
    }
}

/// Reads metadata through the native main-frame world and uses the native address, never a page's URL claim.
async fn document(webview: &Webview<Wry>) -> Option<String> {
    let answers = crate::agent_frames::evaluate(webview, None, vw_preview::main_script(DOCUMENT))
        .await
        .ok()?;
    let answer = vw_preview::main_answer(answers).ok()?;
    let (reported, title, state, token) = pair(&answer.value)?;
    let native = Url::parse(&answer.url).ok()?;
    if native != reported {
        return None;
    }
    serde_json::to_string(&(native.as_str(), title, state, token)).ok()
}

#[cfg(any(target_os = "macos", test))]
async fn reconcile<F: std::future::Future<Output = Option<String>>>(
    stored: Option<Url>,
    answers: &[vw_preview::FrameAnswer],
    document: F,
    mut apply: impl FnMut(Vec<PageEvent>) -> Option<bool>,
) -> Result<(), vw_preview::EngineError> {
    let mut main = answers.iter().filter(|answer| answer.main);
    let Some(answer) = main.next() else {
        return Ok(());
    };
    if main.next().is_some() {
        return Ok(());
    }
    let Ok(observed) = Url::parse(&answer.url) else {
        return Ok(());
    };
    if !matches!(observed.scheme(), "http" | "https")
        || stored.is_some_and(|stored| stored.origin() == observed.origin())
    {
        return Ok(());
    }
    // This fresh read supplies its own native URL and private document token. An observation that
    // raced another navigation cannot repair the registry for the answer we are about to return.
    let Some(json) = document.await else {
        return Ok(());
    };
    let Some((url, text, state, token)) = pair(&json).filter(|pair| pair.0 == observed) else {
        return Ok(());
    };
    let mut events = vec![
        PageEvent::NativeCommitted {
            url: url.clone(),
            document: token.clone(),
        },
        PageEvent::TitleAt {
            url: url.clone(),
            text,
        },
    ];
    if state == "complete" {
        events.push(PageEvent::NativeFinished {
            url,
            document: token,
        });
    }
    if apply(events) == Some(false) {
        return Err(vw_preview::EngineError::Platform(
            "the native document was refused".into(),
        ));
    }
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
async fn reconcile_with_hooks<F: std::future::Future<Output = Option<String>>>(
    hooks: &dyn PreviewHooks,
    label: &str,
    generation: Option<u64>,
    answers: &[vw_preview::FrameAnswer],
    document: F,
) -> Result<(), vw_preview::EngineError> {
    if !hooks.native_document_events() {
        return Ok(());
    }
    let Some(generation) = generation else {
        return Ok(());
    };
    if hooks.navigation_generation(label) != Some(generation) {
        return Ok(());
    }
    reconcile(hooks.current_url(label), answers, document, |events| {
        hooks.page_events_at_generation(label, generation, events)
    })
    .await
}

/// Repair a missed WK load callback only after a native main-frame read sees a different origin.
/// The registry's policy, retired-document tokens and the browser's final origin check still apply.
#[cfg(target_os = "macos")]
pub(super) async fn reconcile_read(
    webview: &Webview<Wry>,
    hooks: &Arc<dyn PreviewHooks>,
    label: &str,
    generation: Option<u64>,
    answers: &[vw_preview::FrameAnswer],
) -> Result<(), vw_preview::EngineError> {
    let result = reconcile_with_hooks(
        hooks.as_ref(),
        label,
        generation,
        answers,
        document(webview),
    )
    .await;
    if result.is_err()
        && let Ok(blank) = Url::parse("about:blank")
    {
        let _ = webview.navigate(blank);
    }
    result
}

#[cfg(test)]
#[path = "native_document_reconcile_tests.rs"]
mod reconcile_tests;

/// Records one final native commit only when the main-frame address still matches the callback.
pub(super) fn commit(
    webview: &Webview<Wry>,
    hooks: &Arc<dyn PreviewHooks>,
    label: &str,
    expected: Url,
) {
    let (webview, hooks, label) = (webview.clone(), hooks.clone(), label.to_owned());
    tauri::async_runtime::spawn(async move {
        if let Some(json) = document(&webview).await
            && let Some((url, text, _, token)) = pair(&json)
            && url == expected
        {
            if !hooks.page_event(
                &label,
                PageEvent::NativeCommitted {
                    url: url.clone(),
                    document: token,
                },
            ) {
                if let Ok(blank) = Url::parse("about:blank") {
                    let _ = webview.navigate(blank);
                }
                return;
            }
            let _ = hooks.page_event(&label, PageEvent::TitleAt { url, text });
        }
    });
}

/// A delayed title callback reads the current native document instead of the callback's stale text.
pub(super) fn report(webview: &Webview<Wry>, hooks: &Arc<dyn PreviewHooks>, label: &str) {
    let (webview, hooks, label) = (webview.clone(), hooks.clone(), label.to_owned());
    tauri::async_runtime::spawn(async move {
        if let Some(json) = document(&webview).await
            && let Some((url, text, _, _)) = pair(&json)
        {
            let _ = hooks.page_event(&label, PageEvent::TitleAt { url, text });
        }
    });
}

/// Finishes only the matching native document. Missing isolation or a changed page never supplies a title.
pub(super) fn finish(
    webview: &Webview<Wry>,
    hooks: &Arc<dyn PreviewHooks>,
    label: &str,
    expected: Url,
) {
    let (webview, hooks, label) = (webview.clone(), hooks.clone(), label.to_owned());
    tauri::async_runtime::spawn(async move {
        for attempt in 1..=READS {
            let json = document(&webview).await.unwrap_or_default();
            match next(&json, &expected, attempt) {
                Next::Finish(url, text, token) => {
                    if !hooks.page_event(
                        &label,
                        PageEvent::NativeCommitted {
                            url: url.clone(),
                            document: token.clone(),
                        },
                    ) {
                        if let Ok(blank) = Url::parse("about:blank") {
                            let _ = webview.navigate(blank);
                        }
                        return;
                    }
                    let _ = hooks.page_event(
                        &label,
                        PageEvent::TitleAt {
                            url: url.clone(),
                            text,
                        },
                    );
                    if !hooks.page_event(
                        &label,
                        PageEvent::NativeFinished {
                            url,
                            document: token,
                        },
                    ) && let Ok(blank) = Url::parse("about:blank")
                    {
                        let _ = webview.navigate(blank);
                    }
                    return;
                }
                Next::Again => tokio::time::sleep(AGAIN_AFTER).await,
                Next::Stop => return,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{Next, READS, next, pair};
    use url::Url;

    fn doc(url: &str, state: &str) -> String {
        format!("[\"{url}\",\"title\",\"{state}\",\"11111111111111111111111111111111\"]")
    }

    #[test]
    fn only_complete_matching_document_finishes_at_once() {
        let expected = Url::parse("http://127.0.0.1:30101/new").unwrap();
        assert_eq!(
            next(&doc("http://127.0.0.1:30101/old", "complete"), &expected, 1),
            Next::Stop
        );
        assert!(matches!(
            next(&doc("http://127.0.0.1:30101/new", "complete"), &expected, 1),
            Next::Finish(_, _, _)
        ));
        assert_eq!(
            next(
                &doc("http://127.0.0.1:30101/new", "interactive"),
                &expected,
                1
            ),
            Next::Again
        );
    }

    #[test]
    fn a_document_that_keeps_saying_loading_finishes_after_the_reads() {
        // A PDF in WebKitGTK: drawn in full while its document says `loading` for good.
        let expected = Url::parse("http://127.0.0.1:30101/report.pdf").unwrap();
        let pdf = doc("http://127.0.0.1:30101/report.pdf", "loading");
        assert_eq!(next(&pdf, &expected, READS - 1), Next::Again);
        assert!(matches!(
            next(&pdf, &expected, READS),
            Next::Finish(_, _, _)
        ));
    }

    #[test]
    fn an_unreadable_document_is_read_again_then_given_up() {
        let expected = Url::parse("http://127.0.0.1:30101/report.pdf").unwrap();
        assert_eq!(next("not json", &expected, 1), Next::Again);
        assert_eq!(next("not json", &expected, READS), Next::Stop);
    }

    #[test]
    fn document_token_is_required_even_for_public_http() {
        let url = "http://public.example/page";
        assert!(pair(&doc(url, "complete")).is_some());
        for token in ["", "bad", "ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ"] {
            let json = format!("[\"{url}\",\"title\",\"complete\",\"{token}\"]");
            assert!(pair(&json).is_none(), "{token}");
        }
    }
}
