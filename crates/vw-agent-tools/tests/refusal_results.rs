//! A refusal the core reports as plain text reaches the model as a failed MCP result whose only content is that
//! one sentence (pinned Vibe joins error text blocks without a separator and shows them to the person). Replies
//! with a structured body, a person's No and partial results stay ordinary results.
//! Exercises the shared stdio adapter with fake core replies; no browser or model is needed.
use serde_json::{Value, json};
use vw_agent_tools::{mcp, wire};

fn call(tool: &str, outcome: Result<Value, String>) -> Value {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":tool,"arguments":{}}});
    let mut output = Vec::new();
    let Ok(()) = mcp::serve(
        std::io::Cursor::new(format!("{request}\n")),
        &mut output,
        move |_: &str, _: Value| outcome.clone(),
    ) else {
        panic!("fixture MCP server could not write its reply");
    };
    let Ok(reply) = serde_json::from_slice::<Value>(&output) else {
        panic!("fixture MCP reply is not JSON");
    };
    reply["result"].clone()
}

fn only_text(reply: &Value) -> Option<&str> {
    match reply["content"].as_array()?.as_slice() {
        [block] if block["type"] == "text" => block["text"].as_str(),
        _ => None,
    }
}

/// Covers the shared reply code for every tool name; each tool's own refusal path is exercised by the tool's
/// tests and, through the pinned Vibe, by the product's integration tests (rule, folder guard, unknown outcome).
#[test]
fn every_own_tool_name_goes_through_the_reply_code_that_fails_a_core_refusal() {
    let mut failures = Vec::new();
    for tool in wire::tools::SESSION_TOOLS {
        let reason = "Not run: this call is not allowed here. Ask the user before trying again.";
        let reply = call(tool, Err(reason.into()));
        if reply["isError"] != true || only_text(&reply) != Some(reason) {
            failures.push(format!("{tool}: {reply}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Explicit starts are retained; an unclassified error gets a neutral prefix without asserting it never ran.
#[test]
fn a_refusal_keeps_its_recognisable_start_and_is_one_failed_block() {
    let mut failures = Vec::new();
    for (tool, reason, shown) in [
        (
            "rename_chat",
            "Not renamed: the title looks like a secret.",
            "Error: Not renamed: the title looks like a secret.",
        ),
        (
            "addon_suggest",
            "Not shown: it is already connected. Use the connected browser tools.",
            "Error: Not shown: it is already connected. Use the connected browser tools.",
        ),
        (
            "search",
            "Invalid search arguments",
            "Error: Invalid search arguments",
        ),
        (
            "session_status",
            "Not run: this tool call belongs to a stopped turn.",
            "Not run: this tool call belongs to a stopped turn.",
        ),
        (
            "browser_act",
            "Not done: no page is open.",
            "Not done: no page is open.",
        ),
        (
            "chrome_execute",
            "Result withheld: the page contains protected fields. Ask the user to inspect it.",
            "Result withheld: the page contains protected fields. Ask the user to inspect it.",
        ),
        (
            "browser_act",
            "Stopped or failed after native input was sent. Inspect the page before trying again.",
            "Stopped or failed after native input was sent. Inspect the page before trying again.",
        ),
        (
            "push",
            "Outcome unknown: the reply was lost. Check the saved result before trying again.",
            "Outcome unknown: the reply was lost. Check the saved result before trying again.",
        ),
    ] {
        let reply = call(tool, Err(reason.into()));
        if reply["isError"] != true || only_text(&reply) != Some(shown) {
            failures.push(format!("{tool}: {reply}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A reply with a structured body is an ordinary result: the window's renderers and the model's script read its
/// fields (`ok`, `status`, `error`, receipts), a person's No is found in `_meta`, and nothing is added to it.
#[test]
fn replies_with_a_structured_body_and_a_persons_no_stay_ordinary_results() {
    for value in [
        json!({"vwMcpResult":{"isError":false,"content":[{"type":"text","text":"Not run: the user declined this. Nothing was done."}],"_meta":{"vwAskOutcome":{"type":"refused","by":"person"}}}}),
        json!({"vwMcpResult":{"isError":false,"content":[{"type":"text","text":"Not run: the browser is unavailable. Ask the user to open it."}],"structuredContent":{"error":{"code":"UNAVAILABLE","message":"Not run: the browser is unavailable. Ask the user to open it."}}}}),
        json!({"vwMcpResult":{"isError":false,"content":[],"structuredContent":{"status":"refused","untrustedPageContent":{"data":{"text":"page words"}}}}}),
        json!({"status":"stopped","steps":[{"step":1,"error":"Not run: refused"}]}),
        json!({"ok":false,"failedAt":"name","error":"Field refused","nextStep":"Read the form before continuing."}),
        json!({"page":"index.html","clean":false,"error":"The page layout could not be checked.","issues":[]}),
    ] {
        let meta = value.pointer("/vwMcpResult/_meta").cloned();
        let structured = value.pointer("/vwMcpResult/structuredContent").cloned();
        let blocks = value
            .pointer("/vwMcpResult/content")
            .and_then(Value::as_array)
            .map(Vec::len);
        let reply = call("browser_act", Ok(value));
        assert_eq!(reply["isError"], false, "{reply}");
        if let Some(meta) = meta {
            assert_eq!(reply["_meta"], meta);
        }
        if let Some(structured) = structured {
            assert_eq!(reply["structuredContent"], structured);
        }
        if let Some(blocks) = blocks {
            assert_eq!(reply["content"].as_array().map(Vec::len), Some(blocks));
        }
    }
}

#[test]
fn successful_content_that_mentions_refusal_stays_successful() {
    for value in [
        json!({"text":"Not run: this is a quotation from a document."}),
        json!({"status":"completed","untrustedPageContent":{"status":"refused","error":"page words"}}),
        json!({"title":"Not renamed: a title"}),
        json!({"ok":false,"pending":true,"Outcome":"Waiting for the user to bring the window forward."}),
    ] {
        let reply = call("browser_read", Ok(value.clone()));
        assert_eq!(reply["isError"], false, "{reply}");
        assert_eq!(reply["structuredContent"], value);
    }
    let partial =
        json!({"ok":true,"status":"partial","skipped":[{"step":"media","reason":"unavailable"}]});
    let reply = call("browser_capture", Ok(partial.clone()));
    assert_eq!(reply["isError"], false);
    assert_eq!(reply["structuredContent"], partial);
    let reply = call(
        "chrome_session",
        Ok(json!({"vwMcpResult":{
            "isError":false,"content":[],"structuredContent":{"state":"stopped"}
        }})),
    );
    assert_eq!(
        reply["isError"], false,
        "stopped browser state is a successful status read"
    );
}

#[test]
fn an_unclassified_failure_does_not_claim_that_nothing_ran() {
    let reason = "The result could not be checked after a change.";
    let reply = call("browser_act", Err(reason.into()));
    assert_eq!(reply["isError"], true, "{reply}");
    assert_eq!(
        only_text(&reply),
        Some("Error: The result could not be checked after a change.")
    );
}

#[test]
fn a_missing_browser_helper_is_a_failure_without_forwarding() {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"chrome_execute","arguments":{}}});
    let mut output = Vec::new();
    mcp::serve_with_package(
        std::io::Cursor::new(format!("{request}\n")),
        &mut output,
        |_: &str, _: Value| panic!("unavailable helper cannot be called"),
        false,
        false,
    )
    .unwrap();
    let reply = serde_json::from_slice::<Value>(&output).unwrap();
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(
        only_text(&reply["result"]),
        Some(format!("Not run: {}", wire::CHROME_UNAVAILABLE).as_str()),
        "{reply}"
    );
}

/// Nothing is decided from wording. Only the core's own marker (`_meta.vwAskOutcome`) makes a person's No a value
/// (`replies_with_a_structured_body_and_a_persons_no_stay_ordinary_results`). Every plain error is a failed result,
/// also one that reads exactly like a No or a Stop: a file name, a path argument, a page text or a server text can
/// carry such words, and a person's Stop ends a script that does not catch it.
#[test]
fn a_plain_error_that_reads_like_a_persons_no_or_stop_stays_failed() {
    let mut failures = Vec::new();
    for reason in [
        // The real No and Stop sentences, as plain text.
        "Not run: the user declined this. Nothing was done, so report it as not done, never as done. Explain why it is needed for the user's delegated task.",
        "Not run: the user declined this command, which may stop a process that is not this chat's. Nothing was done, so report it as not done.",
        "Not run: the user pressed Stop in Chrome. Do not use the browser again in this turn; tell them what you were doing and wait for their answer.",
        "Not run: the user pressed Stop in Vibe Work's browser. Do not use the browser again in this turn; tell them what you were doing and wait for their answer.",
        // A file name in the chat folder, the way the document reader words its refusal.
        "the user declined this.bin is not a document Vibe Work can read.",
        // A path argument that begins like a Stop sentence.
        "the user pressed Stop in Chrome.txt is not a file",
        // A page's or a server's text that is exactly a Stop or a No.
        "Not run: the user pressed Stop in Vibe Work's browser. Do not use the browser again in this turn.",
        "Not run: the user declined this.",
    ] {
        let reply = call("browser_act", Err(reason.into()));
        if reply["isError"] != true || only_text(&reply).is_none() {
            failures.push(format!("{reason}: {reply}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
