//! Putting a resumed session back in its access mode, failing closed.
//!
//! Why: the core keeps each session's access mode and applies it itself on every reopen (`access.rs`).
//! Every resume names the resolved profile and the session is then switched
//! (`session/approvalPolicy/update`) to the profile it should run in before new work is sent. An interrupted
//! send first stops the recovered turn, in that same visible mode, before the verified switch.
//!
//! Which profile, in order: the one this core last saw for the session (`access.rs`), else Vibe's own
//! record of it (`PublicSession.approvalPolicy`, from the store or a `session/read` before the resume; it may
//! be empty), else Accept edits. Retired values are mapped before the gate check.
//!
//! Depends on: `core` (`Core`, `Shared`), `access`, `sessions`, `channels`.
//! Called by: `recovery::open_session` and `dispatch::forward` (a client's resume).
//! Invariants:
//! - While a restore runs the session counts as having no channel (`Channels::begin_restore`): a
//!   concurrent command waits on the per-session restore lock and uses the verified channel.
//! - The switch counts only when Vibe's answer reports the requested profile as active. Otherwise the
//!   session's channel is closed (no usable channel is ever left in an unverified mode), the command
//!   is refused with `accessModeUnverified`, an alert says so, and the next command tries again.
//! - Cancellation removes only the exact channel captured by resume before clearing the restore mark.
//!   Its transport closes in an owned task retaining the restore lock and OS ownership lease.
//! - Full access (`auto-approve`) in this app's own record of the session (`access.rs`: the user confirmed it
//!   for this session, in this run or an earlier one; never Vibe's session file, which the agent can write)
//!   is put back: an ordinary resume names Accept edits (a caller's resume may not carry Full
//!   access without a dialog) and the switch then selects `auto-approve` with a trusted token for that exact
//!   call (`Gate::request_trusted_confirmation`), so no new dialog appears (the mode the
//!   user chose is kept like any app's setting). An interrupted send instead uses the gate's fixed,
//!   remembered-Full resume token, keeping the visible mode through recovery and the immediate interrupt.
//!   A custom profile name is never selected by the core: it
//!   selects Accept edits and says so (`accessModeLowered`).
//! - A chat saved in a retired mode (Ask, Plan first, Smart approve, Plan on a page) gets its one-time
//!   explanation as a chat notice after the verified switch (`Access::take_retired_notice`); never repeated.

use std::sync::Arc;

use serde_json::{Value, json};
use tracing::warn;

use crate::access::FALLBACK_PROFILE;
use crate::command::Origin;
use crate::core::{Core, Shared};
use crate::error::{CoreError, ErrorCode};
use crate::event::{AlertKind, CoreEvent};
use crate::sessions;

/// A session being restored after a resume. An unverified drop removes its exact channel first.
pub(crate) struct Restoring {
    shared: Arc<Shared>,
    session_id: String,
    /// The profile to put back, resolved before the resume is sent.
    wanted: String,
    model: Option<crate::model_choices::Choice>,
    /// `wanted` came from this app's own record (`access.rs`: memory or `access.json` in the app's data
    /// folder), not from Vibe's session file or a caller. Only then is Full access put back without a dialog.
    ours: bool,
    /// Held through verification; another open or runtime read cannot cross the restore.
    held: Option<tokio::sync::OwnedMutexGuard<()>>,
    channel: crate::channels::RestoreChannel,
    verified: bool,
    pub(crate) attached: bool,
}

impl Drop for Restoring {
    fn drop(&mut self) {
        let closing =
            self.shared
                .channels
                .finish_restore(&self.session_id, &self.channel, self.verified);
        if let Some(bound) = closing {
            let held = self.held.take();
            // The slot is already unusable. The task owns both guards through acknowledged close;
            // cancellation of the caller cannot cancel this cleanup or release its OS lease early.
            tokio::spawn(async move {
                let _held = held;
                let _lease = bound.lease;
                if tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    bound.conn.close_input().await;
                    bound.conn.closed().await;
                })
                .await
                .is_err()
                {
                    warn!(
                        channel_id = bound.key.1,
                        "an unverified channel close was not acknowledged within 10 s"
                    );
                }
            });
        }
        self.shared.channels.end_restore(&self.session_id);
    }
}

impl Restoring {
    /// The send-time interrupt must use the visible mode from the first recovered action. Full access
    /// uses the app's existing confirmed record and an exact resume token, never a temporary safer profile.
    pub(crate) fn resume_request(
        &self,
        stopping: bool,
    ) -> Result<(Value, Option<vw_gate::ConfirmationToken>), CoreError> {
        let full = stopping && self.ours && self.wanted == "auto-approve";
        if full {
            let (params, token) = self
                .shared
                .gate
                .confirm_restored_full_access(&self.session_id)
                .map_err(|e| CoreError::from_gate("session/resume", &e))?;
            return Ok((params, Some(token)));
        }
        Ok((
            json!({"sessionId":self.session_id,"agentConfig":{"approvalPolicy":self.profile()}}),
            None,
        ))
    }

    /// The selected profile, or Accept edits when the gate requires a new confirmation for it.
    pub(crate) fn profile(&self) -> &str {
        let params = json!({"sessionId": self.session_id, "approvalPolicy": self.wanted});
        if self
            .shared
            .gate
            .check("session/approvalPolicy/update", &params, None)
            .is_ok()
        {
            &self.wanted
        } else {
            FALLBACK_PROFILE
        }
    }
}

/// A session's resolved display mode, from the app's record first. This does not grant a usable
/// channel: the same choice still has to pass the verified restore before commands can run.
pub(crate) fn display_mode(shared: &Shared, id: &str, session: &Value) -> Option<String> {
    let remembered = shared.access.remembered(id);
    let ours = remembered.is_some();
    let wanted = remembered.or_else(|| {
        session
            .pointer("/approvalPolicy/name")
            .or_else(|| session.pointer("/agent/name"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    })?;
    let wanted = vw_gate::saved_policy(&wanted).unwrap_or(&wanted).to_owned();
    let allowed = (ours && wanted == "auto-approve")
        || shared
            .gate
            .check(
                "session/approvalPolicy/update",
                &json!({"sessionId": id, "approvalPolicy": wanted}),
                None,
            )
            .is_ok();
    Some(if allowed {
        wanted
    } else {
        FALLBACK_PROFILE.to_owned()
    })
}

impl Core {
    /// Runtime reads of a composer opened during restoration follow the verified switch.
    pub(crate) async fn runtime_restore_lock(
        &self,
        method: &str,
        params: &Value,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        if matches!(method, "runtime/read" | "config/reload")
            && let Some(id) = params["sessionId"].as_str()
        {
            Some(self.shared.access.lock_restore(id).await)
        } else {
            None
        }
    }

    /// Marks `session_id` as being restored and resolves the profile to put back (see the module doc;
    /// `asked` is the profile the caller's resume names, which wins). Call before the resume.
    pub(crate) async fn begin_restore(&self, session_id: &str, asked: Option<String>) -> Restoring {
        let held = self.shared.access.lock_restore(session_id).await;
        let attached = self.shared.channels.has_channel(session_id);
        self.shared.channels.begin_restore(session_id);
        let channel = self.shared.channels.track_restore(session_id);
        // Own the mark before the first await, including cancellation while reading the profile.
        let mut restore = Restoring {
            shared: self.shared.clone(),
            session_id: session_id.to_owned(),
            wanted: FALLBACK_PROFILE.to_owned(),
            model: None,
            ours: false,
            held: Some(held),
            channel,
            verified: false,
            attached,
        };
        let remembered = self.shared.access.remembered(session_id);
        let recorded = self.recorded_session(session_id).await;
        let model = recorded.as_ref().and_then(crate::model_choices::recorded);
        let (wanted, ours) = match (asked, remembered) {
            (Some(agent), _) => (agent, false),
            (None, Some(agent)) => (agent, true),
            (None, None) => (
                recorded
                    .as_ref()
                    .and_then(|session| {
                        session
                            .pointer("/approvalPolicy/name")
                            .or_else(|| session.pointer("/agent/name"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| FALLBACK_PROFILE.to_owned()),
                false,
            ),
        };
        vw_gate::saved_policy(&wanted)
            .unwrap_or(&wanted)
            .clone_into(&mut restore.wanted);
        restore.model = model;
        restore.ours = ours;
        restore
    }

    /// Read stored pins before resume skips unavailable model overrides.
    /// This read grants no access; the profile still requires the verified switch below.
    async fn recorded_session(&self, session_id: &str) -> Option<Value> {
        // An explicitly stuck chat has no working channel to refresh its saved record. Its
        // stored profile/model came from Vibe before the failed reopen; authority still waits
        // for the holder inventory and verified profile switch after this read.
        if self.shared.stuck.is_stuck(session_id)
            && let Some(view) = self.shared.store.view(session_id)
        {
            return view.state.get("session").cloned();
        }
        let page = json!({"limit": 1});
        let params = json!({"sessionId": session_id, "history": page, "turns": page});
        match self.shared.gate.call("session/read", params, None).await {
            Ok(reply) => reply.result.pointer("/state/session").cloned(),
            Err(error) => {
                warn!(session_id, %error, "reading the session's recorded profile/model failed");
                self.shared
                    .store
                    .view(session_id)
                    .map(|view| view.state["session"].clone())
            }
        }
    }

    /// Switches a resumed session to the profile `restore` resolved (or Accept edits when the core may not
    /// select that one itself) and checks that Vibe reports it active. Sent straight through the gate
    /// (not `forward`: the session is "being restored" and `forward` would open it again). On any
    /// failure the session's channel is closed and the command refused (fail closed).
    pub(crate) async fn restore_profile(
        &self,
        origin: Origin,
        restore: Restoring,
    ) -> Result<(), CoreError> {
        let mut restore = restore;
        let actual = self.shared.channels.canonical(&restore.session_id);
        if actual != restore.session_id {
            crate::handoff::handed_off(&self.shared, &restore.session_id, &actual).await;
        }
        let id = actual;
        let wanted = restore.wanted.clone();
        let method = "session/approvalPolicy/update";
        let switch = |agent: &str| json!({"sessionId": id, "approvalPolicy": agent});
        let mut token = None;
        let mut lowered = self
            .shared
            .gate
            .check(method, &switch(&wanted), None)
            .is_err();
        if lowered && restore.ours && wanted == "auto-approve" {
            // The user's own earlier choice for this session: re-select it with a token bound to this
            // exact switch. A refusal (the gate does not know the call) keeps the fallback below.
            match self
                .shared
                .gate
                .request_trusted_confirmation(method, &switch(&wanted))
            {
                Ok(minted) => {
                    token = Some(minted);
                    lowered = false;
                }
                Err(error) => warn!(session_id = id, %error, "auto-approve could not be put back"),
            }
        }
        let agent = if lowered {
            FALLBACK_PROFILE
        } else {
            wanted.as_str()
        };
        let params = switch(agent);
        let reply = match self
            .shared
            .gate
            .call(method, params.clone(), token.as_ref())
            .await
        {
            Ok(reply) => reply,
            Err(error) => {
                warn!(session_id = id, %error, "switching a resumed session's profile failed");
                return Err(self.fail_closed(restore, agent));
            }
        };
        let active = reply
            .result
            .pointer("/runtime/activeApprovalPolicy/name")
            .and_then(Value::as_str);
        if !reports_agent(&reply.result, agent) {
            warn!(
                session_id = id,
                asked = agent,
                active,
                "Vibe reports another profile after the switch"
            );
            return Err(self.fail_closed(restore, agent));
        }
        restore.verified = true;
        sessions::observe_from(
            &self.shared,
            method,
            &params,
            &reply.result,
            reply.generation,
        )
        .await?;
        self.publish_restored_runtime(&id, &reply, &restore).await;
        // No full-access alert here: reopening puts back the mode the session had; the alert belongs to
        // the user's own switch up (`full_access_alert.rs`).
        drop(restore);
        if lowered {
            warn!(
                origin = origin.as_str(),
                session_id = id,
                from = wanted,
                "a resumed session was put in Accept edits instead of its profile"
            );
            self.shared.emit(CoreEvent::Alert {
                session_id: Some(id.clone()),
                kind: AlertKind::AccessModeLowered,
                message: format!(
                    "“{}” was reopened in {}. Choose the access again in the chat if you want to change it.",
                    self.shared.names.title_of(&self.shared.store, &id).unwrap_or_else(|| vw_vocabulary::text("untitledSession").unwrap_or_default().to_owned()),
                    vw_vocabulary::label("accessModes", "accept-edits"),
                ),
            });
        }
        self.announce_retired_chat(&id);
        Ok(())
    }

    /// The one-time line for a chat saved in a retired access mode. A chat notice, not a bell alert:
    /// nothing was lowered, the old mode simply no longer exists. Called after the verified switch.
    fn announce_retired_chat(&self, id: &str) {
        let Some(old) = self.shared.access.take_retired_notice(id) else {
            return;
        };
        // `vw-plan` is the page-plan agent: it has no vocabulary entry; the changelog calls it this.
        let name = if old == "vw-plan" {
            "Plan on a page"
        } else {
            vw_vocabulary::label("accessModes", &old)
        };
        self.shared.emit(CoreEvent::Change {
            change: crate::SessionChange::Notice {
                session_id: Some(id.to_owned()),
                method: "warning".to_owned(),
                params: json!({"warning": {
                    "code": "retired_chat_access_changed",
                    "message": vw_vocabulary::texts::RETIRED_CHAT_ACCESS_CHANGED.replace("{mode}", name),
                }}),
            },
            generation: None,
        });
    }

    /// Publishes the verified runtime even when Vibe returned it only in the switch reply.
    async fn publish_restored_runtime(
        &self,
        id: &str,
        reply: &vw_gate::Reply,
        restore: &Restoring,
    ) {
        let mut runtime = Box::pin(crate::model_choices::restore(
            &self.shared,
            id,
            reply.result["runtime"].clone(),
            restore.model.clone(),
        ))
        .await;
        crate::model_choices::certify(&self.shared, id, &mut runtime);
        let notification = vw_session::Notification::new(
            "runtime/updated",
            json!({"sessionId": id, "runtime": runtime}),
        );
        let applied = match reply.generation {
            Some(generation) => self.shared.store.apply_from(generation, notification),
            None => self.shared.store.apply(notification),
        };
        if applied.boundary_generation.is_some() {
            self.shared.channels.deliver_boundary(applied);
        } else {
            let _ = self.shared.loads.send(applied).await;
        }
    }

    /// Closes the session's channel while it is still "being restored" (so nothing can use it), tells
    /// the user, and returns the error for the command.
    fn fail_closed(&self, restore: Restoring, agent: &str) -> CoreError {
        let id = self.shared.channels.canonical(&restore.session_id);
        drop(restore);
        warn!(
            session_id = id,
            mode = agent,
            "access restore failed; channel closed and nothing sent"
        );
        let title = self
            .shared
            .names
            .title_of(&self.shared.store, &id)
            .unwrap_or_else(|| {
                vw_vocabulary::text("untitledSession")
                    .unwrap_or_default()
                    .to_owned()
            });
        let mode = vw_vocabulary::term("accessModes", agent)
            .map_or("the previous access mode", |mode| mode.name);
        let message = format!(
            "Couldn't set “{title}” back to {mode}. Nothing was sent. Choose the access again in the chat."
        );
        self.shared.emit(CoreEvent::Alert {
            session_id: Some(id),
            kind: AlertKind::AccessModeUnverified,
            message: message.clone(),
        });
        CoreError::new(ErrorCode::AccessModeUnverified, message)
            .with_method("session/approvalPolicy/update")
    }
}

fn reports_agent(result: &Value, wanted: &str) -> bool {
    result
        .pointer("/runtime/activeApprovalPolicy/name")
        .and_then(Value::as_str)
        == Some(wanted)
}

#[cfg(all(test, unix))]
#[path = "restore_cancel_tests.rs"]
mod cancel_tests;
#[cfg(all(test, unix))]
mod work_admission_tests {
    use serde_json::json;

    use super::cancel_tests::Rig;
    use crate::{Command, ErrorCode, Origin};

    #[tokio::test]
    async fn resume_accepts_initial_producer_publication_but_refuses_a_stop_or_replacement() {
        let core = crate::offline_core::start("resume-epochs").await;
        let method = "session/resume";
        let initial = crate::stop_tree::ResumeAdmission::capture(&core.shared, "chat");
        drop(core.shared.store.advance_generation(1));
        initial.check_epoch(&core.shared, method).unwrap();

        let before_replacement = crate::stop_tree::ResumeAdmission::capture(&core.shared, "chat");
        drop(core.shared.store.advance_generation(2));
        let error = before_replacement
            .check_epoch(&core.shared, method)
            .unwrap_err();
        assert_eq!(error.server_code.as_deref(), Some("stopped"));

        crate::stops::stopped(&core.shared, "chat");
        let error = initial.check_epoch(&core.shared, method).unwrap_err();
        assert_eq!(error.server_code.as_deref(), Some("stopped"));
        core.shutdown().await;
    }

    #[tokio::test]
    async fn retry_reopen_refuses_owned_child_before_attaching_it() {
        let rig = Rig::new("retry-owned-child").await;
        rig.release();
        rig.core.attach_session(Origin::Ui, "second").await.unwrap();
        let second = rig.core.shared.channels.key_of("second");
        let _ = rig
            .core
            .shared
            .store
            .load(
                json!({
                    "session": {"id":"parent", "status":{"type":"idle"}},
                    "childSessions":[{"id":"child","status":{"type":"blocked"}}],
                    "turns": [], "history": [], "eventId": 0
                }),
                vw_session::LoadKind::New,
            )
            .unwrap();

        let result = rig
            .core
            .execute(
                Origin::Ui,
                Command::RetryReopen {
                    session_id: "child".to_owned(),
                },
            )
            .await;
        let resumes = rig.resume_calls("child");
        let child = rig.core.shared.channels.key_of("child");
        let other_key = rig.core.shared.channels.key_of("second");
        rig.finish().await;

        assert_eq!(
            resumes, 0,
            "RetryReopen requested a native resume of an owned child"
        );
        assert_eq!(child, None);
        assert!(second.is_some());
        assert_eq!(other_key, second);
        assert_eq!(
            result.expect_err("an owned child cannot be reopened").code,
            ErrorCode::Denied
        );
    }
}

#[cfg(all(test, unix))]
#[path = "restore_retry_cancel_tests.rs"]
mod retry_cancel_tests;

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn policy_verification_is_independent_of_the_selected_agent() {
        assert!(super::reports_agent(
            &json!({"runtime": {"activeAgent": {"name": "default"},
                "activeApprovalPolicy": {"name": "accept-edits"}}}),
            "accept-edits"
        ));
        assert!(!super::reports_agent(
            &json!({"runtime": {"activeAgent": {"name": "ask"},
                "activeApprovalPolicy": {"name": "auto-approve"}}}),
            "accept-edits"
        ));
    }

    #[test]
    fn profile_verification_rejects_wrong_missing_and_malformed_names() {
        for value in [
            json!({"runtime":{"activeApprovalPolicy":{"name":"auto-approve"}}}),
            json!({}),
            json!({"runtime":{"activeApprovalPolicy":{"name":42}}}),
        ] {
            assert!(!super::reports_agent(&value, "accept-edits"), "{value}");
        }
        assert!(super::reports_agent(
            &json!({"runtime":{"activeApprovalPolicy":{"name":"accept-edits"}}}),
            "accept-edits"
        ));
    }
    struct Decline;
    impl vw_gate::Confirmer for Decline {
        fn confirm(
            &self,
            _: &vw_gate::ConfirmationRequest,
        ) -> impl std::future::Future<Output = vw_gate::Confirmation> + Send {
            std::future::ready(vw_gate::Confirmation::Declined)
        }
    }
    #[tokio::test]
    async fn foreign_metadata_is_shown_with_full_and_unknown_access_lowered_without_vibe() {
        let dir = std::env::temp_dir().join(format!("vw-metadata-policy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = crate::CoreConfig {
            start_vibe: false,
            ..crate::CoreConfig::default()
        };
        let core = Box::pin(crate::Core::start(
            vw_supervisor::SupervisorConfig::new(
                dir.join("no-server-requested"),
                dir.join("vibe-home"),
                dir.clone(),
            ),
            std::sync::Arc::new(vw_supervisor::NoSecret),
            Decline,
            config,
        ))
        .await
        .unwrap();
        for (recorded, wanted) in [
            ("plan", "accept-edits"),
            ("ask", "accept-edits"),
            ("smart-approve", "accept-edits"),
            ("auto-approve", "accept-edits"),
            ("custom", "accept-edits"),
        ] {
            assert_eq!(
                super::display_mode(
                    &core.shared,
                    "external",
                    &json!({"agent":{"name":recorded}})
                )
                .as_deref(),
                Some(wanted)
            );
        }
        assert!(core.status().server.pid.is_none());
        core.shutdown().await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
