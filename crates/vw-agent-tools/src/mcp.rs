//! The stdio MCP server Vibe starts per session (`agentConfig.mcpServers`, name `vw`): newline-delimited
//! JSON-RPC 2.0 on stdin/stdout (the MCP stdio transport).
//!
//! `initialize`, `ping` and `tools/list` are answered here, without the core (Vibe discovers tools eagerly,
//! including when the agent has automatic approval). `tools/call` is forwarded to the core with the session's
//! credential ([`crate::wire::call`]); the
//! core's JSON comes back as one text block plus `structuredContent` (a screenshot's image, under
//! [`crate::wire::IMAGE_KEY`], as an MCP image block first). A plain error is a failed MCP result (`isError`)
//! whose ONLY content is the reason. Known pre-dispatch refusals retain "Not run:"; other errors do not imply
//! that nothing happened. The text is the whole reply: pinned Vibe joins
//! the text blocks of an error without a separator and shows the joined text to the person in the step's red
//! alert, so the sentence must say by itself what happened and what to do, and nothing is appended to it. A reply
//! the core builds as a structured body (a form's `ok:false`, a stopped batch, a Chrome `structuredContent.error`),
//! a person's No (`_meta.vwAskOutcome`) and a partial result stay ordinary results: the window's own renderers and
//! the model's script read their fields. Nothing is classified by its wording: only the core's own marker
//! (`_meta.vwAskOutcome`) makes a person's No a value, so every other plain error, one that mentions a No or a Stop
//! too, is a failed result and ends a script that does not catch it. The loop ends on stdin EOF: when
//! `vibe-app-server` goes away its pipe closes, so this process never outlives its harness (it runs in its
//! own session, outside the server's process group, `_mcp_transport.py` / MCP SDK `start_new_session`).
//!
//! Depends on: `wire`, `serde_json`. Called by: `main.rs` (`vw-agent-tools mcp`), tests (in-memory streams).
//! Invariants:
//! - One request at a time (Vibe's pool sends them one by one, `_mcp_pool.py:79-97`).
//! - Never panics on input; malformed lines get a JSON-RPC parse error (or are ignored if they carry no id).

use std::io::{BufRead, Write};

use serde_json::{Value, json};

use crate::wire::{self, tools};

/// MCP protocol versions this server speaks; the client's choice is echoed when listed, else the newest.
const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// Forwards one tool call to the core: `(tool, arguments) -> core JSON or a plain-text reason`.
pub trait Forward {
    /// Calls `tool` with `args` on behalf of this session.
    ///
    /// # Errors
    /// The core's refusal or a transport problem, as plain text.
    fn call(&mut self, tool: &str, args: Value) -> Result<Value, String>;
}

impl<F: FnMut(&str, Value) -> Result<Value, String>> Forward for F {
    fn call(&mut self, tool: &str, args: Value) -> Result<Value, String> {
        self(tool, args)
    }
}

/// The tool list (names, descriptions the model reads through `search_tool_functions`, input schemas).
#[must_use]
pub fn tool_list() -> Value {
    crate::specs::tool_list(true)
}

fn reply(id: &Value, result: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tool_result(outcome: Result<Value, String>) -> Value {
    match outcome {
        Ok(Value::Object(mut map)) if map.contains_key("vwMcpResult") => {
            map.remove("vwMcpResult").unwrap_or(Value::Null)
        }
        Ok(Value::Object(mut map)) if map.contains_key(wire::IMAGE_KEY) => {
            // A screenshot: the image as an MCP image block, the rest of the answer as text.
            let image = map.remove(wire::IMAGE_KEY).unwrap_or(Value::Null);
            let rest = Value::Object(map);
            let text = serde_json::to_string(&rest).unwrap_or_else(|_| "{}".to_owned());
            json!({
                "content": [
                    {
                        "type": "image",
                        "data": image.get("data").cloned().unwrap_or(Value::Null),
                        "mimeType": image.get("mimeType").cloned().unwrap_or_else(|| json!("image/png")),
                    },
                    {"type": "text", "text": text},
                ],
                "structuredContent": rest,
                "isError": false,
            })
        }
        Ok(Value::String(text)) => json!({"content":[{"type":"text","text":text}],"isError":false}),
        Ok(value) => {
            let text = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_owned());
            let mut result = json!({"content": [{"type": "text", "text": text}], "isError": false});
            if value.is_object() {
                result["structuredContent"] = value;
            }
            result
        }
        // Do not infer that an unclassified error happened before dispatch. Keep explicit producer wording;
        // otherwise use a neutral prefix. The reason is the whole reply: see the module note.
        Err(reason) => {
            let text = if wire::keeps_its_start(&reason) {
                reason
            } else {
                format!("Error: {reason}")
            };
            json!({"content": [{"type": "text", "text": text}], "isError": true})
        }
    }
}

/// Answers one parsed message; `None` for notifications.
fn handle(
    message: &Value,
    forward: &mut impl Forward,
    chrome: bool,
    package: bool,
) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = asked
                .filter(|v| VERSIONS.contains(v))
                .unwrap_or(VERSIONS[0]);
            reply(
                &id,
                &json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "vibe-work", "version": crate::version()},
                }),
            )
        }
        "ping" => reply(&id, &json!({})),
        "tools/list" => {
            let mut list = crate::specs::tool_list(package)
                .as_array()
                .cloned()
                .unwrap_or_default();
            if package && chrome {
                // The launch line fixes this catalog (and Vibe caches it across chats). It is compiled into
                // this binary, so discovery must not wait for the core's tool-call queue or its reply budget.
                // Advertising a schema grants nothing: tools/call still forwards with the session credential.
                let catalog = crate::specs::with_receipts(json!(crate::chrome_tool_list()));
                list.extend(catalog.as_array().cloned().unwrap_or_default());
            }
            reply(&id, &json!({"tools":list}))
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if let Err(reason) = crate::video::check_tool(name) {
                return Some(reply(&id, &tool_result(Err(format!("Not run: {reason}")))));
            }
            if !package && tools::is_chrome(name) {
                return Some(reply(
                    &id,
                    &tool_result(Err(format!("Not run: {}", wire::CHROME_UNAVAILABLE))),
                ));
            }
            if !tools::SESSION_TOOLS.contains(&name) {
                return Some(error(&id, -32602, "unknown tool"));
            }
            if params
                .get("arguments")
                .is_some_and(|args| !args.is_object())
            {
                return Some(error(&id, -32602, "tool arguments must be an object"));
            }
            if let Some(args) = params.get("arguments")
                && let Err(reason) = crate::browser_input::validate(name, args)
                    .and_then(|()| unlisted_chrome_field(name, args))
            {
                return Some(error(&id, -32602, &reason));
            }
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            reply(&id, &tool_result(forward.call(name, args)))
        }
        _ => error(&id, -32601, "method not found"),
    })
}

/// Browser session, execute and status calls carry only the fields their published (closed) schema lists, so an
/// unlisted option never reaches the core or the browser helper.
fn unlisted_chrome_field(name: &str, args: &Value) -> Result<(), String> {
    if !tools::is_chrome(name) {
        return Ok(());
    }
    let catalog = crate::specs::with_receipts(json!(crate::chrome_tool_list()));
    let Some(schema) = catalog
        .as_array()
        .and_then(|list| list.iter().find(|tool| tool["name"] == name))
    else {
        return Ok(());
    };
    let listed = &schema["inputSchema"]["properties"];
    match args
        .as_object()
        .and_then(|args| args.keys().find(|key| listed.get(key.as_str()).is_none()))
    {
        Some(key) => Err(format!(
            "{name} does not take `{key}`; use only the fields its schema lists."
        )),
        None => Ok(()),
    }
}

/// Runs the server until `input` ends. Returns when stdin closes (or stdout breaks).
///
/// # Errors
/// The I/O error that ended the loop early (a closed stdout); stdin EOF is a normal `Ok(())`.
pub fn serve(
    input: impl BufRead,
    output: impl Write,
    forward: impl Forward,
) -> std::io::Result<()> {
    serve_with_chrome(input, output, forward, false)
}

/// Runs the server with the Chrome discovery state supplied at launch. Listing tools never calls the core;
/// advertising Chrome grants no permission, and every call still forwards with the session credential.
///
/// # Errors
/// The I/O error that ended the loop early; stdin EOF is a normal `Ok(())`.
pub fn serve_with_chrome(
    input: impl BufRead,
    output: impl Write,
    forward: impl Forward,
    chrome: bool,
) -> std::io::Result<()> {
    serve_with_package(input, output, forward, chrome, true)
}

/// Runs with the package presence supplied by the core, independently of chat consent.
///
/// # Errors
/// Returns the output I/O error, if any.
pub fn serve_with_package(
    input: impl BufRead,
    mut output: impl Write,
    mut forward: impl Forward,
    chrome: bool,
    package: bool,
) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(message) => {
                #[cfg(feature = "video")]
                if let Some(progress) = crate::video::progress(&message) {
                    serde_json::to_writer(&mut output, &progress)?;
                    output.write_all(b"\n")?;
                    output.flush()?;
                }
                handle(&message, &mut forward, chrome, package)
            }
            Err(_) => Some(error(&Value::Null, -32700, "parse error")),
        };
        if let Some(answer) = answer {
            let mut text = serde_json::to_vec(&answer).unwrap_or_default();
            text.push(b'\n');
            output.write_all(&text)?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_withheld_script_result_is_not_reported_as_not_run() {
        let text =
            "Result withheld: this page script reached a card number, PIN or password field.";
        let answer = super::tool_result(Err(text.to_owned()));
        assert_eq!(answer["content"][0]["text"], text);
        let other = super::tool_result(Err("port busy".to_owned()));
        assert_eq!(other["content"][0]["text"], "Error: port busy");
    }
}
