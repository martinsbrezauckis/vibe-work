//! `CoreError`: why a command failed, as one serializable shape for both clients.
//!
//! Depends on: vw-gate (`GateError` and its reasons), vw-rpc (`RpcError`), vw-session
//! (`LoadError`). Called by: `dispatch` (every failure path), vw-debug-api (status codes and error
//! bodies), the UI (generated TypeScript).
//! Invariants:
//! - `code` is stable and machine-readable; `message` is for people.
//! - No params values: gate refusal texts are value-free by the gate's own rule (`vw-gate`
//!   `error.rs`), and this module adds only method names and fixed text. A server error keeps the
//!   server's message, which Vibe writes about its own state.
//! - `GateError::Transport` is the only gate error after which something may have been sent;
//!   it maps to `serverUnavailable`, `timeout` or `serverError`, or keeps the core's own error when the
//!   core itself failed around the request (`RpcError::Local`).

use serde::{Deserialize, Serialize};
use vw_gate::{CallbackFault, GateError};
use vw_rpc::RpcError;

pub(crate) const STOP_RESTART_MESSAGE: &str =
    "Stop took too long, so Vibe is restarting; try this chat again when it reconnects.";

/// No timeout or restart-state claim when native Stop release cannot be confirmed.
pub(crate) const STOP_UNCONFIRMED_MESSAGE: &str = "Vibe Work could not confirm that this chat's work has ended. Check the chat when it reconnects.";

/// The sentence for a Stop that Vibe refused with a typed error, or `None` for every other answer. Chosen only by
/// the method of the refused request and the typed error: a timeout, a lost connection or a dead server never gets
/// here. The conflict that says there is no active turn keeps its raw text: `stops::took` and
/// `stop_tree::interrupt_finished` read it.
fn stop_refusal(method: &str, error: &vw_protocol::ProtocolError) -> Option<String> {
    if error.code == vw_protocol::ProtocolErrorCode::Conflict && error.message == "No active turn" {
        return None;
    }
    match method {
        "turn/interrupt" => Some(vw_vocabulary::texts::STOP_NOT_CONFIRMED.to_owned()),
        "session/subagents/interrupt" => {
            Some(vw_vocabulary::texts::STOP_SUBAGENT_NOT_CONFIRMED.to_owned())
        }
        _ => None,
    }
}

/// Why a core could not start.
#[derive(Debug, thiserror::Error)]
pub enum CoreStartError {
    /// The independent background-process tracker could not start.
    #[error("Background process tracking could not start: {0}")]
    ProcessTracking(String),
    /// User plugin approvals could not be prepared.
    #[error("{0}")]
    PluginApprovals(String),
    /// An interrupted marketplace update could not be recovered.
    #[error(transparent)]
    Marketplace(#[from] vw_market::MarketError),
    /// Session ownership could not be initialized.
    #[error("{0}")]
    SessionOwnership(String),
    /// The native clipboard worker could not start.
    #[error(transparent)]
    Clipboard(#[from] vw_platform::clipboard::ClipboardError),
    /// The first server start failed (setup problem: path, home, handshake).
    #[error(transparent)]
    Supervisor(#[from] vw_supervisor::SupervisorError),
    /// The process monitor's ledger folder could not be prepared.
    #[error(transparent)]
    Procmon(#[from] vw_procmon::LedgerError),
}

/// Machine-readable error kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    /// The gate refused the method or this use of it (default deny, policy).
    Denied,
    /// Params outside the method's typed shape.
    InvalidParams,
    /// The call needs a native confirmation first (`requestConfirmation`).
    ConfirmationRequired,
    /// A confirmation token was given but not accepted.
    ConfirmationRejected,
    /// The user declined the native dialog.
    ConfirmationDeclined,
    /// A confirmation was asked for a call that needs none.
    ConfirmationNotApplicable,
    /// A callback answer was refused (unknown, already answered, wrong kind or shape).
    CallbackRefused,
    /// No session with this id is loaded in the store.
    NotFound,
    /// The command itself is malformed (bad JSON, unknown field, missing field).
    InvalidCommand,
    /// No server is ready (starting, restarting, dead or stopped).
    ServerUnavailable,
    /// The server did not answer in time.
    Timeout,
    /// The server answered with an error.
    ServerError,
    /// Something in the core failed (no randomness, unreadable result).
    Internal,
    /// The core could not put a reopened session back in its access mode, so it closed the session's
    /// channel and sent nothing (fail closed). The next command for it tries again.
    AccessModeUnverified,
    /// The session could not be reopened after a server restart; its commands are refused until the
    /// user tries again (`retryReopen`) or continues in a new session. Nothing was sent.
    SessionStuck,
    /// The user cancelled a long wait (a `retryReopen`).
    Cancelled,
    /// A key or vault operation failed; `server_code` holds a stable reason word
    /// (`wrongPassphrase`, `locked`, `twoVaults`, `unauthorized`, ...). Nothing was sent to Vibe.
    KeyService,
    /// Changes tab: the file or diff is not what the user saw; nothing was changed ("File
    /// changed, refresh").
    Stale,
    /// Changes tab: a revert would delete files the request did not name; `summary` lists them,
    /// one per line. Nothing was changed.
    ConfirmDeletes,
    /// The Vibe install refused a request; `server_code` holds the reason word (`wrongState`,
    /// `staleOffer`, `unsupported`, `unknownExisting`, `needsAcceptance`, `disk`, `notConfigured`).
    VibeInstall,
}

impl ErrorCode {
    /// The wire name (`denied`, `confirmationRequired`, ...).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Denied => "denied",
            Self::InvalidParams => "invalidParams",
            Self::ConfirmationRequired => "confirmationRequired",
            Self::ConfirmationRejected => "confirmationRejected",
            Self::ConfirmationDeclined => "confirmationDeclined",
            Self::ConfirmationNotApplicable => "confirmationNotApplicable",
            Self::CallbackRefused => "callbackRefused",
            Self::NotFound => "notFound",
            Self::InvalidCommand => "invalidCommand",
            Self::ServerUnavailable => "serverUnavailable",
            Self::Timeout => "timeout",
            Self::ServerError => "serverError",
            Self::Internal => "internal",
            Self::AccessModeUnverified => "accessModeUnverified",
            Self::SessionStuck => "sessionStuck",
            Self::Cancelled => "cancelled",
            Self::KeyService => "keyService",
            Self::Stale => "stale",
            Self::ConfirmDeletes => "confirmDeletes",
            Self::VibeInstall => "vibeInstall",
        }
    }

    /// True for refusals by the gate or the core (nothing was sent to Vibe). Only these are published as a
    /// `refused` event (the window shows them as a toast).
    #[must_use]
    pub fn is_refusal(self) -> bool {
        !matches!(
            self,
            Self::ServerUnavailable
                | Self::Timeout
                | Self::ServerError
                | Self::Internal
                // Raised together with its own alert; not reported a second time as a refusal.
                | Self::AccessModeUnverified
                | Self::Cancelled
                // an answer about something that is not there (reading a session that was just
                // deleted, a project id that went away) is an ordinary reply to the caller, not a refusal of
                // its origin, capability or consent; the caller has it in its answer.
                | Self::NotFound
                // A Vibe-install answer (no installer in this run, network, checksum, an offer that is
                // no longer current) goes to the caller and is shown inline by the install step; a failed install
                // is also in the view (`phase: failed`). A refusal toast on top covered the composer in
                // development builds, whose UI reads the status once and gets `notConfigured`.
                | Self::VibeInstall
        )
    }
}

/// `serverCode` of [`CoreError::not_in_this_build`].
pub const NOT_IN_THIS_BUILD: &str = "notInThisBuild";

/// A failed command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[error("{message}")]
pub struct CoreError {
    /// Stable screenshot refusal for the Capture menu; agent guidance remains in `message`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub capture_block: Option<vw_preview::CaptureBlock>,
    /// Number of protected page fields withheld by a refused raw operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub protected_values_withheld: Option<u64>,
    /// What kind of failure.
    pub code: ErrorCode,
    /// Human-readable description.
    pub message: String,
    /// The JSON-RPC method involved, when there is one.
    pub method: Option<String>,
    /// For `confirmationRequired`: what the native dialog would ask.
    pub summary: Option<String>,
    /// For `serverError`: Vibe's own error code (`not_found`, `stale_turn`, ...); for `keyService`:
    /// the key service's reason word.
    pub server_code: Option<String>,
    /// The file the person can open to repair what this error names. Set only by the core where it builds its own
    /// repair sentence ([`RepairTarget`] is a closed set of names, never a path), never from text Vibe, Mistral or a
    /// page sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub repair: Option<RepairTarget>,
}

/// A file the person can open to repair what a [`CoreError`] names. The window maps each name to the one file it
/// stands for (its command takes no path), so nothing a server, an agent or a page wrote can choose the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum RepairTarget {
    /// Vibe Work's own Vibe config file (`config.toml` in the app's own Vibe home).
    AppConfig,
}

impl CoreError {
    /// An error with only a code and a message.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            method: None,
            summary: None,
            server_code: None,
            capture_block: None,
            protected_values_withheld: None,
            repair: None,
        }
    }

    /// Attaches the method name.
    #[must_use]
    pub fn with_method(mut self, method: &str) -> Self {
        self.method = Some(clip(method, METHOD_MAX));
        self
    }

    /// A feature this build of the core was started without (Project Pages, the preview or the page
    /// viewer in a development host). Code `denied` with `serverCode` [`NOT_IN_THIS_BUILD`]: an answer to the
    /// caller, never a `refused` event (a browser development window asking again on every view showed it as a
    /// stream of "request refused" toasts).
    #[must_use]
    pub fn not_in_this_build(message: impl Into<String>) -> Self {
        let mut error = Self::new(ErrorCode::Denied, message);
        error.server_code = Some(NOT_IN_THIS_BUILD.to_owned());
        error
    }

    /// Whether this failure is published as a `refused` event: a refusal ([`ErrorCode::is_refusal`]) that is not
    /// a missing feature ([`CoreError::not_in_this_build`]).
    #[must_use]
    pub fn is_refusal_event(&self) -> bool {
        self.code.is_refusal() && self.server_code.as_deref() != Some(NOT_IN_THIS_BUILD)
    }

    /// No session `id` is loaded.
    #[must_use]
    pub fn not_loaded(id: &str) -> Self {
        tracing::debug!(session_id = id, "session is not loaded");
        Self::new(
            ErrorCode::NotFound,
            format!(
                "{} is not open. Open it from the chat list and try again.",
                vw_vocabulary::text("thisSession").unwrap_or_default()
            ),
        )
    }

    /// A server result that does not have the shape the core needs.
    #[must_use]
    pub fn bad_result(method: &str, what: &str) -> Self {
        Self::new(
            ErrorCode::Internal,
            format!("{method}: result has no {what}"),
        )
        .with_method(method)
    }

    /// Maps a transport failure. A failure of the core itself around the request
    /// ([`RpcError::Local`], for example session ownership that cannot be recorded) keeps the core's own
    /// error: its code, message and reason word. It is never reported as a server error.
    #[must_use]
    pub fn from_rpc(method: &str, error: &RpcError) -> Self {
        if let RpcError::Local { source, .. } = error {
            let mut local = source
                .downcast_ref::<Self>()
                .cloned()
                .unwrap_or_else(|| Self::new(ErrorCode::Internal, source.to_string()));
            local.message = clip(&local.message, MESSAGE_MAX);
            if local.method.is_none() {
                local.method = Some(clip(method, METHOD_MAX));
            }
            return local;
        }
        // This typed reply means the exact turn interrupt was admitted, but
        // the launcher could not prove that the command's native scope ended.
        if matches!(
            method,
            "turn/interrupt" | "session/subagents/interrupt" | "callback/result"
        ) && let RpcError::Remote { error, .. } = error
            && error.code == vw_protocol::ProtocolErrorCode::Conflict
            && error
                .data
                .as_option()
                .and_then(|data| data.get("harnessCode"))
                .and_then(serde_json::Value::as_str)
                == Some("shell_stop_unconfirmed")
        {
            let mut mapped = Self::new(
                ErrorCode::ServerError,
                vw_vocabulary::texts::STOP_COMMAND_UNCONFIRMED,
            )
            .with_method(method);
            mapped.server_code = Some("shell_stop_unconfirmed".to_owned());
            return mapped;
        }
        let (code, server_code) = match error {
            RpcError::ServerDead(_) | RpcError::Timeout { id: 0, .. } => {
                (ErrorCode::ServerUnavailable, None)
            }
            RpcError::Timeout { .. } => (ErrorCode::Timeout, None),
            RpcError::Remote { error, .. } => {
                if error
                    .data
                    .as_option()
                    .and_then(|data| data.get("harnessCode"))
                    .and_then(serde_json::Value::as_str)
                    == Some("session_busy")
                {
                    (ErrorCode::Denied, Some("sessionHeld".to_owned()))
                } else {
                    (ErrorCode::ServerError, Some(error.code.as_str().to_owned()))
                }
            }
            RpcError::Encode { .. } | RpcError::Decode { .. } | RpcError::Local { .. } => {
                (ErrorCode::Internal, None)
            }
        };
        let message = match error {
            RpcError::ServerDead(report)
                if matches!(method, "turn/interrupt" | "session/subagents/interrupt")
                    && matches!(
                        &report.cause,
                        vw_rpc::DeathCause::Wedged { method: waiting, .. } if waiting == method
                    ) =>
            {
                // The cause has only method, id and duration; the report's sensitive stderr tail stays out of logs.
                tracing::warn!(cause = %report.cause, "core: Stop interrupt deadline expired");
                STOP_RESTART_MESSAGE.to_owned()
            }
            RpcError::ServerDead(_) => {
                "Vibe could not finish this request. Try again when Vibe reconnects.".to_owned()
            }
            RpcError::Remote { error, .. } if method == "session/delete"
                && error.code.as_str() == "conflict"
                && error.message.starts_with("Session is already open:") => {
                "This chat is still in use. Close it where it is open, then try again.".to_owned()
            }
            RpcError::Remote { error, .. } if error.code.as_str() == "conflict" && error.message.starts_with("A turn is already running") && matches!(method, "session/history/clear" | "session/rewind" | "turn/start") => {
                "A reply is still running. Answer the pending approval or press Stop, then try again.".to_owned()
            }
            remote @ RpcError::Remote { error: refusal, .. } => {
                stop_refusal(method, refusal).unwrap_or_else(|| {
                    crate::config_validation::detail(refusal).unwrap_or_else(|| remote.to_string())
                })
            }
            RpcError::Timeout { id: 0, after, .. } => {
                format!("{method}: no ready server within {after:?}")
            }
            other => other.to_string(),
        };
        Self {
            code,
            message: clip(&message, MESSAGE_MAX),
            method: Some(clip(method, METHOD_MAX)),
            summary: None,
            server_code,
            capture_block: None,
            protected_values_withheld: None,
            repair: None,
        }
    }

    /// Maps a gate error for `method`.
    #[must_use]
    pub fn from_gate(method: &str, error: &GateError) -> Self {
        let code = match error {
            GateError::Denied { .. } => ErrorCode::Denied,
            GateError::InvalidParams { .. } | GateError::InvalidFolder { .. } => {
                ErrorCode::InvalidParams
            }
            GateError::ConfirmationRequired { .. } => ErrorCode::ConfirmationRequired,
            GateError::ConfirmationRejected { .. } => ErrorCode::ConfirmationRejected,
            GateError::ConfirmationDeclined { .. } => ErrorCode::ConfirmationDeclined,
            GateError::ConfirmationNotApplicable { .. } => ErrorCode::ConfirmationNotApplicable,
            GateError::Callback(fault) => callback_code(fault),
            GateError::Entropy(_) => ErrorCode::Internal,
            GateError::Transport(rpc) => return Self::from_rpc(method, rpc),
        };
        let summary = match error {
            GateError::ConfirmationRequired { summary, .. } => Some(summary.clone()),
            _ => None,
        };
        Self {
            code,
            message: clip(&error.to_string(), MESSAGE_MAX),
            method: Some(clip(method, METHOD_MAX)),
            summary,
            server_code: matches!(
                error,
                GateError::Denied {
                    reason: vw_gate::DenyReason::Stopped,
                    ..
                }
            )
            .then(|| "stopped".to_owned()),
            capture_block: None,
            protected_values_withheld: None,
            repair: None,
        }
    }
}

/// Longest method name kept in an error (the caller chose it; a hostile one can be huge).
const METHOD_MAX: usize = 200;
/// Longest message kept in an error.
const MESSAGE_MAX: usize = 1000;

/// The first `max` characters of `text`, with a marker when something was cut.
pub(crate) fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("...[cut]");
    out
}

fn callback_code(fault: &CallbackFault) -> ErrorCode {
    match fault {
        CallbackFault::UnknownCallback { .. } => ErrorCode::NotFound,
        _ => ErrorCode::CallbackRefused,
    }
}

#[cfg(test)]
mod tests {
    use super::{CoreError, ErrorCode};
    use serde_json::{Value, json};
    use vw_rpc::RpcError;

    fn local(error: impl std::error::Error + Send + Sync + 'static) -> RpcError {
        RpcError::Local {
            method: "session/start".to_owned(),
            source: Box::new(error),
        }
    }

    fn remote(method: &str, code: &str, message: &str, data: &Value) -> RpcError {
        RpcError::Remote {
            method: method.to_owned(),
            error: serde_json::from_value(json!({
                "code": code,
                "message": message,
                "data": data,
            }))
            .unwrap(),
        }
    }

    #[test]
    fn an_active_scheduled_turn_gives_manual_send_the_existing_busy_message() {
        let plain_busy =
            "A reply is still running. Answer the pending approval or press Stop, then try again.";
        for data in [
            json!({
                "harnessCode": "turn_conflict",
                "details": {"active_turn_id": "turn-scheduled"},
            }),
            json!({}),
        ] {
            let busy = remote(
                "turn/start",
                "conflict",
                "A turn is already running: turn-scheduled",
                &data,
            );
            let mapped = CoreError::from_rpc("turn/start", &busy);
            assert_eq!(mapped.code, ErrorCode::ServerError);
            assert_eq!(mapped.server_code.as_deref(), Some("conflict"));
            assert_eq!(mapped.method.as_deref(), Some("turn/start"));
            assert_eq!(mapped.message, plain_busy);
        }

        for unrelated in [
            remote(
                "turn/start",
                "conflict",
                "An unrelated conflict",
                &json!({"harnessCode":"turn_conflict"}),
            ),
            remote(
                "turn/start",
                "invalid_params",
                "A turn is already running: turn-scheduled",
                &json!({"harnessCode":"turn_conflict"}),
            ),
        ] {
            assert_ne!(
                CoreError::from_rpc("turn/start", &unrelated).message,
                plain_busy,
                "unrelated failures retain their own diagnostic"
            );
        }
        let other_method = remote(
            "config/model/write",
            "conflict",
            "A turn is already running: turn-scheduled",
            &json!({}),
        );
        assert_ne!(
            CoreError::from_rpc("config/model/write", &other_method).message,
            plain_busy,
            "a model write conflict is not a Send conflict"
        );
    }

    #[test]
    fn capture_refusals_keep_the_typed_reason_and_complete_agent_guidance() {
        let text = "No chat is selected. Ask the user to open this chat.";
        let error = crate::browser::act_error(&vw_browser::ActError {
            outcome: vw_browser::Outcome::Refused,
            text: text.into(),
            capture_block: Some(vw_preview::CaptureBlock::NoChatSelected),
            protected_values_withheld: None,
        });
        let wire = serde_json::to_value(&error).unwrap();
        assert_eq!(wire["captureBlock"], "noChatSelected");
        assert_eq!(wire["message"], text);
        assert_eq!(wire["code"], "denied");
        let raw = crate::browser::act_error(&vw_browser::ActError {
            outcome: vw_browser::Outcome::Refused,
            text: "Protected field values were withheld from this result.".into(),
            capture_block: None,
            protected_values_withheld: Some(3),
        });
        assert_eq!(
            serde_json::to_value(raw).unwrap()["protectedValuesWithheld"],
            3
        );
        assert!(
            serde_json::to_value(CoreError::new(ErrorCode::Denied, "other"))
                .unwrap()
                .get("captureBlock")
                .is_none()
        );
    }

    /// A session another window holds stays a `denied` / `sessionHeld` refusal.
    #[test]
    fn a_held_session_stays_a_held_refusal() {
        let held = crate::session_holder::held_refusal(4242);
        let mapped = CoreError::from_rpc("session/resume", &local(held.clone()));
        assert_eq!(mapped.code, ErrorCode::Denied);
        assert_eq!(mapped.server_code.as_deref(), Some("sessionHeld"));
        assert_eq!(mapped.message, held.message);
        assert_eq!(mapped.method.as_deref(), Some("session/resume"));
    }
}

#[cfg(test)]
#[path = "error_close_tests.rs"]
mod close_tests;

#[cfg(test)]
#[path = "stop_refused_tests.rs"]
mod stop_refused_tests;

#[cfg(test)]
mod shell_stop_tests {
    use serde_json::json;

    use super::{CoreError, ErrorCode, RpcError};

    #[test]
    fn only_a_stop_reply_projects_native_shell_uncertainty() {
        let detail = "The command's exit could not be confirmed.";
        for method in [
            "turn/interrupt",
            "session/subagents/interrupt",
            "callback/result",
        ] {
            let error = RpcError::Remote {
                method: method.to_owned(),
                error: serde_json::from_value(json!({
                    "code": "conflict",
                    "message": detail,
                    "data": {"harnessCode": "shell_stop_unconfirmed"},
                }))
                .unwrap(),
            };
            let mapped = CoreError::from_rpc(method, &error);
            assert_eq!(mapped.code, ErrorCode::ServerError);
            assert_eq!(
                mapped.server_code.as_deref(),
                Some("shell_stop_unconfirmed")
            );
            assert_eq!(
                mapped.message,
                vw_vocabulary::texts::STOP_COMMAND_UNCONFIRMED
            );
            let different_call = CoreError::from_rpc("session/read", &error);
            assert_eq!(different_call.server_code.as_deref(), Some("conflict"));
        }
    }
}
