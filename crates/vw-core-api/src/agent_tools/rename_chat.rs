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
    let punctuation = |c: char| !c.is_alphanumeric() && c != '-' && c != '_';
    let words: Vec<&str> = title.split_whitespace().collect();
    words.iter().enumerate().any(|(index, raw_word)| {
        let unwrapped = raw_word.trim_start_matches(punctuation);
        let word = unwrapped.trim_end_matches(punctuation);
        let before = &words[..index];
        let after = &words[index + 1..];
        let name = match before {
            [before @ .., name, "=" | ":"] => Some((before, *name)),
            [before @ .., name] => name.strip_suffix(':').map(|name| (before, name)),
            [] => None,
        };
        let named_secret = |before: &[&str], name: &str, word: &str, first_value: &str| {
            let name = if name.eq_ignore_ascii_case("key")
                && before
                    .last()
                    .is_some_and(|word| word.eq_ignore_ascii_case("api"))
            {
                "api_key"
            } else {
                name
            };
            // The single-word check also catches values whose entropy is obscured by trailing words.
            crate::command_secret::looks_like_secret(Some(name), word)
                || crate::command_secret::looks_like_secret(
                    Some(name),
                    &std::iter::once(first_value)
                        .filter(|value| !value.is_empty())
                        .chain(after.iter().copied())
                        .collect::<Vec<_>>()
                        .join(" "),
                )
        };
        crate::command_secret::looks_like_secret(None, word)
            || unwrapped
                .split_once(['=', ':'])
                .is_some_and(|(name, value)| {
                    named_secret(before, name, value.trim_end_matches(punctuation), value)
                })
            || name.is_some_and(|(before, name)| named_secret(before, name, word, raw_word))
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

#[cfg(test)]
mod tests {
    use super::secret_looking;

    #[test]
    fn spaced_named_secrets_are_recognized() {
        let cases = [
            "password = hunter2secret",
            "token = abcdefgh12345678",
            "password : hunter2secret",
            "api key: abcdefgh12345678",
            "API KEY = abcdefgh12345678",
            "password = 12345678",
        ];
        let missed: Vec<_> = cases
            .into_iter()
            .enumerate()
            .filter_map(|(index, title)| (!secret_looking(title)).then_some(index))
            .collect();
        assert!(
            missed.is_empty(),
            "secret title fixture indices missed: {missed:?}"
        );
    }

    #[test]
    fn multiword_named_secrets_are_recognized() {
        let cases = [
            "password = hunter2 secret123",
            "Password: hunter2 secret123",
            "token = abc def ghi jkl",
            "API KEY = abcd efgh",
            "password= abcd efgh",
            "password=abcd efgh",
            "api key:abcd efgh",
            "password : abcd\t efgh",
        ];
        let missed: Vec<_> = cases
            .into_iter()
            .enumerate()
            .filter_map(|(index, title)| (!secret_looking(title)).then_some(index))
            .collect();
        assert!(
            missed.is_empty(),
            "multiword secret title fixture indices missed: {missed:?}"
        );
    }

    #[test]
    fn ordinary_titles_and_short_named_values_are_allowed() {
        for title in [
            "Fix login page = done",
            "Password reset flow",
            "Notes: meeting",
            "Notes: meeting tomorrow",
            "Release check",
            "Meeting 10:30 notes",
            "password = short",
            "password = hunter2",
            "api key: guide",
            "API key rotation",
            "password =",
            "",
        ] {
            assert!(!secret_looking(title), "{title}");
        }
    }
}
