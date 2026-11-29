//! Typed handlers for `config/write` and `config/model/write` (class P1).
//!
//! Depends on: shape, profile, error, canonical. Called by: privileged.
//! Invariants:
//! - `config/write` accepts only paths on [`CONFIG_KEYS`], each with a value of its own type, and
//!   `/models/<configured alias>/top_p`, `/max_output_tokens` and `/auto_compact_threshold` with a value in
//!   range.
//!   Anything that can run code or redirect traffic (`/mcp_servers`, `/hooks`, `/providers`,
//!   `/models`, `/tools/...`, proxy and TLS settings) is not listed, so it is refused.
//! - One bad op refuses the whole call; nothing is partly applied.
//! - `config/model/write` accepts a model alias Vibe reported in `runtime/read`, a non-blank
//!   provider level, or both, with `sessionOnly: true`; chat picks never write the user default.
//! - Making `auto-approve` the default approval policy is an escalation (needs a native confirmation).
//! - The two privacy switches (`/enable_telemetry`, `/experiments/enable`) accept only OFF.
//!   Enabling one or removing its key is refused because the guarded runtime disables data sharing.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::error::{DenyReason, GateError};
use crate::profile::{escalates, is_agent, is_policy};
use crate::shape::{Field, Kind, check, invalid, opt, req};

/// What value a config path takes.
#[derive(Clone, Copy)]
enum KeyType {
    Bool,
    Theme,
    DefaultAgent,
    DefaultApprovalPolicy,
    ActiveModel,
    /// A managed data-sharing switch: only off is allowed.
    Privacy,
    /// Seconds, 0 to 3600 (`api_stream_idle_timeout`, 0 = off).
    Seconds,
}

/// The config keys the app may write: display and behaviour settings plus the model pick.
/// Source of the names: `ConfigView` (generated protocol type). Not listed on purpose:
/// `enable_system_trust_store` (TLS trust), `log_level`, every `experimental_*`, and all
/// structured keys. The privacy switches are listed as [`KeyType::Privacy`].
const CONFIG_KEYS: &[(&str, KeyType)] = &[
    ("/theme", KeyType::Theme),
    ("/disable_welcome_banner_animation", KeyType::Bool),
    ("/show_dangerous_directory_warning", KeyType::Bool),
    ("/autocopy_to_clipboard", KeyType::Bool),
    ("/file_watcher_for_autocomplete", KeyType::Bool),
    ("/ask_confirmation_on_exit", KeyType::Bool),
    ("/voice_mode_enabled", KeyType::Bool),
    ("/narrator_enabled", KeyType::Bool),
    ("/show_thinking_nodes", KeyType::Bool),
    ("/show_subagent_status_list", KeyType::Bool),
    ("/enable_update_checks", KeyType::Bool),
    ("/enable_notifications", KeyType::Bool),
    ("/default_agent", KeyType::DefaultAgent),
    ("/default_approval_policy", KeyType::DefaultApprovalPolicy),
    ("/active_model", KeyType::ActiveModel),
    // Agent capabilities and the timeout for a silent stream response.
    ("/enable_background_processes", KeyType::Bool),
    ("/enable_subagents", KeyType::Bool),
    ("/api_stream_idle_timeout", KeyType::Seconds),
    ("/enable_telemetry", KeyType::Privacy),
    ("/experiments/enable", KeyType::Privacy),
];

/// Most ops in one `config/write`.
const MAX_OPS: usize = 16;

const CONFIG_WRITE_FIELDS: &[Field] = &[
    req("sessionId", Kind::Text(128)),
    req("ops", Kind::Any),
    opt("reason", Kind::Text(200)),
    opt("reloadRuntime", Kind::Bool),
];

const MODEL_WRITE_FIELDS: &[Field] = &[
    req("sessionId", Kind::Text(128)),
    req("sessionOnly", Kind::Bool),
    opt("modelAlias", Kind::Text(128)),
    opt("reasoningEffort", Kind::Text(128)),
];

fn policy(method: &str, rule: &str) -> GateError {
    GateError::Denied {
        method: method.to_owned(),
        reason: DenyReason::Policy(rule.to_owned()),
    }
}

/// Validates `config/write`. Returns a confirmation summary when the call escalates.
pub(crate) fn config_write(
    method: &str,
    params: &Value,
    aliases: &HashSet<String>,
) -> Result<Option<String>, GateError> {
    let object = check(method, params, CONFIG_WRITE_FIELDS)?;
    let ops = object
        .get("ops")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid(method, "`ops` must be an array"))?;
    if ops.is_empty() || ops.len() > MAX_OPS {
        return Err(invalid(
            method,
            format!("`ops` needs 1 to {MAX_OPS} entries"),
        ));
    }
    let mut escalation = None;
    for op in ops {
        if let Some(summary) = check_op(method, op, aliases)? {
            escalation = Some(summary);
        }
    }
    Ok(escalation)
}

fn check_op(
    method: &str,
    op: &Value,
    aliases: &HashSet<String>,
) -> Result<Option<String>, GateError> {
    let map: &Map<String, Value> = op
        .as_object()
        .ok_or_else(|| invalid(method, "each op must be an object"))?;
    if let Some(extra) = map
        .keys()
        .find(|k| !matches!(k.as_str(), "op" | "path" | "value" | "targetLayer"))
    {
        return Err(invalid(method, format!("unknown op field `{extra}`")));
    }
    // Only the default layer is verified; any other layer name is unexplored.
    if map.get("targetLayer").is_some_and(|v| !v.is_null()) {
        return Err(policy(method, "targetLayer is not allowed"));
    }
    let kind = map.get("op").and_then(Value::as_str);
    let path = map
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(method, "each op needs a `path` string"))?;
    if let Some(field) = model_field(path, aliases) {
        return check_model_field(method, kind, field, map.get("value"));
    }
    let Some((_, value_kind)) = CONFIG_KEYS.iter().find(|(p, _)| *p == path) else {
        return Err(policy(method, "config path is not on the allowlist"));
    };
    match kind {
        Some("remove") => {
            if map.get("value").is_some() {
                return Err(invalid(method, "`remove` takes no value"));
            }
            if matches!(value_kind, KeyType::Privacy) {
                return Err(policy(method, "data sharing is disabled by Vibe Work"));
            }
            if matches!(value_kind, KeyType::DefaultApprovalPolicy) {
                return Err(policy(method, "set the default approval policy explicitly"));
            }
            Ok(None)
        }
        Some("set") => {
            let value = map
                .get("value")
                .ok_or_else(|| invalid(method, "`set` needs a value"))?;
            check_value(method, *value_kind, value, aliases)
        }
        _ => Err(invalid(method, "`op` must be `set` or `remove`")),
    }
}

fn check_value(
    method: &str,
    kind: KeyType,
    value: &Value,
    aliases: &HashSet<String>,
) -> Result<Option<String>, GateError> {
    let bad = || invalid(method, "value has the wrong type for this config key");
    match kind {
        KeyType::Bool => value.is_boolean().then_some(None).ok_or_else(bad),
        KeyType::Privacy => match value.as_bool() {
            Some(false) => Ok(None),
            Some(true) => Err(policy(method, "data sharing is disabled by Vibe Work")),
            None => Err(bad()),
        },
        KeyType::Theme => {
            let ok = value.as_str().is_some_and(|s| {
                !s.is_empty()
                    && s.len() <= 64
                    && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            });
            ok.then_some(None).ok_or_else(bad)
        }
        KeyType::DefaultAgent => value
            .as_str()
            .filter(|name| is_agent(name))
            .map(|_| None)
            .ok_or_else(bad),
        KeyType::DefaultApprovalPolicy => match value.as_str() {
            Some(name) if is_policy(name) => Ok(escalates(name).then(|| {
                format!(
                    "Make {} the default access mode: tools run without asking, including outside the folder, except tools you set to Ask or Never.",
                    vw_vocabulary::label("accessModes", "auto-approve")
                )
            })),
            _ => Err(bad()),
        },
        KeyType::Seconds => value
            .as_f64()
            .filter(|s| (0.0..=3600.0).contains(s))
            .map(|_| None)
            .ok_or_else(bad),
        KeyType::ActiveModel => match value.as_str() {
            Some(alias) if aliases.contains(alias) => Ok(None),
            _ => Err(bad()),
        },
    }
}

/// Validates `config/model/write`.
pub(crate) fn model_write(
    method: &str,
    params: &Value,
    aliases: &HashSet<String>,
) -> Result<(), GateError> {
    let object = check(method, params, MODEL_WRITE_FIELDS)?;
    if object.get("sessionOnly") != Some(&Value::Bool(true)) {
        return Err(policy(method, "model picks require sessionOnly: true"));
    }
    let alias = object.get("modelAlias").filter(|v| !v.is_null());
    let effort = object.get("reasoningEffort").filter(|v| !v.is_null());
    // 3.0.4 preserves provider-defined words; the provider's catalogue owns their meaning.
    if effort
        .and_then(Value::as_str)
        .is_some_and(|s| s.chars().any(char::is_whitespace))
    {
        return Err(invalid(
            method,
            "`reasoningEffort` must be a non-blank word",
        ));
    }
    if alias.is_none() && effort.is_none() {
        return Err(invalid(method, "needs `modelAlias` or `reasoningEffort`"));
    }
    if let Some(alias) = alias.and_then(Value::as_str)
        && !aliases.contains(alias)
    {
        return Err(policy(
            method,
            "model alias is not one of the configured models",
        ));
    }
    Ok(())
}

/// The per-model fields the app may write (Vibe `ModelConfig`): nucleus sampling, the output cap and the compaction
/// point.
#[derive(Clone, Copy)]
enum ModelField {
    /// `top_p`: (0, 1].
    TopP,
    /// `max_output_tokens`: 1 to 1,048,576.
    MaxOutputTokens,
    /// `auto_compact_threshold` (Vibe 3.0.3): a whole token count in [`COMPACT_THRESHOLD`]. Vibe refuses 0 and a
    /// count outside the range its model's window allows; the window is Vibe's to know, so this rule only keeps the
    /// value a plain token count and the window check stays Vibe's.
    AutoCompactThreshold,
}

/// The compaction point's outer range: Vibe's smallest allowed threshold for any window
/// (`completion_profile/bounds.py` `THRESHOLD_MIN_FLOOR`) up to four times the largest window Mistral serves.
const COMPACT_THRESHOLD: std::ops::RangeInclusive<u64> = 10_000..=4_194_304;

/// `/models/<alias>/<field>` for a configured alias (the JSON-pointer token unescaped) and an allowed field.
fn model_field(path: &str, aliases: &HashSet<String>) -> Option<ModelField> {
    let rest = path.strip_prefix("/models/")?;
    let (token, field) = rest.rsplit_once('/')?;
    if token.contains('/') {
        return None;
    }
    let alias = token.replace("~1", "/").replace("~0", "~");
    if !aliases.contains(&alias) {
        return None;
    }
    match field {
        "top_p" => Some(ModelField::TopP),
        "max_output_tokens" => Some(ModelField::MaxOutputTokens),
        "auto_compact_threshold" => Some(ModelField::AutoCompactThreshold),
        _ => None,
    }
}

/// `set` with a value in range, or `remove` (back to the provider default). Never an escalation.
fn check_model_field(
    method: &str,
    op: Option<&str>,
    field: ModelField,
    value: Option<&Value>,
) -> Result<Option<String>, GateError> {
    let bad = || {
        invalid(
            method,
            "value has the wrong type or range for this model field",
        )
    };
    match (op, value) {
        (Some("remove"), None) => Ok(None),
        (Some("remove"), Some(_)) => Err(invalid(method, "`remove` takes no value")),
        (Some("set"), Some(v)) => {
            let ok = match field {
                ModelField::TopP => v.as_f64().is_some_and(|p| p > 0.0 && p <= 1.0),
                ModelField::MaxOutputTokens => {
                    v.as_u64().is_some_and(|n| (1..=1_048_576).contains(&n))
                }
                ModelField::AutoCompactThreshold => {
                    v.as_u64().is_some_and(|n| COMPACT_THRESHOLD.contains(&n))
                }
            };
            if ok { Ok(None) } else { Err(bad()) }
        }
        (Some("set"), None) => Err(invalid(method, "`set` needs a value")),
        _ => Err(invalid(method, "`op` must be `set` or `remove`")),
    }
}
