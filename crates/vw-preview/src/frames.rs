//! Native frame evaluation seam for browser refs. The engine supplies routing handles, never page messages.
//! Called by browser observation/input through the service's mount lock; unsupported engines refuse isolated reads.

use std::sync::Arc;

use crate::{EngineError, MountId, PreviewError, PreviewService};

/// Prevents a main-document operation from running in child frames while using native frame enumeration.
#[must_use]
pub fn main_script(script: &str) -> String {
    format!("if (window === window.top) {{\n{script}\n}} else {{ null; }}")
}

/// What an engine says when no native main frame answered (the page may still be loading, or may have failed to load).
pub const MAIN_DOCUMENT_UNAVAILABLE: &str = "the main document is unavailable";

/// What a read of the browser's own error page (the address scheme `chrome-error:`) answers the agent. A capture
/// recognises it by this whole text, never by scanning words.
pub const ERROR_PAGE_READ: &str = "The page did not load: the browser shows its own error page instead of the site. Ask the user to check their network and the proxy in Settings > Network. Then reload the page and call browser_read again.";

/// Selects exactly one native main frame; ambiguous or missing frame identity is never accepted.
///
/// # Errors
/// The native main document is unavailable or ambiguous.
pub fn main_answer(answers: Vec<FrameAnswer>) -> Result<FrameAnswer, EngineError> {
    let mut main = answers.into_iter().filter(|answer| answer.main);
    let answer = main.next().ok_or(EngineError::MainDocumentUnavailable)?;
    if main.next().is_some() {
        return Err(EngineError::Platform(
            "the main document is ambiguous".into(),
        ));
    }
    Ok(answer)
}

/// The answer an all-frames evaluation gives for a child frame whose script could not run (a scriptless sandbox, a
/// frame destroyed meanwhile): the browser leaves that frame out of a read, and a checked click is refused while a
/// frame cannot report its events. A JSON string holding `{"unreadable":true}`.
pub const UNREADABLE_FRAME: &str = r#""{\"unreadable\":true}""#;

/// The answer of a child frame already removed from its page whose handle still answers from the detached document
/// (`WebKit` on macOS keeps such a handle for a while): no frame of the page, left out of reads and of a checked
/// click's frame registry. A JSON string holding `{"detached":true}`. Every attached child window has a parent, in
/// every script world, so no frame that is part of the page can answer it.
pub const DETACHED_FRAME: &str = r#""{\"detached\":true}""#;

/// Wraps an all-frames script so that a removed frame's handle answers [`DETACHED_FRAME`] instead of running it.
#[must_use]
pub fn detached_aware(script: &str) -> String {
    format!(
        "(() => {{ if (window !== window.top && window.parent === null) return JSON.stringify({{ detached: true }}); return ({script}); }})()"
    )
}

/// The final point guard's refusal when the actual hit (or its label's control) is a native select whose popup only
/// the person could use. The same words as the observed-select refusal of the act script.
pub const NATIVE_SELECT_POPUP_REFUSAL: &str = "Not run: this would open a dropdown list that only the user can use. Use browser_act select with this ref and the option value.";

/// Why a checked native click is refused before any input while a frame on the page cannot report its events.
pub const UNREPORTING_FRAME_REFUSAL: &str =
    "Not run: a frame on this page cannot report a click's events; read the page again";

/// An answer from one native frame handle.
#[derive(Clone, Debug)]
pub struct FrameAnswer {
    /// Opaque native routing handle, scoped to this mount.
    pub id: String,
    /// Native registry lifecycle generation; changes on frame creation, removal or document replacement.
    /// None means the engine cannot supply this evidence for checked native input.
    pub generation: Option<u64>,
    /// Whether this is the top document.
    pub main: bool,
    /// URL supplied by the native frame API, independently of script output.
    pub url: String,
    /// Security origin captured before page scripts, when evaluation shares the page world.
    pub origin: Option<String>,
    /// JSON-encoded script result.
    pub value: String,
}

/// Admits only checked input backed by isolated frame state and an event receipt.
///
/// # Errors
/// Page-world validation or the older boolean-only input path cannot authorize a native click.
pub fn checked_frame_request(
    validation: &str,
    isolated: bool,
) -> Result<serde_json::Value, String> {
    if !isolated {
        return Err(
            "Not run: checked native clicks require isolated frame validation on this platform"
                .into(),
        );
    }
    let request: serde_json::Value = serde_json::from_str(validation)
        .map_err(|_| "Not run: checked native clicks require event-time target confirmation")?;
    if request["framePointValidation"] != true || request["receipt"].as_str().is_none() {
        return Err("Not run: checked native clicks require event-time target confirmation".into());
    }
    Ok(request)
}

/// Checks the native handles and boolean results of a host-built point validation request.
///
/// # Errors
/// A missing frame, changed node/geometry, malformed result or evaluation failure.
pub fn validate_frame_point(
    request: &serde_json::Value,
    answers: &[FrameAnswer],
) -> Result<(), String> {
    // Every frame can receive the pending native event. A document.open() frame may still evaluate scripts while
    // its document-start capture listeners are gone; refuse before input even when the target is another frame.
    for answer in answers {
        let Ok(raw) = serde_json::from_str::<serde_json::Value>(&answer.value) else {
            continue;
        };
        let value = match raw {
            serde_json::Value::String(text) => serde_json::from_str(&text).unwrap_or_default(),
            other => other,
        };
        if value["ok"] == false && value["reason"] == UNREPORTING_FRAME_REFUSAL {
            return Err(UNREPORTING_FRAME_REFUSAL.into());
        }
    }
    let ids = request["ids"]
        .as_array()
        .ok_or("invalid point validation")?;
    if ids.is_empty() || ids.len() > 9 {
        return Err("invalid point ancestry".into());
    }
    for (index, id) in ids.iter().enumerate() {
        let id = id.as_str().ok_or("invalid frame handle")?;
        let mut matching = answers.iter().filter(|a| a.id == id);
        let answer = matching.next().ok_or("frame is stale or detached")?;
        if matching.next().is_some() {
            return Err("frame identity is ambiguous".into());
        }
        let raw: serde_json::Value =
            serde_json::from_str(&answer.value).map_err(|_| "invalid point answer")?;
        let value: serde_json::Value = match raw {
            serde_json::Value::String(text) => {
                serde_json::from_str(&text).map_err(|_| "invalid point answer")?
            }
            other => other,
        };
        if value["ok"] != true {
            let reason = value["reason"].as_str().unwrap_or("frame document changed");
            // Only the fixed vocabulary emitted by our guard is shown, never page exception text.
            let known = [
                "viewport changed",
                "visual viewport changed",
                "point outside frame",
                "node or frame under point changed",
                "the page moved; read the page again",
                "target geometry changed",
                "target is not actionable",
                "transformed target",
                "authorization changed",
                "keyboard target cannot keep focus; read the page and choose its current ref",
                "native colour picker unsupported; use browser_read for the field ref, then browser_act type with #RRGGBB text",
                NATIVE_SELECT_POPUP_REFUSAL,
                UNREPORTING_FRAME_REFUSAL,
            ];
            return Err(if known.contains(&reason) {
                reason
            } else {
                "frame document changed"
            }
            .into());
        }
        if value["armed"] != request["receipt"]
            || value["document"] != request["documents"][index]
            || value["armed"].as_str().is_none()
        {
            return Err("event-time target confirmation could not be armed".into());
        }
    }
    Ok(())
}

impl PreviewService {
    /// Checks the current main document while preserving the error-page origin.
    ///
    /// # Errors
    /// A stale mount, policy refusal, or browser error page.
    pub fn reading_allowed_typed(
        &self,
        session_id: &str,
        accessor: &str,
        url: &str,
    ) -> Result<(), crate::PreviewError> {
        self.frame_reading_allowed_typed(session_id, accessor, url)?;
        let state = self.inner.lock();
        let shown = state.entries.get(session_id).filter(|entry| {
            entry
                .ready_mount()
                .is_some_and(|mount| mount.page == accessor)
        });
        // The engine could not load the page asked for: what is on screen is the previous page, never this one. The read
        // answers as it does for the browser's own error page (the engine's reason is added from its request record).
        if shown.is_some_and(|entry| entry.load_failure.engine_failure_shown()) {
            return Err(crate::PreviewError::ErrorPageRead);
        }
        let engine = shown.and_then(|entry| entry.url.as_ref());
        let reported = url::Url::parse(url).map_err(|_| {
            crate::PreviewError::Layout("the page reported an unreadable address".into())
        })?;
        if !matches!(reported.scheme(), "http" | "https")
            || engine.is_none_or(|engine| engine.origin() != reported.origin())
        {
            return Err(crate::PreviewError::Layout(
                "the page address differs from the browser engine: call browser_read again".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn frame_reading_allowed_typed(
        &self,
        session_id: &str,
        accessor: &str,
        url: &str,
    ) -> Result<(), crate::PreviewError> {
        let state = self.inner.lock();
        let entry = state
            .entries
            .get(session_id)
            .ok_or_else(|| crate::PreviewError::Layout("this chat has no preview open".into()))?;
        let mount = entry
            .ready_mount()
            .filter(|m| m.page == accessor)
            .ok_or_else(|| {
                crate::PreviewError::Layout(
                    "the page was replaced while it was read: call browser_read again".into(),
                )
            })?;
        if url.is_empty() {
            return Err(crate::PreviewError::Layout(
                "the page gave no address with its answer: call browser_read again".into(),
            ));
        }
        // Documents the page made itself: read under the page's own rule (the frame reader checks the parent first).
        if matches!(url, "about:blank" | "about:srcdoc") || url.starts_with("data:") {
            return Ok(());
        }
        let mut parsed = url::Url::parse(url).map_err(|_| {
            crate::PreviewError::Layout("the page reported an unreadable address".into())
        })?;
        // A `blob:` document belongs to the origin that made it: that origin's rule applies.
        if parsed.scheme() == "blob" {
            parsed = url::Url::parse(&format!("{}/", parsed.origin().ascii_serialization()))
                .map_err(|_| {
                    crate::PreviewError::Layout("the page reported an unreadable address".into())
                })?;
        }
        if self.inner.policy.is_canary(&parsed) {
            return Err(crate::PreviewError::Layout(
                "the page is still loading: call browser_read again".into(),
            ));
        }
        self.inner
            .policy
            .navigation(&parsed, &entry.allowed, mount.class, entry.mount_lan_host())
            .map_err(|why| {
                // The engine's own error page (the app's parsed address, never page text) says the page did not load.
                if parsed.scheme() == "chrome-error" {
                    crate::PreviewError::ErrorPageRead
                } else {
                    crate::PreviewError::Layout(format!(
                        "the page that answered is not one this browser reads here ({why})"
                    ))
                }
            })
    }

    /// Evaluates in all live frames, or in one named frame. The same mount and input admission apply to both.
    /// `None` is returned only by engines without frame evaluation.
    ///
    /// # Errors
    /// A closed mount, withdrawn authority, stale frame or bounded native evaluation failure.
    pub async fn evaluate_frames_on_mount(
        &self,
        id: &MountId,
        frame: Option<String>,
        script: String,
        allowed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    ) -> Result<Option<Vec<FrameAnswer>>, PreviewError> {
        self.frames_on_mount(id, frame, script, allowed, false)
            .await
    }

    /// [`Self::evaluate_frames_on_mount`] for an act's own input, which the engine runs as the person's gesture
    /// (`PreviewEngine::evaluate_frames_as_input`).
    ///
    /// # Errors
    /// As [`Self::evaluate_frames_on_mount`].
    pub async fn evaluate_input_frames_on_mount(
        &self,
        id: &MountId,
        frame: Option<String>,
        script: String,
        allowed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    ) -> Result<Option<Vec<FrameAnswer>>, PreviewError> {
        self.frames_on_mount(id, frame, script, allowed, true).await
    }

    /// [`crate::PreviewEngine::declarative_closed_roots`] for the documents at `urls` of mount `id`.
    ///
    /// # Errors
    /// A closed mount or a bounded native failure (the caller refuses).
    pub async fn declarative_closed_roots_on_mount(
        &self,
        id: &MountId,
        urls: Vec<String>,
    ) -> Result<bool, PreviewError> {
        let _activity = self.session_lock(&id.session_id).await;
        if self.page_mount(&id.session_id).as_ref() != Some(id) {
            return Err(EngineError::NotMounted.into());
        }
        Ok(self
            .bounded(
                "page source check",
                self.engine.declarative_closed_roots(id, urls),
            )
            .await?)
    }

    async fn frames_on_mount(
        &self,
        id: &MountId,
        frame: Option<String>,
        script: String,
        allowed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        input: bool,
    ) -> Result<Option<Vec<FrameAnswer>>, PreviewError> {
        let _activity = self.session_lock(&id.session_id).await;
        if self.page_mount(&id.session_id).as_ref() != Some(id) {
            return Err(EngineError::NotMounted.into());
        }
        if allowed.is_some_and(|check| !check()) {
            return Err(EngineError::Platform(
                "Not run: page ownership ended before input.".into(),
            )
            .into());
        }
        self.touch_pool(&id.session_id);
        Ok(self
            .bounded(
                "frame evaluation",
                if input {
                    self.engine.evaluate_frames_as_input(id, frame, script)
                } else {
                    self.engine.evaluate_frames(id, frame, script)
                },
            )
            .await?)
    }
}

#[cfg(test)]
mod point_guard_tests {
    use super::{FrameAnswer, UNREPORTING_FRAME_REFUSAL, validate_frame_point};
    use serde_json::json;

    #[test]
    fn another_frame_without_event_capture_refuses_before_native_input() {
        let request = json!({"ids":["main"],"documents":["main-doc"],"receipt":"one"});
        let answer = |id: &str, value: serde_json::Value| FrameAnswer {
            id: id.into(),
            generation: Some(1),
            main: id == "main",
            url: "https://example.test/".into(),
            origin: None,
            value: serde_json::to_string(&value.to_string()).unwrap(),
        };
        let answers = [
            answer(
                "main",
                json!({"ok":true,"armed":"one","document":"main-doc"}),
            ),
            answer(
                "opened",
                json!({"ok":false,"reason":UNREPORTING_FRAME_REFUSAL}),
            ),
        ];
        assert_eq!(
            validate_frame_point(&request, &answers),
            Err(UNREPORTING_FRAME_REFUSAL.into())
        );
    }
}
