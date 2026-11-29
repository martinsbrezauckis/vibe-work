//! Cache Core's copy decision for the current hook call.
//! Depends on the authenticated hook endpoint; called by the folder guard.

use std::cell::RefCell;
use std::path::Path;

use serde_json::{Value, json};

use crate::folders::diagnostics::Failure;
use crate::wire::{self, tools};

use super::{Answers, COPY_TIMEOUT, read_endpoint};

pub(super) fn check(
    payload: &Value,
    endpoint_file: &Path,
    asked: &RefCell<Answers>,
    copy: &Path,
    own: bool,
) -> Result<(), String> {
    if let Some((_, answer)) = asked.borrow().iter().find(|(c, _)| c == copy) {
        return answer.clone();
    }
    let args = json!({
        "sessionId": payload.get("session_id").and_then(Value::as_str).unwrap_or(""),
        "parentSessionId": payload.get("parent_session_id").and_then(Value::as_str),
        "copy": copy.to_string_lossy(),
        "own": own,
    });
    let answer = match read_endpoint(endpoint_file).and_then(|file| {
        wire::call(
            &file.endpoint,
            &file.credential,
            tools::COPY_CHECK,
            args,
            COPY_TIMEOUT,
        )
    }) {
        Ok(value) if value.get("decision").and_then(Value::as_str) == Some("allow") => Ok(()),
        Ok(value) => Err(value
            .get("reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.is_empty())
            .map_or_else(
                || Failure::CopyAnswer.report("copy check reply has no refusal reason"),
                str::to_owned,
            )),
        Err(problem) => Err(Failure::CopyUnavailable.report(problem)),
    };
    asked
        .borrow_mut()
        .push((copy.to_path_buf(), answer.clone()));
    answer
}
