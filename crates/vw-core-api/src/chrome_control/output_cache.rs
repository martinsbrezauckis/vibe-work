//! App-owned frozen receipt buffer, outside helper/extension cursors; called by the gateway and batch finisher.
//! Binds every page to its chat, live session and original permission; stores only bounded, expiring memory.
use crate::core::Shared;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use vw_platform::sync::LockRecover;

const PREFIX: &str = "vw-output:";
const MAX_BYTES: usize = 64 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(300);

pub(super) fn is_continuation(request: &Value) -> bool {
    request["args"]["cursor"]
        .as_str()
        .is_some_and(|cursor| cursor.starts_with(PREFIX))
}

struct Entry {
    id: String,
    chat: String,
    request: Value,
    created: Instant,
    encoded: String,
    header: Value,
    is_error: Value,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: VecDeque<Entry>,
}

impl Cache {
    pub(super) fn clear_chat(&mut self, chat: &str) {
        self.entries.retain(|entry| entry.chat != chat);
    }

    fn expire(&mut self) {
        self.entries.retain(|entry| entry.created.elapsed() < TTL);
    }
}

/// New observations need lossless paging. Legacy offset receipts keep their established guard behavior.
pub(super) fn observation(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.contains_key("readId")
                || map.get("summary") == Some(&Value::Bool(true))
                || map.contains_key("continuation")
                || map.contains_key("changes")
                || map.contains_key("matcher")
                || map.values().any(observation)
        }
        Value::Array(rows) => rows.iter().any(observation),
        _ => false,
    }
}

/// An app-produced inspect receipt, either directly or as a batch step.
pub(super) fn inspection(value: &Value) -> bool {
    let body = value.get("structuredContent").unwrap_or(value);
    let is_inspection = |v: &Value| v["action"] == "tabs.inspect_other" && v["results"].is_array();
    is_inspection(body)
        || body["steps"]
            .as_array()
            .is_some_and(|steps| steps.iter().any(|step| is_inspection(&step["result"])))
}

pub(super) fn for_model(
    shared: &Shared,
    chat: &str,
    request: &Value,
    answer: super::owner::Answer,
    tool: &str,
    clamped: bool,
) -> Result<Value, String> {
    if tool == "chrome_execute"
        && let super::owner::Answer::Helper(result) = &answer
    {
        super::action_tracking::record(shared, chat, request, result);
    }
    let bound_profile = super::receipt::profile(shared, tool, request);
    let bound_action = (tool == "chrome_execute")
        .then(|| request["action"].as_str())
        .flatten();
    let own_cancel_pending = tool == "chrome_session"
        && request["action"] == "open"
        && super::profile_bindings::own_cancel_pending(
            &shared.chrome_control,
            chat,
            request["profileId"].as_str(),
            answer.value(),
        );
    let mut result = super::content::for_model_with_context(
        answer,
        super::content::ReceiptContext {
            profile: bound_profile.as_deref(),
            action: bound_action,
            own_cancel_pending,
        },
    );
    super::receipt::stamp(shared, tool, request, &mut result);
    if tool == "chrome_execute" {
        super::approval::observe(shared, chat, request, &result);
    }
    if tool == "chrome_execute"
        && super::output_file::requested(request)
        && result["structuredContent"]["status"] == "completed"
        && result["isError"] != true
        && result["structuredContent"]["error"].is_null()
    {
        return Ok(save(shared, chat, request, &result["structuredContent"]));
    }
    if tool != "chrome_execute" || !observation(&result) {
        return Ok(super::output::finish(result, tool, clamped));
    }
    super::output_receipt::compact(&mut result);
    if clamped {
        result["structuredContent"]["requestLimit"] = json!(format!(
            "page.read maxChars/maxBytes capped at {} by the app. Use the returned continuation for remaining content.",
            super::output::READ_LIMIT
        ));
        super::output::sync_text(&mut result);
    }
    bound(shared, chat, request, &mut result)?;
    Ok(json!({"vwMcpResult":result}))
}

/// Save the exact marked body before any extra app trimming, including a combined batch's whole body.
pub(super) fn bound(
    shared: &Shared,
    chat: &str,
    request: &Value,
    result: &mut Value,
) -> Result<(), String> {
    let body = &result["structuredContent"];
    let limit = super::output::limit(body);
    if super::output::fits(body, limit) {
        return Ok(());
    }
    // Check the complete value: filtering serialized fragments can miss context or invalidate offsets/JSON.
    let mut filtered = body.clone();
    super::agent_output::filter_complete(&mut filtered, "chrome_execute")?;
    if filtered != *body {
        return Err("Result withheld: a frozen receipt would change under the built-in key-like text filter. Narrow the read with find, ref or frameId; do not replay writes.".into());
    }
    let encoded = body.to_string();
    let mut random = [0u8; 16];
    if encoded.len() > MAX_BYTES || getrandom::fill(&mut random).is_err() {
        // No incomplete field can masquerade as a complete value if the cache cannot retain it.
        let mut header = super::output_fragment::header(body, limit);
        header["untrustedPageContent"] = json!({"omitted":true});
        header["outputLimit"] = json!(
            "Receipt exceeds the app buffer capacity. Content is unavailable; narrow a read. Do not replay writes."
        );
        result["structuredContent"] = header;
        super::output::sync_text(result);
        return Ok(());
    }
    let id = format!("{:032x}", u128::from_be_bytes(random));
    let request = request.clone();
    let entry = Entry {
        id,
        chat: chat.to_owned(),
        request,
        created: Instant::now(),
        encoded,
        header: super::output_fragment::header(body, limit),
        is_error: result.get("isError").cloned().unwrap_or(json!(false)),
    };
    result["structuredContent"] = page(&entry, 0);
    let mut cache = shared.chrome_control.output_cache.lock_or_recover();
    cache.expire();
    while cache.entries.len() >= 64
        || cache.entries.iter().map(|e| e.encoded.len()).sum::<usize>() + entry.encoded.len()
            > MAX_BYTES
    {
        cache.entries.pop_front();
    }
    cache.entries.push_back(entry);
    super::output::sync_text(result);
    Ok(())
}

pub(super) fn resume(
    shared: &Shared,
    chat: &str,
    request: &Value,
) -> Option<Result<Value, String>> {
    let cursor = request["args"]["cursor"].as_str()?;
    let suffix = cursor.strip_prefix(PREFIX)?;
    Some((|| {
        let invalid = "Frozen app receipt expired or does not belong to this chat. Make a fresh read; do not replay writes.";
        if request["action"] != "page.read"
            || request["args"]
                .as_object()
                .is_none_or(|args| args.keys().any(|key| key != "cursor"))
        {
            return Err("App continuation takes page.read with only its cursor. Use the returned action and args verbatim.".into());
        }
        let (id, offset) = suffix.rsplit_once(':').ok_or(invalid)?;
        let offset: usize = offset.parse().map_err(|_| invalid)?;
        let mut cache = shared.chrome_control.output_cache.lock_or_recover();
        cache.expire();
        let entry = cache
            .entries
            .iter()
            .find(|entry| {
                entry.id == id
                    && entry.chat == chat
                    && entry.request["sessionId"] == request["sessionId"]
            })
            .ok_or(invalid)?;
        // Reading a cached write result never executes it, but a mode reduction still revokes access.
        if let Some(steps) = entry.request["steps"].as_array() {
            for step in steps {
                super::check::authorize(shared, chat, "chrome_execute", step)?;
            }
        } else {
            super::check::authorize(shared, chat, "chrome_execute", &entry.request)?;
        }
        if offset >= entry.encoded.len() || !entry.encoded.is_char_boundary(offset) {
            return Err(invalid.into());
        }
        if super::output_file::requested(request) {
            if entry.request["action"] != "page.read" {
                return Err("Not saved: this buffer belongs to another action; omit saveTo to read its receipt inline. Only page.read results support export.".into());
            }
            if entry.is_error == true {
                return Err(
                    "Not saved: this read failed; omit saveTo to read its diagnostic inline."
                        .into(),
                );
            }
            let original: Value = serde_json::from_str(&entry.encoded).map_err(|_| invalid)?;
            drop(cache);
            return super::output_file::save(shared, chat, request, &original);
        }
        let mut result = json!({"isError":entry.is_error,"structuredContent":page(entry, offset)});
        super::output::sync_text(&mut result);
        Ok(json!({"vwMcpResult":result}))
    })())
}

/// The references of a browser answer (`vwMcpResult`) for [`crate::browser_ref_origins`]: those of the whole frozen read
/// when the answer is a page of one (its continuation names the entry; a frozen page carries the read's JSON as text,
/// where no `ref` field is visible), else the `ref` fields the answer shows.
pub(super) fn read_refs(
    shared: &Shared,
    chat: &str,
    answer: &Value,
) -> std::collections::BTreeSet<String> {
    let frozen = answer["structuredContent"]["continuation"]["args"]["cursor"]
        .as_str()
        .and_then(|cursor| cursor.strip_prefix(PREFIX))
        .and_then(|suffix| suffix.rsplit_once(':'))
        .and_then(|(id, _)| {
            let cache = shared.chrome_control.output_cache.lock_or_recover();
            let entry = cache
                .entries
                .iter()
                .find(|entry| entry.id == id && entry.chat == chat)?;
            serde_json::from_str::<Value>(&entry.encoded).ok()
        });
    crate::browser_ref_origins::refs_in(frozen.as_ref().unwrap_or(answer))
}

fn save(shared: &Shared, chat: &str, request: &Value, body: &Value) -> Value {
    super::output_file::save(shared, chat, request, body).unwrap_or_else(
        |reason| json!({"vwMcpResult":super::owner::failure(&reason, "SAVE_FAILED")}),
    )
}

fn page(entry: &Entry, offset: usize) -> Value {
    super::output_fragment::page(&entry.header, &entry.encoded, offset, |next| {
        json!({"action":"page.read","args":{"cursor":format!("{PREFIX}{}:{next}", entry.id)},
            "reason":"Additional saved browser output; finish it before following the preserved continuation."})
    })
}

#[cfg(test)]
#[path = "output_cache_tests.rs"]
mod tests;
