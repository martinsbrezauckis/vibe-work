//! Checked page input and bounded retries, shared by ordinary actions and native click variants.
//! Depends on the driver and isolated page scripts; called by page action dispatch.
use super::POLL;
use crate::driver::{ActError, failed, refused};
use crate::refs::PAGE_CLOSED;
use crate::{Action, Actor, Browser, PageAnswer, scripts};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
const ACT_RETRY: Duration = Duration::from_secs(2);
const MENU_OPEN: &str = "a menu or dropdown list is open in Vibe Work's window and only the user can use it, so nothing was sent. Ask the user to close the menu, then try again";

fn page_act_error(text: String) -> ActError {
    if text == PAGE_CLOSED || text.starts_with("Not run:") {
        refused(text)
    } else {
        failed(text)
    }
}

impl Browser {
    /// Runs the act script, polling moving targets and active entrance animations for at most [`ACT_RETRY`].
    pub(super) async fn page_act(
        &self,
        session_id: &str,
        action: &Action,
        consent: Option<&Value>,
        by: Actor,
        native_sent: Arc<crate::act_effect::ActState>,
    ) -> Result<PageAnswer, ActError> {
        self.check_ref(session_id, action)?;
        if let Action::ClickAt { reference, x, y } = action.pointer_base() {
            return self
                .coordinate_click(
                    session_id,
                    reference,
                    ((*x, *y), action.click_options()),
                    by,
                    native_sent,
                    consent,
                )
                .await;
        }
        self.page_element_act(session_id, action, consent, by, native_sent)
            .await
    }

    async fn page_element_act(
        &self,
        session_id: &str,
        action: &Action,
        consent: Option<&Value>,
        by: Actor,
        native_sent: Arc<crate::act_effect::ActState>,
    ) -> Result<PageAnswer, ActError> {
        let mount = self.check_ref(session_id, action)?;
        let page = if mount.is_some() {
            self.service
                .page_accessor(session_id)
                .ok_or_else(|| refused(PAGE_CLOSED))?
        } else {
            self.page(session_id).await.map_err(refused)?
        };
        let request = self.input_request(session_id, action, consent, by, &page)?;
        let scope = if cfg!(any(target_os = "linux", target_os = "macos"))
            && by == Actor::Agent
            && request["nativeKeyboard"] == true
        {
            let id = mount
                .clone()
                .or_else(|| self.service.page_mount(session_id))
                .ok_or_else(|| refused(PAGE_CLOSED))?;
            let focus = self
                .service
                .preserve_keyboard_focus(&id)
                .await
                .map_err(|error| refused(crate::driver::preview_text(&error)))?;
            let mut bound = self.clone();
            bound.read_mount = Some(id);
            Some((bound, focus))
        } else {
            None
        };
        let (driver, mount) = scope.as_ref().map_or((self, mount.as_ref()), |(bound, _)| {
            (bound, bound.read_mount.as_ref())
        });
        let result = driver
            .run_element_input(session_id, action, (&page, mount), request, by, native_sent)
            .await;
        if let Some((_, Some(focus))) = scope {
            focus.restore().await;
        }
        result
    }

    async fn run_element_input(
        &self,
        session_id: &str,
        action: &Action,
        (page, mount): (&str, Option<&vw_preview::MountId>),
        mut request: Value,
        by: Actor,
        native_sent: Arc<crate::act_effect::ActState>,
    ) -> Result<PageAnswer, ActError> {
        let mut script = scripts::act(&request);
        let allowed = self.dispatch_permission_check(session_id, by);
        self.refuse_select_with_menu_if(session_id, action).await?;
        let start = tokio::time::Instant::now();
        // The act script is the first step that can change the page (a keyboard act focuses its field here), unless a
        // native click does it: that has its own state, and its script only finds the point.
        if request["nativeClick"] != true {
            native_sent.may_have_effect(action);
        }
        loop {
            let answer: PageAnswer = self
                .run_act(
                    session_id,
                    script.clone(),
                    mount,
                    allowed.clone(),
                    // Keyboard preparation focuses its exact frame under the ordinary act restrictions;
                    // the separate native dispatch supplies text/key events and their trusted receipt.
                    request["nativeClick"] != true && action.is_input(),
                )
                .await
                .map_err(page_act_error)?;
            // Bound to the authorized document.
            self.reading_ref_allowed(session_id, page, &answer.url, action.reference())
                .map_err(refused)?;
            let transient = crate::answers::transient(&answer) && start.elapsed() < ACT_RETRY;
            if transient || answer.status == "focusPending" {
                if request["nativeKeyboard"] == true {
                    request["nativePrepared"] = json!(true);
                    script = scripts::act(&request);
                }
                await_retry(start, &mut request, &mut script).await;
                continue;
            }
            // A controlled control may accept the change asynchronously; prove it after settling, without retrying input.
            let mut answer = if answer.status == "unmet"
                && matches!(
                    action,
                    Action::Control(_)
                        | Action::Check { .. }
                        | Action::Select { .. }
                        | Action::Type { .. }
                ) {
                answer
            } else {
                self.interpret_ref_answer(session_id, answer, action)?
            };
            if request["nativeClick"] == true
                || request["nativeKeyboard"] == true && answer.native_point.is_some()
            {
                let focused;
                let action = if let Action::Press {
                    key,
                    reference: None,
                } = action
                {
                    focused = Action::Press {
                        key: key.clone(),
                        reference: answer.reference.clone(),
                    };
                    request["ref"] = json!(answer.reference);
                    &focused
                } else {
                    action
                };
                if let Some(point) = answer.native_point {
                    let native = self
                        .native_ref_click(
                            session_id,
                            action,
                            &request,
                            point,
                            by,
                            native_sent.clone(),
                        )
                        .await?;
                    answer.scroll = native.scroll;
                    answer.effect = native.effect;
                    // The ensuing receipt proves a native check's post-input state after settling.
                    answer.checked = None;
                } else if !matches!(action, Action::Check { .. }) {
                    return Err(refused(
                        "Not run: the page did not provide native click geometry",
                    ));
                }
            }
            let finished = self
                .finish_input(session_id, action, &request, by, answer)
                .await?;
            self.refuse_select_with_menu_if(session_id, action).await?;
            return Ok(finished);
        }
    }

    async fn refuse_select_with_menu_if(
        &self,
        session_id: &str,
        action: &Action,
    ) -> Result<(), ActError> {
        if !matches!(action, Action::Select { .. }) {
            return Ok(());
        }
        match self.service.select_menu_open(session_id).await {
            Ok(true) => Err(refused(MENU_OPEN)),
            Ok(false) => Ok(()),
            Err(error) => Err(refused(crate::driver::preview_text(&error))),
        }
    }
    fn input_request(
        &self,
        session_id: &str,
        action: &Action,
        consent: Option<&Value>,
        by: Actor,
        page: &str,
    ) -> Result<Value, ActError> {
        let mut request = action
            .page_request(page)
            .ok_or_else(|| failed("this action does not run in the page"))?;
        self.bind_ref_request(session_id, &mut request);
        // Submission is a separate authorized Enter after the settled field proves the requested text.
        request["submit"] = json!(false);
        request["nativeKeyboard"] = json!(
            matches!(action, Action::Type { .. } | Action::Press { .. })
                || matches!(action, Action::Control(control) if control.name() == "insert_text")
        );
        request["keyboardAttempt"] = json!(crate::point_receipt::next_token());
        if let Action::Press { key, .. } = action {
            let (key, modifiers) = vw_ask::chrome::keys::canonical(key, &[]).map_err(refused)?;
            let args = json!({"key":key,"modifiers":modifiers});
            if vw_ask::chrome::keys::clipboard_operation(&args)
                .map_err(refused)?
                .is_some()
            {
                return Err(refused(
                    "Native clipboard shortcuts bypass the app's protected clipboard. Use clipboard.read or clipboard.write, then insert_text for text entry.",
                ));
            }
            request["keyboard"] = json!({"key":key,"modifiers":modifiers,"writes":key.chars().count() == 1 || matches!(key.as_str(), "Backspace" | "Delete" | "Space" | "ArrowUp" | "ArrowDown" | "ArrowLeft" | "ArrowRight" | "PageUp" | "PageDown" | "Home" | "End"),"editor":vw_ask::chrome::keys::requires_editor(&args).map_err(refused)?});
        } else if let Action::Type { text, .. } = action {
            request["keyboard"] = if text.is_empty() {
                json!({"key":"Backspace","modifiers":[],"replace":true,"editor":true})
            } else {
                json!({"text":text,"replace":true,"editor":true})
            };
        }
        if let Action::Control(control) = action
            && control.name() == "insert_text"
        {
            request["keyboard"] =
                json!({"text":control.args()["text"],"insert":true,"editor":true});
        }
        request["nativeUser"] = json!(by == Actor::User);
        request["nativeSelectPopup"] = json!(cfg!(any(target_os = "macos", target_os = "linux")));
        request["nativeClick"] = json!(
            matches!(action, Action::Pointer { .. } | Action::Hover { .. })
                || by != Actor::User
                    && consent.is_some_and(|token| token["nativeClick"] == true)
                    && matches!(action, Action::Click { .. } | Action::Check { .. })
        );
        if let Some(consent) = consent
            && consent.get("snapshot").is_some()
        {
            request["consent"] = consent.clone();
        }
        #[cfg(feature = "e2e-script")]
        if let Some(origin) = self
            .test_consent_origin
            .read()
            .ok()
            .and_then(|slot| slot.clone())
        {
            request["testConsentOrigin"] = json!(origin);
        }
        Ok(request)
    }
}
/// Waits one poll before an act runs again while [`ACT_RETRY`] lasts. A datepicker field is typed only after the
/// page has seen its focus (`act.js` answers `focusPending`); a page that cannot take focus (its window is not
/// active) never sends it, so after [`ACT_RETRY`] the date is typed without it.
async fn await_retry(start: tokio::time::Instant, request: &mut Value, script: &mut String) {
    if start.elapsed() < ACT_RETRY {
        tokio::time::sleep(POLL).await;
    } else {
        request["focusWait"] = json!(false);
        *script = scripts::act(request);
    }
}
