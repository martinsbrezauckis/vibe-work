//! The core's loopback listener for the `vw-agent-tools` binary: one request line per connection,
//! authenticated by credential, answered by `tools` (session credential) or hook checks (hook credential).
//!
//! Depends on: vw-agent-tools (`wire`, `credential`), tokio, `tools`, `killcheck`, `core::Shared`. Called by:
//! `core` (spawned at start, aborted at shutdown through `AgentTools::shutdown`).
//! Invariants:
//! - Bounded: one line of at most `wire::MAX_PROPOSAL_LINE` bytes, read within 10 s; at most 32 connections at once.
//! - Authentication before anything else; an unknown, revoked or pending credential gets one fixed refusal
//!   for every tool (it never learns whether a tool exists).
//! - A session credential only ever acts on its own session; the hook credential only on its named checks.
//! - Every call is logged (tool, session, outcome), never the credential or the arguments.
//! - Every answer passes `vw_secrets::scrub`: a registered stored secret never reaches the agent.

use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::browser_receipt_projection::Ticket;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, tcp::OwnedWriteHalf};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use vw_agent_tools::credential::Holder;
use vw_agent_tools::wire::{self, Answer, Request, tools as names};

use crate::core::Shared;

#[path = "browser_tab_tools_filter.rs"]
mod browser_tab_tools_filter;

const REFUSED: &str = "refused: unknown or expired Vibe Work credential";
// Leave time for the 50 s sidecar deadline and Vibe's 60 s MCP deadline to receive the refusal.
const BROWSER_CALL_TIMEOUT: Duration = Duration::from_secs(40);
const MCP_VAULT_BRIDGE: &str = "mcp_vault_bridge";

/// Starts the accept loop on the tools' listener. `None` when the listener was already taken.
pub(crate) fn spawn_server(shared: &Arc<Shared>) -> Option<JoinHandle<()>> {
    let tools = shared.agent_tools.as_ref()?;
    let listener = tools.take_listener()?;
    if let Err(error) = listener.set_nonblocking(true) {
        warn!(%error, "agent tools listener could not be made non-blocking");
        return None;
    }
    let listener = match TcpListener::from_std(listener) {
        Ok(listener) => listener,
        Err(error) => {
            warn!(%error, "agent tools listener could not be registered");
            return None;
        }
    };
    let weak = Arc::downgrade(shared);
    Some(tokio::spawn(accept_loop(listener, weak)))
}

async fn accept_loop(listener: TcpListener, shared: Weak<Shared>) {
    let limit = Arc::new(Semaphore::new(32));
    loop {
        let Ok((stream, peer)) = listener.accept().await else {
            // Out of descriptors or a transient error: back off instead of spinning.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            drop(stream);
            continue;
        };
        let shared = shared.clone();
        tokio::spawn(async move {
            let _permit = permit;
            serve_one(stream, shared).await;
        });
    }
}

async fn serve_one(stream: TcpStream, shared: Weak<Shared>) {
    let (read, write) = stream.into_split();
    let limit = u64::try_from(wire::MAX_PROPOSAL_LINE + 1).unwrap_or(u64::MAX);
    let mut reader = BufReader::new(read);
    let mut line = String::new();
    let read = tokio::time::timeout(Duration::from_secs(10), async {
        let mut bounded = (&mut reader).take(limit);
        bounded.read_line(&mut line).await
    })
    .await;
    if let Ok(Ok(n)) = read
        && n > 0
        && n <= wire::MAX_LINE
        && line.ends_with('\n')
        && let Ok(request) = serde_json::from_str::<Request>(&line)
        && request.tool == MCP_VAULT_BRIDGE
    {
        super::mcp_vault_server::serve(reader, write, shared, request).await;
        return;
    }
    let mut browser_ticket = None;
    let (answer, filter_page_answer, connected_tool, builtin_inspection) = match read {
        Ok(Ok(n)) if n > 0 && n <= wire::MAX_PROPOSAL_LINE && line.ends_with('\n') => {
            match serde_json::from_str::<Request>(&line) {
                Ok(request)
                    if n <= wire::MAX_LINE
                        || request.tool == names::PROPOSE_PROTECTED_CHANGE
                        || (request.tool == names::TOOL_RECEIPT
                            && request.args["tool_name"]
                                == format!("mcp_vw.{}", names::PROPOSE_PROTECTED_CHANGE)) =>
                {
                    let browser_answer = names::BROWSER_TOOLS.contains(&request.tool.as_str());
                    let builtin_inspection = requests_builtin_inspection(&request);
                    let connected_tool = names::CHROME_TOOLS
                        .iter()
                        .copied()
                        .find(|tool| *tool == request.tool);
                    // Direct vault capture returns app metadata only. Its requested name must stay usable;
                    // the page-key heuristic is for observations, while the stored-value scrub still applies.
                    let filter_page_answer = (browser_answer
                        && request.tool != names::BROWSER_CAPTURE_SECRET)
                        || connected_tool.is_some();
                    // A client that has disconnected can no longer use a pending native confirmation.
                    let wait_for_client = (cfg!(feature = "video")
                        && request.tool == "video_frames")
                        || request.tool == names::SECRET_CAPTURE_COMMAND
                        || connected_tool.is_some()
                        || matches!(
                            request.tool.as_str(),
                            names::GIT_CHECK
                                | names::TOOL_RECEIPT
                                | names::TOOL_POLICY
                                | names::RULE_ROOTS
                                | names::KILL_CHECK
                                | names::CHROME_CHECK
                                | names::PROCESS_START
                                | names::PROCESS_RESTART
                                | names::PROPOSE_PROTECTED_CHANGE
                                | names::PROTECTED_CHANGE_STATUS
                        );
                    let call = answer(&shared, request, &mut browser_ticket);
                    let answer = if browser_answer {
                        // Dropping the socket-owned call on EOF or timeout also drops its action guard.
                        browser_answer_while_connected(
                            &mut reader,
                            Box::pin(call),
                            BROWSER_CALL_TIMEOUT,
                        )
                        .await
                    } else if wait_for_client {
                        answer_while_connected(&mut reader, Box::pin(call)).await
                    } else {
                        Some(call.await)
                    };
                    let Some(answer) = answer else { return };
                    (
                        answer,
                        filter_page_answer,
                        connected_tool,
                        builtin_inspection,
                    )
                }
                Ok(_) | Err(_) => (Answer::Error("bad request".to_owned()), false, None, false),
            }
        }
        _ => (Answer::Error("bad request".to_owned()), false, None, false),
    };
    write_answer(
        write,
        answer,
        filter_page_answer,
        connected_tool,
        builtin_inspection,
        browser_ticket.and_then(|ticket| shared.upgrade().map(|shared| (shared, ticket))),
    )
    .await;
}

fn requests_builtin_inspection(request: &Request) -> bool {
    request.tool == names::BROWSER_ACT
        && (request.args["action"] == "inspect_tabs"
            || request.args["steps"]
                .as_array()
                .is_some_and(|steps| steps.iter().any(|step| step["action"] == "inspect_tabs")))
}

async fn write_answer(
    mut write: OwnedWriteHalf,
    answer: Answer,
    filter_page_answer: bool,
    connected_tool: Option<&str>,
    builtin_inspection: bool,
    display: Option<(Arc<Shared>, Ticket)>,
) {
    if let Ok(text) = serde_json::to_vec(&answer) {
        // No stored secret leaves through an agent tool answer, in any form `vw-secrets` searches
        // (a `secret_run`'s output, a page that shows a stored key, a process's output). The marker is plain ASCII
        // without quotes, so the line stays valid JSON.
        let mut text = match vw_secrets::scrub(&text) {
            Some((clean, kinds)) => {
                tracing::info!(
                    kinds = ?kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
                    "agent tool answer: stored secrets withheld"
                );
                clean
            }
            None => text,
        };
        // Stored values keep their established kind marker; then one browser-specific pass covers all answer
        // fields, including receipts and errors. A malformed scrubbed answer fails closed.
        if filter_page_answer {
            let mut filtered = serde_json::from_slice::<Answer>(&text)
                .unwrap_or_else(|_| Answer::Error("browser answer withheld".to_owned()));
            filter_browser_answer(&mut filtered, connected_tool, builtin_inspection);
            text = serde_json::to_vec(&filtered)
                .unwrap_or_else(|_| b"{\"error\":\"browser answer withheld\"}".to_vec());
        }
        if let Some((shared, ticket)) = display
            && let Some(tools) = &shared.agent_tools
            && let Ok(answer) = serde_json::from_slice::<Answer>(&text)
        {
            tools.browser_receipts.record(ticket, &answer);
        }
        text.push(b'\n');
        let _ = write.write_all(&text).await;
        let _ = write.shutdown().await;
    }
}

fn filter_browser_answer(
    answer: &mut Answer,
    connected_tool: Option<&str>,
    builtin_inspection: bool,
) {
    match answer {
        Answer::Ok(value) => {
            if let Some(tool) = connected_tool {
                if let Err(reason) = crate::chrome_control::filter_agent_answer(value, tool) {
                    *answer = Answer::Error(reason.to_owned());
                }
            } else if builtin_inspection {
                browser_tab_tools_filter::filter(value);
            } else {
                vw_browser::filter_agent_output(value);
            }
        }
        Answer::Error(reason) => {
            let mut value = Value::String(std::mem::take(reason));
            vw_browser::filter_agent_output(&mut value);
            value.as_str().unwrap_or_default().clone_into(reason);
        }
    }
}

async fn browser_answer_while_connected<R, F>(
    reader: &mut R,
    answer: F,
    deadline: Duration,
) -> Option<Answer>
where
    R: AsyncRead + Unpin,
    F: Future<Output = Answer>,
{
    answer_while_connected(reader, async {
        tokio::time::timeout(deadline, answer).await.unwrap_or_else(|_| {
            Answer::Error("Outcome unknown: the browser request timed out and was canceled. An act may have run on the page before that, so a repeat could do it twice. Do not repeat an act; inspect the Browser tab. An unanswered native confirmation can no longer send input.".to_owned())
        })
    }).await
}

async fn answer_while_connected<R, F>(reader: &mut R, answer: F) -> Option<Answer>
where
    R: AsyncRead + Unpin,
    F: Future<Output = Answer>,
{
    let mut extra = [0_u8; 1];
    tokio::select! {
        biased;
        // Any further input violates the one-request protocol; EOF means the caller has gone.
        _ = reader.read(&mut extra) => None,
        result = answer => Some(result),
    }
}

pub(super) async fn hook_receipt(shared: &Arc<Shared>, args: &Value) -> Result<Value, String> {
    let source = args["session_id"].as_str().unwrap_or_default();
    let owner = super::hook_rules::parent_session_id(
        args,
        "parent_session_id",
        source,
        "Missing or invalid parent_session_id.",
    )?;
    let admission = crate::stops::HookAdmission::admit(shared, source, owner, args).await?;
    let result = admission
        .during(
            shared,
            crate::ask::tool_calls::receipts::issue_checked(shared, args, Some(&admission)),
        )
        .await?;
    admission.check(shared)?;
    result
}

async fn answer(
    shared: &Weak<Shared>,
    request: Request,
    browser_ticket: &mut Option<Ticket>,
) -> Answer {
    let Some(shared) = shared.upgrade() else {
        return Answer::Error("Vibe Work is shutting down".to_owned());
    };
    let Some(tools) = shared.agent_tools.clone() else {
        return Answer::Error(REFUSED.to_owned());
    };
    let holder = tools.table.holder(&request.credential);
    let tool = request.tool.as_str();
    let outcome = match holder {
        Some(Holder::Hook) if tool == names::TOOL_RECEIPT => {
            hook_receipt(&shared, &request.args).await
        }
        Some(Holder::Hook) if matches!(tool, names::TOOL_POLICY | names::RULE_ROOTS) => {
            super::hook_rules::answer(&shared, tool, &request.args).await
        }
        // The Chrome tool list is the MCP server's own tools/list step, not a tool call: it carries no pre-tool hook
        // receipt (tools::call requires one and refused it, so sessions got no Chrome tools) and grants nothing;
        // every Chrome call still passes the hook and the mode check. Vibe lists a session's MCP tools once, inside
        // session/start, while its credential is still pending (the session id is not known yet), so a pending
        // credential gets it too. The list is the same for every chat (`gateway::list`).
        Some(Holder::Session(_) | Holder::Pending) if tool == names::CHROME_TOOL_LIST => {
            Ok(crate::chrome_control::list_tools(&shared))
        }
        Some(Holder::Session(session_id)) if names::SESSION_TOOLS.contains(&tool) => {
            answer_session_tool(&shared, &tools, &session_id, request, browser_ticket).await
        }
        Some(Holder::Hook) if tool == names::GUARD_REFUSED => {
            crate::guard_refusals::hook(&shared, request.args)
        }
        // Vibe's pre-tool hook reports every agent shell command here before it runs: the moment to pick up a gh
        // auth failure the shim marked (recorded first, so a hook that stops waiting loses nothing).
        Some(Holder::Hook) if tool == names::SHELL_COMMAND => {
            let recorded = tools.shell_commands.record(&request.args);
            crate::github_reads::refresh_if_marked(&shared).await;
            recorded
        }
        Some(Holder::Hook) if tool == names::KILL_CHECK => {
            let outcome = super::killcheck::check(&shared, request.args).await;
            log(tool, None, &outcome);
            outcome
        }
        // Chrome authority follows the current chat mode without a permission card.
        Some(Holder::Hook) if tool == names::CHROME_CHECK => {
            let outcome = Ok(crate::chrome_control::check_request(&shared, &request.args));
            log(tool, None, &outcome);
            outcome
        }
        // did the user allow this bash call in a guard's dialog (its result then says so)?
        Some(Holder::Hook) if tool == names::USER_ALLOWED => {
            let field = |name: &str| {
                request
                    .args
                    .get(name)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            };
            let allowed = crate::one_ask::of(&shared).is_some_and(|ledger| {
                ledger.user_allowed(&field("sessionId"), &field("toolCallId"))
            });
            Ok(serde_json::json!({"allowed": allowed}))
        }
        Some(Holder::Hook) if tool == names::GIT_CHECK => {
            let outcome = super::gitcheck::check(&shared, request.args).await;
            log(tool, None, &outcome);
            outcome
        }
        // may this session use another copy (one of its family tree of subagents)?
        Some(Holder::Hook) if tool == names::COPY_CHECK => {
            let outcome = super::copycheck::check(&shared, request.args).await;
            log(tool, None, &outcome);
            outcome
        }
        #[cfg(any(unix, windows))]
        Some(Holder::Hook) if tool == names::NATIVE_FILE_IDENTITY => {
            Ok(serde_json::json!({"allowed": native_file_identity(&shared, &request.args)}))
        }
        Some(Holder::Hook) if tool == names::CONNECTOR_CHECK => {
            let name = request
                .args
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("");
            Ok(serde_json::json!({"removed": shared.connectors.removed_tool(name)}))
        }
        Some(Holder::Session(_) | Holder::Hook) => {
            log(tool, None, &Err(String::new()));
            Err(format!(
                "refused: this credential may not call {}",
                short(tool)
            ))
        }
        Some(Holder::Pending) | None => {
            log(tool, None, &Err(String::new()));
            Err(REFUSED.to_owned())
        }
    };
    match outcome {
        Ok(value) => Answer::Ok(value),
        Err(reason) => Answer::Error(reason),
    }
}

async fn answer_session_tool(
    shared: &Arc<Shared>,
    tools: &Arc<super::AgentTools>,
    session: &str,
    request: Request,
    ticket: &mut Option<Ticket>,
) -> Result<Value, String> {
    let tool = &request.tool;
    let outcome =
        super::tools::call_with_display(shared, tools, session, tool, request.args, ticket).await;
    log(tool, Some(session), &outcome);
    outcome
}

#[cfg(any(unix, windows))]
fn native_file_identity(shared: &Shared, args: &Value) -> bool {
    let Some((cwd, path)) = args["cwd"]
        .as_str()
        .zip(args["path"].as_str())
        .filter(|(cwd, path)| !cwd.is_empty() && !path.is_empty())
    else {
        return false;
    };
    let Ok(policy) =
        crate::read_exclusions::ReadExclusions::for_chat(shared, std::path::Path::new(cwd))
    else {
        return false;
    };
    if args["search"] == true {
        // A missing or malformed option cannot prove that grep will skip ignored paths.
        let default_ignore = args["defaultIgnore"].as_bool().unwrap_or(false);
        let path = std::path::Path::new(path);
        if default_ignore {
            policy.check_native_search(path).is_ok()
        } else {
            policy.check_native_search_with_ignore(path, false).is_ok()
        }
    } else {
        policy
            .check_native_alias(std::path::Path::new(path))
            .is_ok()
    }
}

fn short(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(40)
        .collect()
}

fn log(tool: &str, session: Option<&str>, outcome: &Result<Value, String>) {
    info!(
        tool = short(tool),
        session = session.unwrap_or("-"),
        ok = outcome.is_ok(),
        "agent tool call"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn builtin_inspection_keeps_tab_ids_when_page_mentions_a_key() {
        let id = "web-page-aB3cD4eF5gH6iJ7kL8mN9o";
        let mut answer = Answer::Ok(serde_json::json!({"action":"inspect_tabs","results":[
            {"tab":id,"status":"unavailable","reason":"The tab is unavailable or outside this chat."}],
            "untrustedPageContent":{"tabs":[{"title":"API key","text":"secret-example-token-123456"}]}}));
        filter_browser_answer(&mut answer, None, true);
        let Answer::Ok(value) = answer else {
            panic!("unexpected error")
        };
        assert_eq!(value["results"][0]["tab"], id, "{value}");
        assert!(!value.to_string().contains("secret-example-token-123456"));
        let mut other = Answer::Ok(
            serde_json::json!({"action":"inspect_tabs","results":[{"tab":id}],
            "untrustedPageContent":{"title":"API key"}}),
        );
        filter_browser_answer(&mut other, None, false);
        let Answer::Ok(other) = other else {
            panic!("unexpected error")
        };
        assert_ne!(
            other["results"][0]["tab"], id,
            "unrelated tools must keep the ordinary filter"
        );
    }

    #[test]
    fn builtin_inspection_keeps_tab_ids_when_page_mentions_a_key_batch_receipt() {
        let rows: Vec<_> = (0..100).map(|id| serde_json::json!({"tabId":id,"result":{
            "status":"failed","reason":"TARGET_CLOSED","untrustedPageContent":{"error":{"message":"x".repeat(400)}}}})).collect();
        let mut answer = serde_json::json!({"vwMcpResult":{"isError":false,"content":[],"structuredContent":{
            "status":"stopped","steps":[{"step":1,"result":{"action":"tabs.inspect_other","status":"partial","results":rows}}]}}});
        crate::chrome_control::filter_agent_answer(&mut answer, "chrome_execute").unwrap();
        let body = &answer["vwMcpResult"]["structuredContent"];
        assert_eq!(
            body["steps"][0]["result"]["results"]
                .as_array()
                .map(Vec::len),
            Some(100),
            "{body}"
        );
    }

    #[test]
    fn connected_inspection_keeps_document_binding_when_page_mentions_a_key() {
        let document = "doc-aB3cD4eF5gH6iJ7kL8mN9oP1qR2sT3";
        let mut answer = serde_json::json!({"vwMcpResult":{"isError":false,"content":[],"structuredContent":{
            "action":"tabs.inspect_other","status":"completed","results":[{"tabId":7,"result":{"status":"completed",
                "untrustedPageContent":{"data":{"tabs":[{"tabId":7,"documentId":document,"title":"API key"}]}}}}]}}});
        crate::chrome_control::filter_agent_answer(&mut answer, "chrome_execute").unwrap();
        let observed = &answer["vwMcpResult"]["structuredContent"]["results"][0]["result"]["untrustedPageContent"]
            ["data"]["tabs"][0]["documentId"];
        assert_eq!(observed, document, "{answer}");
    }

    #[tokio::test]
    async fn only_the_final_filtered_browser_reply_confirms_the_history_row() {
        use crate::browser_receipt_projection::{Effect, snapshot};
        use crate::feature_test_core::Fixture;
        use serde_json::json;

        let fixture = Fixture::new().await;
        let shared = &fixture.core.shared;
        let args = json!({"action":"inspect_tabs", "_vwReceipt":"sample"});
        let unfiltered = json!({"action":"inspect_tabs","results":[
            {"tab":"tab-1","status":"unavailable","reason":"UNAVAILABLE"}],
            "untrustedPageContent":{"tabs":[{"title":"API key","text":"secret-example-token-123456"}]}});
        let entry = json!({"type":"effect","sessionId":"s","id":"effect-1","toolCallId":"call-1",
            "detail":{"toolName":"mcp_vw.browser_act","input":args},
            "state":{"status":"completed","output":{"structured_content":unfiltered}}});
        let effect = Effect::announced(&entry, names::BROWSER_ACT).unwrap();
        let ticket = Ticket::new("s", names::BROWSER_ACT, effect, &args).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (client, accepted) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        let mut client = client.unwrap();
        let (_, socket) = accepted.unwrap().0.into_split();
        write_answer(
            socket,
            Answer::Ok(unfiltered.clone()),
            true,
            None,
            true,
            Some((shared.clone(), ticket)),
        )
        .await;
        let mut received = Vec::new();
        client.read_to_end(&mut received).await.unwrap();
        let Answer::Ok(filtered) = serde_json::from_slice(&received).unwrap() else {
            panic!("expected a filtered browser answer");
        };
        assert_ne!(filtered, unfiltered);
        let mut state = json!({"history":[entry]});
        snapshot(shared, Some("s"), &mut state);
        assert!(state["history"][0].get("vwBrowserReceipt").is_none());
        state["history"][0]["state"]["output"]["structured_content"] = filtered;
        snapshot(shared, Some("s"), &mut state);
        assert_eq!(state["history"][0]["vwBrowserReceipt"], "structured");
        fixture.finish().await;
    }

    struct Cancelled(Arc<AtomicBool>);

    impl Drop for Cancelled {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn browser_call_is_dropped_when_caller_disconnects() {
        let (mut server, client) = tokio::io::duplex(64);
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let (started, ready) = tokio::sync::oneshot::channel();
        let pending = async move {
            let _guard = Cancelled(flag);
            let _ = started.send(());
            std::future::pending::<Answer>().await
        };
        let task = tokio::spawn(async move {
            browser_answer_while_connected(&mut server, pending, Duration::from_secs(1)).await
        });
        ready.await.unwrap();
        drop(client);
        assert!(task.await.unwrap().is_none());
        assert!(cancelled.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn browser_call_has_a_bounded_confirmation_wait() {
        let (mut server, _client) = tokio::io::duplex(64);
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let pending = async move {
            let _guard = Cancelled(flag);
            std::future::pending::<Answer>().await
        };
        let result =
            browser_answer_while_connected(&mut server, pending, Duration::from_millis(20)).await;
        assert_eq!(
            result,
            Some(Answer::Error(
                "Outcome unknown: the browser request timed out and was canceled. An act may have run on the page before that, so a repeat could do it twice. Do not repeat an act; inspect the Browser tab. An unanswered native confirmation can no longer send input.".to_owned()
            ))
        );
        assert!(cancelled.load(Ordering::SeqCst));
    }
}
