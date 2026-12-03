//! Records the permission actually kept after a successful session answer.
use crate::{
    core::Shared,
    event::{CoreEvent, SessionChange},
};
use serde_json::json;
use vw_ask::{AnsweredBy, Outcome, Scope};

pub(super) fn finish(
    shared: &Shared,
    session: &str,
    pending: Option<super::grants::Pending>,
    by: AnsweredBy,
) -> Outcome {
    use super::grants::KeepFailure;
    let kept = pending.map_or(Err(KeepFailure::SettingsUnreadable), |pending| {
        shared
            .ask_grants
            .keep_for_answer(pending, by, shared.asks.now_ms())
    });
    let message = match kept {
        Ok(_) => {
            shared.emit(super::grants::event(shared));
            return super::allowed(by, Scope::Session);
        }
        Err(KeepFailure::ChatEnded) => {
            tracing::info!(reason = "chat ended", "session permission not kept");
            return super::allowed(by, Scope::Once);
        }
        Err(KeepFailure::Changed) => {
            "Allowed once: the permission for this chat could not be kept because the settings changed."
        }
        Err(KeepFailure::SettingsUnreadable) => {
            "Allowed once: the permission for this chat could not be kept because the settings could not be read."
        }
    };
    let owner = crate::stop_tree::owner(shared, session).unwrap_or_else(|| session.to_owned());
    shared.emit(CoreEvent::Change {
        change: SessionChange::Notice {
            session_id: Some(owner),
            method: "warning".into(),
            params: json!({"warning":{"code":"session_permission_not_kept", "message":message}}),
        },
        // An app-made notice: no Vibe connection produced it.
        generation: None,
    });
    super::allowed(by, Scope::Once)
}
