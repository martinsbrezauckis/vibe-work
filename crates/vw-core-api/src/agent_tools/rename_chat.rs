//! The agent may rename only the chat bound to its MCP credential. Uses the person's `session/rename` path, then
//! reads the session so the store, chat list and window receive the server's guarded title. Called by the session
//! tool dispatcher.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::core::Shared;
use crate::{Core, Origin};

const TITLE_MAX: usize = 200;

fn secret_looking(title: &str) -> bool {
    if crate::command_secret::looks_like_secret(None, title) {
        return true;
    }
    let words: Vec<&str> = title.split_whitespace().collect();
    words.iter().enumerate().any(|(index, word)| {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
        crate::command_secret::looks_like_secret(None, word)
            || word.split_once(['=', ':']).is_some_and(|(name, value)| {
                crate::command_secret::looks_like_secret(Some(name), value)
            })
            || index > 0
                && words[index - 1].ends_with(':')
                && crate::command_secret::looks_like_secret(Some(words[index - 1]), word)
    })
}

pub(super) async fn call(
    shared: &Arc<Shared>,
    session: &str,
    args: &Value,
) -> Result<Value, String> {
    if shared.store.view(session).is_none() {
        return Err("Not renamed: this chat is not open in Vibe Work right now.".to_owned());
    }
    let Some(title) = args
        .as_object()
        .filter(|args| args.len() == 1)
        .and_then(|args| args.get("title"))
        .and_then(Value::as_str)
    else {
        return Err("Not renamed: give only this chat's title.".to_owned());
    };
    let title = title.trim();
    if title.is_empty() {
        return Err("Not renamed: enter a chat title.".to_owned());
    }
    if title.encode_utf16().count() > TITLE_MAX {
        return Err("Not renamed: title is too long (200 characters maximum).".to_owned());
    }
    if shared.titles.contains(title) || secret_looking(title) {
        return Err("Not renamed: the title looks like a secret.".to_owned());
    }
    let core = Core {
        shared: shared.clone(),
    };
    let reply = core
        .forward(Origin::Ui, "session/rename", json!({"sessionId":session,"title":title}), None)
        .await
        .map_err(|error| {
            if error.code == crate::error::ErrorCode::Timeout {
                "Outcome unknown: Vibe did not answer the rename; check this chat's title before trying again.".to_owned()
            } else {
                format!("Not renamed: {}", error.message)
            }
        })?;
    let title = reply.result.get("title").and_then(Value::as_str).ok_or(
        "Outcome unknown: Vibe did not return a title; check this chat before trying again.",
    )?;
    let refreshed = core
        .forward(Origin::Ui, "session/read", json!({"sessionId":session}), None)
        .await
        .map_err(|error| format!("Outcome unknown: the chat was renamed but its updated title could not be read ({}). Check this chat before trying again.", error.message))?;
    let current = refreshed
        .result
        .pointer("/state/session/title")
        .and_then(Value::as_str)
        .unwrap_or(title);
    Ok(json!({"title":current}))
}
