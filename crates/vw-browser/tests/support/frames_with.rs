//! The fixture engine's frame evaluation with an agent act's input, receipts and injected faults.
//! Called by the shared test engine's `evaluate_frames`; uses its private state through the parent module.
use super::PageEngine;
use super::cdp::PICKERS;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use vw_preview::{EngineFuture, MountId};

impl PageEngine {
    /// `evaluate_frames`, or with `input` an agent act's own input (CDP: a user gesture with picker interception;
    /// a picker Chromium reported is passed to the hooks as refused, as the `WebView2` adapter does).
    pub(super) fn frames_with(
        &self,
        id: &MountId,
        frame: Option<String>,
        script: String,
        input: bool,
    ) -> EngineFuture<'_, Option<Vec<vw_preview::FrameAnswer>>> {
        let label = id.label.clone();
        Box::pin(async move {
            self.report_frame_navigations(&label).await?;
            let pickers = PICKERS.load(Ordering::Relaxed);
            let mut answers = self.frame_answers(frame.clone(), &script, input).await?;
            if self.read_main_missing.load(Ordering::Relaxed) && script.contains("\"observe\":true")
            {
                answers.retain(|answer| !answer.main);
            }
            if script.contains("\"observe\":true")
                && let Some(url) = self.read_page_url.lock().unwrap().clone()
            {
                for answer in answers.iter_mut().filter(|answer| answer.main) {
                    answer.url.clone_from(&url);
                }
            }
            if script.contains("fullpageCapture") {
                if self.capture_main_missing.load(Ordering::Relaxed) {
                    answers.retain(|answer| !answer.main);
                } else if let Some(url) = self.capture_page_url.lock().unwrap().clone() {
                    let value = json!(json!({"url": url}).to_string()).to_string();
                    for answer in answers.iter_mut().filter(|answer| answer.main) {
                        answer.value.clone_from(&value);
                    }
                }
            }
            if input && PICKERS.load(Ordering::Relaxed) > pickers {
                self.hooks()
                    .act_refused(&label, vw_preview::ActRefusal::FilePicker);
            }
            if script.contains("if (req.clear) state.clear()") {
                let after_poll = self.after_receipt_poll.lock().unwrap().take();
                if let Some(script) = after_poll {
                    self.rpc(json!({"op":"evaluate", "script":script})).await?;
                }
                let user_click = self.user_click_after_poll.lock().unwrap().take();
                if let Some((x, y)) = user_click {
                    self.rpc(json!({"op":"click", "x":x, "y":y})).await?;
                }
            }
            let request = script
                .split_once("const REQ = ")
                .and_then(|(_, req)| serde_json::from_str::<Value>(req.split(";\n").next()?).ok());
            if request
                .as_ref()
                .is_some_and(|req| req["postconditionOnly"] == true)
            {
                let after_verify = self.after_verify.lock().unwrap().take();
                if let Some(script) = after_verify {
                    self.rpc(json!({"op":"evaluate", "script":script})).await?;
                }
            }
            if request.as_ref().is_some_and(|req| req["action"] == "click")
                && answers.iter().any(|a| {
                    serde_json::from_str::<String>(&a.value)
                        .ok()
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        .is_some_and(|v| v["status"] == "done")
                })
                && let Some(action) = self.on_click.lock().unwrap().take()
            {
                action();
            }
            if request.as_ref().is_some_and(|req| req["op"] == "pin") {
                self.capture_pin().await?;
            }
            self.observe_faults(frame.is_none(), &script, &mut answers)?;
            if script.contains("if (req.clear) state.clear()")
                && self.unreadable_receipt.load(Ordering::Relaxed)
            {
                for answer in &mut answers {
                    answer.url = "file:///private".into(); // A web surface cannot read file frames.
                }
            }
            self.lag_frames(&mut answers);
            if self.reverse_frames.load(Ordering::Relaxed) {
                answers.reverse();
            }
            Ok(Some(answers))
        })
    }
}
