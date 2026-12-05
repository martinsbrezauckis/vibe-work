//! The classification table: every client request method plus explicitly denied retired methods, exactly once.
//!
//! Depends on: vw-protocol (method markers for typed checks), class, error. Called by: gate
//! (dispatch), tests (`classified_methods`, `forwarded_without_unified_evidence`).
//! Invariants:
//! - One row per name in `vw_protocol::REQUEST_METHODS` (test `every_request_method_is_classified_
//!   exactly_once`), so a Vibe update that adds a method fails the test until it is classified.
//! - A method absent from the table is denied (`DenyReason::Unclassified`).
//! - Forwarded rows have unified-harness evidence in the protocol bench's report
//!   (`coverage[method].ok_on` contains `unified`) unless listed in
//!   [`FORWARDED_WITHOUT_UNIFIED_EVIDENCE`], which a test keeps exact.
//!
//! Classification rules (why a row sits where it does):
//! - Forwarded: reads and turn/session controls whose worst effect stays inside the user's own
//!   Vibe state and that the bench exercised on the unified harness. A forwarded row can still
//!   need a confirmation for some params (`session_rules`): `session/shellCommand` with any action
//!   but `interrupt` runs a host command with no approval in Vibe, so it needs a native
//!   confirmation bound to the exact command; `agentConfig` escalations on
//!   the session entry methods likewise.
//! - Privileged (P1): changes config or persistent state; the handler pins the shape.
//! - Confirmed (P2): installs or runs new code, adds a remote endpoint, changes where traffic
//!   goes, sends the repo or project data off the machine, or is destructive beyond one session.
//!   `projectLinks/*` are P2, reads included; retired `vibeCode/*` methods are denied.
//! - Denied: credentials, privacy-off telemetry, internal-only and dedicated-entry-point methods,
//!   legacy-only methods (we run unified), methods that answer `method_not_found`,
//!   and methods nobody exercised that move session state (`session/relocate`); worktree `prune` and
//!   `reap`, which remove dirty worktrees without naming their files.
//!
//! Aliases (`mcp/*` vs `mcp_catalog/*`) share a class; a P1 or P2 class needs no bench evidence
//! because it forwards nothing without a handler or a token.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::LazyLock;
use vw_protocol::RequestMethod;
use vw_protocol::request;

use crate::class::{Class, P1};
use crate::error::DenyReason;

/// Validates params against the generated type of one method.
pub(crate) type Check = fn(&Value) -> Result<(), String>;

/// One table row.
pub(crate) struct Row {
    pub(crate) method: &'static str,
    pub(crate) class: Class,
    /// Typed validation for rows that forward (Forwarded and Confirmed); `None` for the rest.
    pub(crate) check: Option<Check>,
}

/// Typed check for method marker `M`: params must deserialize into `M::Params` and must not carry
/// fields that type does not know, at any depth (serde would silently drop them, but the original
/// value is what gets forwarded, so an unknown field would reach Vibe).
///
/// Two validation rules:
/// - When the type is an object, the params must be a JSON object. serde also builds a struct
///   from a JSON array (fields by position); that form skipped the unknown-field check and was
///   forwarded as an array to Vibe, whose handlers take a dict.
/// - The error text never quotes a params value (`error.rs` invariant). serde's messages do
///   (`invalid type: string "..."`, `unknown variant ...`), so only messages known to be
///   value-free (a missing field names our own key) are passed through.
pub(crate) fn typed<M>(params: &Value) -> Result<(), String>
where
    M: RequestMethod,
    M::Params: DeserializeOwned + Serialize,
{
    if M::NAME == "loops/create" || M::NAME == "loops/update" {
        // This client only creates or edits interval loops; clock schedules remain unavailable.
        if params.get("cron").is_some() {
            return Err("clock schedules are not available here".to_owned());
        }
        if (M::NAME == "loops/create" || params.get("interval").is_some())
            && params
                .get("interval")
                .and_then(Value::as_str)
                .is_none_or(|interval| interval.trim().is_empty())
        {
            return Err("a non-empty interval is required".to_owned());
        }
    }
    let parsed: M::Params = serde_json::from_value(params.clone()).map_err(|e| value_free(&e))?;
    let echoed =
        serde_json::to_value(&parsed).map_err(|_| "params cannot be re-encoded".to_owned())?;
    if echoed.is_object() && !params.is_object() {
        return Err("params must be an object".to_owned());
    }
    match first_unknown(params, &echoed, true) {
        Some(extra) => Err(format!("unknown field `{extra}`")),
        None => Ok(()),
    }
}

/// The first key of `given` that the re-encoded typed value `known` does not carry, as a dotted path
/// (array items by index), or `None`. Below the top level a key whose value is null counts as known:
/// an optional field set to null is dropped when re-encoded, and a null carries nothing to Vibe.
fn first_unknown(given: &Value, known: &Value, top: bool) -> Option<String> {
    match (given, known) {
        (Value::Object(given), Value::Object(known)) => {
            given.iter().find_map(|(key, value)| match known.get(key) {
                Some(inner) => {
                    first_unknown(value, inner, false).map(|rest| format!("{key}.{rest}"))
                }
                None if !top && value.is_null() => None,
                None => Some(key.clone()),
            })
        }
        (Value::Array(given), Value::Array(known)) => {
            given
                .iter()
                .zip(known)
                .enumerate()
                .find_map(|(i, (given, known))| {
                    first_unknown(given, known, false).map(|rest| format!("{i}.{rest}"))
                })
        }
        _ => None,
    }
}

/// A description of a serde error that cannot contain a params value.
fn value_free(error: &serde_json::Error) -> String {
    let text = error.to_string();
    if text.starts_with("missing field `") {
        text
    } else {
        "a field has the wrong type or value".to_owned()
    }
}

macro_rules! fwd {
    ($m:literal, $t:ident) => {
        Row {
            method: $m,
            class: Class::Forwarded,
            check: Some(typed::<request::$t>),
        }
    };
}
macro_rules! p1 {
    ($m:literal, $k:ident) => {
        Row {
            method: $m,
            class: Class::Privileged(P1::$k),
            check: None,
        }
    };
}
macro_rules! p2 {
    ($m:literal, $t:ident) => {
        Row {
            method: $m,
            class: Class::Confirmed,
            check: Some(typed::<request::$t>),
        }
    };
}
/// A confirmed row whose check is the MCP add rule (`mcp_url`): the generated type plus the
/// address policy, so a refused address never reaches the native dialog.
macro_rules! p2_add {
    ($m:literal, $t:ident) => {
        Row {
            method: $m,
            class: Class::Confirmed,
            check: Some(crate::mcp_url::check_add::<request::$t>),
        }
    };
}
/// A confirmed row whose check is the proxy-settings rule (`proxy_write`): the generated type plus the value
/// rules, so a refused value never reaches the native dialog.
macro_rules! p2_proxy {
    ($m:literal, $t:ident) => {
        Row {
            method: $m,
            class: Class::Confirmed,
            check: Some(crate::proxy_write::check_write::<request::$t>),
        }
    };
}
macro_rules! deny {
    ($m:literal, $r:ident) => {
        Row {
            method: $m,
            class: Class::Denied(DenyReason::$r),
            check: None,
        }
    };
}

/// Forwarded methods without `unified` in the bench report's `ok_on`, each with the evidence that
/// justifies forwarding it anyway. A test fails if this list and the report disagree.
pub const FORWARDED_WITHOUT_UNIFIED_EVIDENCE: &[(&str, &str)] = &[
    (
        "loops/run",
        "Vibe 3.1.5's loop run operation is exposed by the client; its pinned runtime's single due timestamp is covered by the loop probe",
    ),
    (
        "loops/update",
        "Vibe 3.1.5's loop update operation is exposed by the client; the pinned runtime's interval update is covered by the loop probe",
    ),
    (
        "session/turn/queue/edit/start",
        "Session-scoped queue edit lock; the older bench predates this method.",
    ),
    (
        "session/turn/queue/edit/save",
        "Session-scoped queue edit save; the existing queue content and anchor checks also apply.",
    ),
    (
        "session/turn/queue/edit/cancel",
        "Session-scoped queue edit cancellation; the older bench predates this method.",
    ),
    (
        "session/turn/queue/edit/abandon",
        "Session-scoped queue edit release; the older bench predates this method.",
    ),
    (
        "session/context/read",
        "real pinned unified-server context read through the core: unmeasured and measured sums, file content, unchanged history and no model request; the older bench predates this method",
    ),
    (
        "session/lease/subscribe",
        "unified-server regression covers foreign ownership, refusal before resume, release and our own server; the older bench predates this use",
    ),
    (
        "session/markAsUnseen",
        "user-initiated counterpart of markAsSeen with only a session id; the unified bench predates this method",
    ),
    (
        "session/rewind",
        "the bench's rewind runs: rewind in place and as a fork works on the unified harness when turn/start carries clientUserMessageId; the final report only has the earlier legacy-harness run",
    ),
    (
        "session/subagents/interrupt",
        "not covered by the bench; interrupts owned children through their parent runtime; child and sibling isolation is exercised by integration tests",
    ),
    (
        "session/subagents/read",
        "native per-subagent usage ledger for the Usage screen; read only, scoped to its parent chat",
    ),
    (
        "session/turn/queue/steer",
        "not covered by the bench; sibling of the queue ops that pass on unified; params are three ids",
    ),
    (
        "turn/retry",
        "real pinned Vibe 3.1.5 turn retry through the core with a local provider covers a failed turn, saved model and thinking, and an idempotent duplicate; the older bench predates this method",
    ),
];

static TABLE: &[Row] = &[
    deny!("initialize", InternalOnly),
    // These upstream features have no Vibe Work command surface; OIDC exposes credentials.
    deny!("projects/create", NoEvidence),
    deny!("projects/list", NoEvidence),
    deny!("projects/remove", NoEvidence),
    deny!("projects/rename", NoEvidence),
    p2!("skills/local/delete", SkillsLocalDelete),
    p1!("skills/local/list", SkillsLocal),
    p1!("skills/local/read", SkillsLocal),
    p1!("skills/local/setEnabled", SkillsLocal),
    p1!("skills/local/write", SkillsLocal),
    deny!("skills/deleteLocal", NoUserInterface),
    deny!("storage/leftovers/clean", NoUserInterface),
    deny!("storage/sessions/delete", NoUserInterface),
    deny!("vibebot/deliver", InternalOnly),
    deny!("vibebot/follow", InternalOnly),
    deny!("vibebot/localTools", InternalOnly),
    deny!("setup/oidc-cancel", Credential),
    deny!("setup/oidc-clear", Credential),
    deny!("platformCredentials/headers", Credential),
    deny!("setup/oidc-poll", Credential),
    deny!("setup/oidc-probe", Credential),
    deny!("setup/oidc-start", Credential),
    deny!("imports/discover", NoUserInterface),
    deny!("imports/start", NoUserInterface),
    deny!("imports/read", NoUserInterface),
    fwd!("session/turn/queue/edit/start", SessionTurnQueueEditStart),
    fwd!("session/turn/queue/edit/save", SessionTurnQueueEditSave),
    fwd!("session/turn/queue/edit/cancel", SessionTurnQueueEditCancel),
    fwd!(
        "session/turn/queue/edit/abandon",
        SessionTurnQueueEditAbandon
    ),
    // Native subagent lifecycle and the Usage screen's per-subagent ledger.
    fwd!("session/subagents/interrupt", SessionSubagentsInterrupt),
    fwd!("session/subagents/read", SessionSubagentsRead),
    deny!("session/subagents/wait", NoUserInterface),
    // New in Vibe 3.0.3 (session artifacts: pull and merge requests linked to the session's branch,
    // experimental upstream); no Vibe Work screen uses them. `artifacts/sync` asks the
    // provider (`gh` / `glab`) for the current state.
    deny!("artifacts/list", NoUserInterface),
    deny!("artifacts/markViewed", NoUserInterface),
    deny!("artifacts/sync", NoUserInterface),
    deny!("artifacts/subscribe", NoUserInterface),
    // 3.2.1 methods with no desktop action or reviewed privilege contract.
    deny!("hooks/delete", NoUserInterface),
    deny!("hooks/list", NoUserInterface),
    deny!("hooks/save", NoUserInterface),
    deny!("loops/preview", NoUserInterface),
    deny!("plugins/local/details", NoUserInterface),
    deny!("session/pendingCallback/answer", NoUserInterface),
    deny!("session/pendingCallbacks/read", NoUserInterface),
    deny!("session/rememberedApprovals/list", NoUserInterface),
    deny!("session/rememberedApprovals/revoke", NoUserInterface),
    deny!("session/states/subscribe", NoUserInterface),
    deny!("session/stored/subscribe", NoUserInterface),
    deny!("session/suggestPrompt", NoUserInterface),
    deny!("session/turnsInFlight/interrupt", NoUserInterface),
    deny!("session/turnsInFlight/read", NoUserInterface),
    deny!("session/view", NoUserInterface),
    deny!("setup/load-credential", Credential),
    deny!("subscriptions/list", NoUserInterface),
    deny!("subscriptions/set", NoUserInterface),
    fwd!("session/context/read", SessionContextRead),
    fwd!("account/read", AccountRead),
    deny!("agents/install", NotSupported),
    deny!("agents/list", NotOnUnified),
    deny!("agents/uninstall", NotSupported),
    deny!("callback/result", DedicatedEntryPoint),
    // New in Vibe 2.26.1. Read-only in Vibe's source (`app_server/_resources.py`: the effective config
    // of one session), but no bench scenario has exercised it on the unified harness and Vibe Work does not call it:
    // denied like `session/relocate` until a scenario covers it, then forwarded.
    deny!("config/effective/read", NoEvidence),
    fwd!("config/fields/read", ConfigFieldsRead),
    fwd!("config/proxy/read", ConfigProxyRead),
    p2_proxy!("config/proxy/write", ConfigProxyWrite),
    p1!("config/model/write", ModelWrite),
    fwd!("config/read", ConfigRead),
    fwd!("config/reload", ConfigReload),
    fwd!("config/schema", ConfigSchema),
    p1!("config/write", ConfigWrite),
    fwd!("connectors/auth/read", ConnectorsAuthRead),
    fwd!("connectors/read", ConnectorsRead),
    fwd!("connectors/refresh", ConnectorsRefresh),
    p2!(
        "connector_catalog/auth/request",
        ConnectorCatalogAuthRequest
    ),
    // Connect of a connector that needs no sign-in: makes the user's own default connection on their Mistral
    // account (no secret in it; the key proxy checks the body). The Tools board's Connect is the window's click.
    p2!("connector_catalog/connect", ConnectorCatalogConnect),
    fwd!("connector_catalog/read", ConnectorCatalogRead),
    fwd!("connector_catalog/refresh", ConnectorCatalogRefresh),
    p1!("connector_catalog/toggle", ConnectorToggle),
    deny!("diagnostics/list", NotSupported),
    fwd!("diagnostics/logs/read", DiagnosticsLogsRead),
    fwd!("events/read", EventsRead),
    deny!("feedback/record", Privacy),
    fwd!("feedback/shouldShow", FeedbackShouldShow),
    deny!("session/history/get", NotOnUnified),
    fwd!("identity/read", IdentityRead),
    fwd!("loops/clear", LoopsClear),
    fwd!("loops/create", LoopsCreate),
    fwd!("loops/delete", LoopsDelete),
    fwd!("loops/list", LoopsList),
    // Vibe 3.1.5 adds direct execution and interval-only mutation for the Loops list.
    fwd!("loops/run", LoopsRun),
    fwd!("loops/update", LoopsUpdate),
    p2_add!("mcp/add", McpAdd),
    p2!("mcp/login", McpLogin),
    p1!("mcp/logout", McpNamed),
    fwd!("mcp/read", McpRead),
    fwd!("mcp/refresh", McpRefresh),
    p1!("mcp/toggle", McpToggle),
    p2_add!("mcp_catalog/add", McpCatalogAdd),
    p2!("mcp_catalog/login", McpCatalogLogin),
    p1!("mcp_catalog/logout", McpNamed),
    fwd!("mcp_catalog/read", McpCatalogRead),
    fwd!("mcp_catalog/refresh", McpCatalogRefresh),
    p1!("mcp_catalog/remove", McpNamed),
    p1!("mcp_catalog/toggle", McpToggle),
    fwd!("narration/summarize", NarrationSummarize),
    fwd!("plugin/info", PluginInfo),
    // Only the core may reload: it holds the chat through the reopen and binds its host hooks again.
    deny!("plugin/reload", InternalOnly),
    // Native switches bypass the app approval/revocation and refresh lifecycle.
    // Inventory is projected by the core with its own trusted-folder policy.
    deny!("plugins/local/list", InternalOnly),
    deny!("plugins/local/setEnabled", InternalOnly),
    fwd!("plugins/read", PluginsRead),
    fwd!("plugin_catalog/read", PluginCatalogRead),
    deny!("providerAuth/read", Credential),
    deny!("projectLinks/create", NotSupported),
    p2!("projectLinks/inspectRoot", ProjectLinksInspectRoot),
    deny!("projectLinks/link", NotSupported),
    deny!("projectLinks/list", NotSupported),
    deny!("projectLinks/picker/load", NotSupported),
    deny!("projectLinks/picker/loadMore", NotSupported),
    p2!("projectLinks/resolveRoot", ProjectLinksResolveRoot),
    deny!("projectLinks/save", NotSupported),
    p2!("projectLinks/unlink", ProjectLinksUnlink),
    // Root mutation has no reviewed Vibe Work flow.
    deny!("projects/setRoots", NoUserInterface),
    deny!("review/approve", NotOnUnified),
    deny!("review/baseline", NotOnUnified),
    deny!("review/hunks", NotOnUnified),
    deny!("review/revert", NotOnUnified),
    deny!("review/state", NotOnUnified),
    deny!("review/turnDiff", NotOnUnified),
    fwd!("runtime/read", RuntimeRead),
    p1!("session/agent/update", AgentUpdate),
    p1!("session/approvalPolicy/update", ApprovalPolicyUpdate),
    fwd!(
        "session/backgroundProcess/output",
        SessionBackgroundProcessOutput
    ),
    fwd!(
        "session/backgroundProcess/stop",
        SessionBackgroundProcessStop
    ),
    fwd!("session/compact", SessionCompact),
    fwd!("session/continue", SessionContinue),
    fwd!("session/context/inject", SessionContextInject),
    fwd!("session/delete", SessionDelete),
    fwd!("session/fork", SessionFork),
    fwd!("session/history/clear", SessionHistoryClear),
    fwd!("session/history/list", SessionHistoryList),
    // Fresh native lease snapshot; never resumes or takes ownership of a session.
    fwd!("session/lease/subscribe", SessionLeaseSubscribe),
    // Left-turn controls require a separately reviewed resume policy.
    deny!("session/leftTurns/interrupt", NoUserInterface),
    deny!("session/leftTurns/read", NoUserInterface),
    fwd!("session/list", SessionList),
    fwd!("session/log/read", SessionLogRead),
    fwd!("session/markAsSeen", SessionMarkAsSeen),
    fwd!("session/markAsUnseen", SessionMarkAsUnseen),
    // MCP Apps have no approved app bridge or user interaction here.
    deny!("session/mcpApp/callTool", NoUserInterface),
    deny!("session/mcpApp/readResource", NoUserInterface),
    fwd!("session/pin", SessionPin),
    fwd!("session/archive", SessionArchive),
    fwd!("session/read", SessionRead),
    fwd!("session/ready/read", SessionReadyRead),
    fwd!("session/ready/wait", SessionReadyWait),
    deny!("session/relocate", NoEvidence),
    // Moving chats requires Vibe's local-projects experiment, which stays off.
    deny!("session/move", NoEvidence),
    fwd!("session/rename", SessionRename),
    fwd!("session/resume", SessionResume),
    fwd!("session/rewind", SessionRewind),
    fwd!("session/rewind/read", SessionRewindRead),
    fwd!("session/settings/update", SessionSettingsUpdate),
    fwd!("session/shellCommand", SessionShellCommand),
    fwd!("session/start", SessionStart),
    fwd!("session/stop", SessionStop),
    deny!("session/title/update", NotSupported),
    fwd!("session/turns/list", SessionTurnsList),
    fwd!("setup/status", SetupStatus),
    deny!("setup/store-credential", Credential),
    p1!("setup/submit-choices", SetupChoices),
    deny!("shell/interrupt", NotSupported),
    deny!("shell/run", NotSupported),
    fwd!("skills/catalog", SkillsCatalog),
    p2!("skills/convertLocal", SkillsConvertLocal),
    fwd!("skills/detail", SkillsDetail),
    p2!("skills/import", SkillsImport),
    fwd!("skills/installed", SkillsInstalled),
    fwd!("skills/list", SkillsList),
    p1!("skills/remove", SkillRemove),
    p1!("skills/setAlias", SkillSetAlias),
    p1!("skills/setEnabled", SkillSetEnabled),
    p2!("skills/setLatest", SkillsSetLatest),
    p2!("skills/setVersion", SkillsSetVersion),
    fwd!("skills/updates", SkillsUpdates),
    fwd!("skills/versions", SkillsVersions),
    deny!("stats/read", NotSupported),
    deny!("telemetry/record", Privacy),
    // Not forwarded; the core answers it from `runtime/read` (vw-core-api `tools_list`).
    deny!("tools/list", NotSupported),
    fwd!("session/turn/enqueue", SessionTurnEnqueue),
    fwd!("session/turn/queue/read", SessionTurnQueueRead),
    fwd!("session/turn/queue/remove", SessionTurnQueueRemove),
    fwd!("session/turn/queue/replace", SessionTurnQueueReplace),
    fwd!("session/turn/queue/steer", SessionTurnQueueSteer),
    fwd!("session/turn/queue/resume", SessionTurnQueueResume),
    fwd!("turn/interrupt", TurnInterrupt),
    fwd!("turn/retry", TurnRetry),
    fwd!("turn/start", TurnStart),
    fwd!("turn/steer", TurnSteer),
    // Vibe Work's own speech controls do not call the new server voice methods.
    deny!("voice/narrate", NoUserInterface),
    deny!("voice/narrateCancel", NoUserInterface),
    deny!("voice/transcribeCancel", NoUserInterface),
    deny!("voice/transcribeStart", NoUserInterface),
    deny!("voice/transcribeStop", NoUserInterface),
    deny!("vibeCode/projects/cancel", NotSupported),
    deny!("vibeCode/projects/create", NotSupported),
    deny!("vibeCode/projects/loadMore", NotSupported),
    deny!("vibeCode/projects/open", NotSupported),
    deny!("vibeCode/projects/recover", NotSupported),
    deny!("vibeCode/projects/select", NotSupported),
    deny!("vibeCode/projects/unlink", NotSupported),
    deny!("vibeCode/teleport/cancel", NotSupported),
    deny!("vibeCode/teleport/push/respond", NotSupported),
    deny!("vibeCode/teleport/start", NotSupported),
    fwd!("workspace/git/checkouts", WorkspaceGitCheckouts),
    p1!("workspace/git/worktrees/limit/update", WorktreeLimit),
    fwd!("workspace/git/worktrees/list", WorkspaceGitWorktreesList),
    // Vibe Work never prunes worktrees by a count.
    deny!("workspace/git/worktrees/prune", UnnamedRemoval),
    deny!("workspace/git/worktrees/reap", UnnamedRemoval),
    deny!("workspace/git/worktrees/reap/cancel", NotSupported),
    p1!("workspace/git/worktrees/remove", WorktreeRemove),
    fwd!("workspace/prompt/prepare", WorkspacePromptPrepare),
    p1!("workspace/trust/decision", WorkspaceTrust),
    fwd!(
        "workspace/trust/untrustedConfig",
        WorkspaceTrustUntrustedConfig
    ),
    fwd!("workspace/trust/status", WorkspaceTrustStatus),
    // Runtime operations without a reviewed client flow stay closed.
    deny!("config/subscribe", NoEvidence),
    deny!("config/telemetry/read", NoEvidence),
    deny!("config/telemetry/update", Privacy),
    deny!("goal/clear", NoEvidence),
    deny!("goal/get", NoEvidence),
    deny!("goal/set", NoEvidence),
    deny!("projects/link", NoEvidence),
    deny!("projects/retireCloud", NoEvidence),
    deny!("projects/setCloud", NoEvidence),
    deny!("storage/usage/read", NoEvidence),
    deny!("storage/usage/refresh", NoEvidence),
    deny!("workspace/git/worktrees/auto/update", NoEvidence),
    deny!("workspace/trust/folders/add", NoEvidence),
    deny!("workspace/trust/folders/inspect", NoEvidence),
    deny!("workspace/trust/folders/list", NoEvidence),
    deny!("workspace/trust/folders/update", NoEvidence),
];

static INDEX: LazyLock<HashMap<&'static str, &'static Row>> =
    LazyLock::new(|| TABLE.iter().map(|row| (row.method, row)).collect());

/// Looks up a method; `None` means unclassified (the gate denies it).
pub(crate) fn row(method: &str) -> Option<&'static Row> {
    INDEX.get(method).copied()
}

/// The class of a client request method, or `None` when the method is not in the table.
#[must_use]
pub fn classify(method: &str) -> Option<Class> {
    row(method).map(|r| r.class.clone())
}

/// Every classified method with its class, in table order (tests walk this).
pub fn classified_methods() -> impl Iterator<Item = (&'static str, Class)> {
    TABLE.iter().map(|r| (r.method, r.class.clone()))
}

/// Forwarded methods that lack unified-harness evidence in the bench report, with the reason each
/// is forwarded anyway.
#[must_use]
pub fn forwarded_without_unified_evidence() -> &'static [(&'static str, &'static str)] {
    FORWARDED_WITHOUT_UNIFIED_EVIDENCE
}

#[cfg(test)]
mod turn_retry_tests {
    use super::{Class, classify, typed};
    use serde_json::json;
    use vw_protocol::request;

    #[test]
    fn retry_requires_the_failed_turn_and_keeps_only_protocol_fields() {
        assert_eq!(classify("turn/retry"), Some(Class::Forwarded));
        let check = typed::<request::TurnRetry>;
        assert!(
            check(&json!({"sessionId":"s", "expectedTurnId":"t", "idempotencyKey":"click"}))
                .is_ok()
        );
        assert!(check(&json!({"sessionId":"s", "idempotencyKey":"click"})).is_err());
        assert!(check(&json!({"sessionId":"s", "expectedTurnId":"t", "message":[]})).is_err());
    }
}

#[cfg(test)]
mod loops_run_update_tests {
    use super::{Class, classify, typed};
    use serde_json::json;
    use vw_protocol::request;

    #[test]
    fn run_and_update_are_forwarded() {
        for method in ["loops/run", "loops/update"] {
            assert_eq!(classify(method), Some(Class::Forwarded), "{method}");
        }
    }

    #[test]
    fn update_allows_interval_only_and_refuses_cron() {
        let check = typed::<request::LoopsUpdate>;
        assert!(check(&json!({"sessionId":"s", "loopId":"l", "prompt":"x"})).is_ok());
        assert!(check(&json!({"sessionId":"s", "loopId":"l"})).is_err());
        assert!(
            check(&json!({"sessionId":"s", "loopId":"l", "prompt":"x", "extra":true})).is_err()
        );
        let run = typed::<request::LoopsRun>;
        assert!(run(&json!({"sessionId":"s", "loopId":"l"})).is_ok());
        assert!(run(&json!({"sessionId":"s", "loopId":"l", "extra":true})).is_err());
        assert!(
            check(&json!({"sessionId":"s", "loopId":"l", "prompt":"x", "interval":"5m"})).is_ok()
        );
        assert!(
            check(&json!({"sessionId":"s", "loopId":"l", "prompt":"x", "cron":"* * * * *"}))
                .is_err()
        );
        assert!(
            check(&json!({"sessionId":"s", "loopId":"l", "prompt":"x", "interval":""})).is_err()
        );
        assert!(
            check(&json!({"sessionId":"s", "loopId":"l", "prompt":"x", "interval":null})).is_err()
        );
    }
}
