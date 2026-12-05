//! `kill_check`: the kill guard's question (classify, then fail closed):
//! classify, then fail closed). The hook classified a bash command; this decides on a fresh scan.
//!
//! Rules:
//! - a literal target of another session, another app, or Vibe Work -> **ask**, naming the owner;
//! - fully understood and every target this session's or not running -> **allow**;
//! - a recognized kill command with nonliteral targets -> **ask**: a native dialog shows the exact command; approved
//!   -> allow, else deny. **One ask per call (`one_ask`):** in every access mode (no list of profile
//!   names); a yes for a bash call is carried to Vibe's card for that call (the hook runs first; the card is then
//!   not shown); in our own `process_start`/`secret_run`, a yes the user gave on Vibe's card for this exact call
//!   (the card comes first) counts and the dialog is not shown again.
//!
//! A guard against mistakes, not a security boundary: without an OS sandbox an agent running as the user can
//! signal same-user processes by means no parser sees. Other sessions' processes are protected by
//! `process_stop` accepting only proven ownership, and by the user seeing what is held.
//!
//! Depends on: vw-procmon (scan, attribution), vw-agent-tools (`KillTarget`), vw-gate (confirmation), `session`
//! (names), `one_ask`. Called by: `server` (hook credential only), `tools` (`process_start`, `process_restart`:
//! the commands the core starts itself, which Vibe's bash hook never sees).
//! Invariant: nothing is signalled here.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use vw_agent_tools::killparse::{KillScan, KillTarget, NameMatch, interactive_shell_refusal, scan};
use vw_gate::ConfirmationRequest;
use vw_procmon::{Attribution, Inputs, ProcessInfo, Snapshot};

use super::session::chat_name;
use crate::core::Shared;
use crate::one_ask::Asked;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Question {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    parent_session_id: Option<String>,
    #[serde(default)]
    targets: Vec<KillTarget>,
    #[serde(default)]
    unparseable: Vec<String>,
    #[serde(default)]
    command: String,
    /// The hook's `tool_call_id` (empty from a hook that predates it: then Vibe's card is shown too).
    #[serde(default)]
    tool_call_id: String,
}

/// The method name a held command is shown under in the native dialog.
pub(crate) const HOLD_METHOD: &str = "vibe-work/killGuard";

/// Answers one `kill_check`: `{"decision": "allow"}` or `{"decision": "deny", "reason": ...}`. The command
/// is classified again here (the same classifier the hook ran), so the core decides on its own reading;
/// an old hook that sent no command is judged on the targets it sent.
pub(crate) async fn check(shared: &Arc<Shared>, args: Value) -> Result<Value, String> {
    let question: Question =
        serde_json::from_value(args).map_err(|_| "bad kill_check request".to_owned())?;
    let session = if shared.store.view(&question.session_id).is_some() {
        question.session_id.clone()
    } else {
        question
            .parent_session_id
            .clone()
            .filter(|p| shared.store.view(p).is_some())
            .unwrap_or_else(|| question.session_id.clone())
    };
    let found = if question.command.is_empty() {
        KillScan {
            mentions: true,
            targets: question.targets,
            unparseable: question.unparseable,
        }
    } else {
        scan(&question.command)
    };
    Ok(
        match guard(
            shared,
            &session,
            &question.command,
            &found,
            Asked::Hook {
                call_id: &question.tool_call_id,
                hook_session: &question.session_id,
            },
        )
        .await?
        {
            Ok(()) => json!({"decision": "allow"}),
            Err(reason) => json!({"decision": "deny", "reason": reason}),
        },
    )
}

/// The one kill-guard decision, shared by the bash hook (`kill_check`) and the commands the core starts
/// itself (`process_start`, `process_restart`), so the two can never drift. `Ok(Ok(()))` = run it,
/// `Ok(Err(reason))` = refused (the reason names the owner or the user's refusal); the outer error is an OS
/// scan failure. `asked`: who else asks the user about this call (module docs).
///
/// # Errors
/// A text reason when the process table cannot be read.
pub(crate) async fn guard(
    shared: &Arc<Shared>,
    session: &str,
    command: &str,
    found: &KillScan,
    asked: Asked<'_>,
) -> Result<Result<(), String>, String> {
    let report = |reason: String| {
        // The user's own answer (a No, or a prompt closed unanswered) is not a guard refusal.
        if matches!(asked, Asked::Hook { .. })
            || reason.starts_with("Not done:")
            || reason == vw_ask::DECLINED
            || reason == vw_agent_tools::hook::PROCESS_DECLINED
        {
            reason
        } else {
            crate::guard_refusals::record(
                shared,
                session,
                crate::GuardKind::Process,
                crate::guard_refusals::step(shared, session, None),
                &reason,
            )
        }
    };
    decide(shared, session, command, found, asked)
        .await
        .map_err(report)
        .map(|verdict| verdict.map_err(report))
}

async fn decide(
    shared: &Arc<Shared>,
    session: &str,
    command: &str,
    found: &KillScan,
    asked: Asked<'_>,
) -> Result<Result<(), String>, String> {
    if let Some(reason) = interactive_shell_refusal(command) {
        return Ok(Err(reason.to_owned()));
    }
    if !found.mentions {
        return Ok(Ok(()));
    }
    crate::processes::note_vibe_server(shared);
    let worker = shared.clone();
    let id = session.to_owned();
    let targets = found.targets.clone();
    let objections = tokio::task::spawn_blocking(move || objections(&worker, &id, &targets))
        .await
        .map_err(|e| format!("kill_check failed: {e}"))??;
    let mut reasons = found.unparseable.clone();
    reasons.extend(objections.into_iter().take(3));
    let (verdict, how) = if reasons.is_empty() {
        (Ok(()), "allowed")
    } else if matches!(asked, Asked::Card(true)) {
        // The user approved Vibe's card for this exact call of our own tool moments ago.
        (Ok(()), "allowed by the user on Vibe's card")
    } else {
        match hold(shared, session, command, &reasons, asked).await {
            Ok(()) => {
                if let Asked::Hook {
                    call_id,
                    hook_session,
                } = asked
                {
                    // Vibe's card for this bash call (if its permissions ask) gets this yes from the core.
                    if let Some(ledger) = crate::one_ask::of(shared) {
                        ledger.guard_said_yes(&[hook_session, session], call_id, command);
                    }
                }
                (Ok(()), "allowed by the user")
            }
            Err(reason) => (Err(reason), "refused"),
        }
    };
    tracing::info!(
        session,
        targets = found.targets.len(),
        unparseable = found.unparseable.len(),
        decision = how,
        "kill guard"
    );
    Ok(verdict)
}

/// Holds a command the classifier could not read for the user: a native dialog with the exact command.
async fn hold(
    shared: &Arc<Shared>,
    session: &str,
    command: &str,
    why: &[String],
    asked: Asked<'_>,
) -> Result<(), String> {
    let title = shared.names.confirmation_title(&shared.store, session);
    let mut request = ConfirmationRequest {
        method: HOLD_METHOD.to_owned(),
        requester: vw_gate::Requester::Agent,
        summary: hold_summary(&title, command, why),
        params: json!({
            "sessionId": session,
            "command": command,
            "why": why,
        }),
        always: None,
    };
    if let Asked::Hook { call_id, .. } = asked {
        request.params["toolCallId"] = Value::String(call_id.into());
    }
    // The user's No names what was declined (the agent reads it), never another way to stop the process.
    crate::ask::guards::wait(shared, request, "this process-stop command")
        .await
        .map_err(|reason| {
            if reason == vw_ask::DECLINED {
                vw_agent_tools::hook::PROCESS_DECLINED.to_owned()
            } else {
                reason
            }
        })
}

fn hold_summary(title: &str, command: &str, why: &[String]) -> String {
    format!(
        "The agent of the chat {} wants to run a command that may stop processes. It runs as you.\n\nWhy approval is needed: {}.\n\nCommand:\n{}",
        vw_gate::dialog_chat_quote(title),
        why.iter()
            .map(|reason| vw_gate::dialog_line(reason))
            .collect::<Vec<_>>()
            .join("; "),
        vw_gate::dialog_command(command),
    )
}

fn objections(
    shared: &Shared,
    session: &str,
    targets: &[KillTarget],
) -> Result<Vec<String>, String> {
    let snapshot = shared.procmon.scan().map_err(|e| e.to_string())?;
    let sessions = crate::processes::contexts(&shared.store);
    let inputs = shared.procmon.inputs(&sessions);
    let mut judge = Judge {
        shared,
        session,
        snapshot: &snapshot,
        inputs: &inputs,
        attribution: Attribution::new(&snapshot, &inputs),
        found: Vec::new(),
    };
    for target in targets {
        judge.target(target);
    }
    Ok(judge.found)
}

struct Judge<'a> {
    shared: &'a Shared,
    session: &'a str,
    snapshot: &'a Snapshot,
    inputs: &'a Inputs,
    attribution: Attribution<'a>,
    found: Vec<String>,
}

impl Judge<'_> {
    fn object(&mut self, text: String) {
        if !self.found.contains(&text) {
            self.found.push(text);
        }
    }

    fn target(&mut self, target: &KillTarget) {
        match target {
            KillTarget::Pid { pid } => self.pid(*pid),
            KillTarget::Group { pgid } => {
                if self.snapshot.me.pgid == Some(*pgid) {
                    self.object(format!("process group {pgid} is Vibe Work's own"));
                }
                let members: Vec<u32> = self
                    .snapshot
                    .processes
                    .values()
                    .filter(|p| p.alive && p.pgid == Some(*pgid))
                    .map(|p| p.pid)
                    .collect();
                for pid in members {
                    self.pid(pid);
                }
            }
            KillTarget::AllProcesses => self.object(
                "kill -1 signals every process of this user, other chats and apps included"
                    .to_owned(),
            ),
            KillTarget::Name { name, how } => {
                let matching: Vec<u32> = self
                    .snapshot
                    .processes
                    .values()
                    .filter(|p| p.alive && p.same_user == Some(true) && matches(p, name, *how))
                    .map(|p| p.pid)
                    .collect();
                for pid in matching {
                    self.pid(pid);
                }
            }
            KillTarget::Port { port } => {
                let pids: Vec<Option<u32>> = self
                    .snapshot
                    .listeners
                    .iter()
                    .filter(|l| l.port == *port)
                    .map(|l| l.pid)
                    .collect();
                for pid in pids {
                    match pid {
                        Some(pid) => self.pid(pid),
                        None => {
                            self.object(format!("port {port} is held by another user's process"));
                        }
                    }
                }
            }
        }
    }

    fn pid(&mut self, pid: u32) {
        if pid <= 1 {
            self.object(format!("pid {pid} is not a process this chat may stop"));
            return;
        }
        let Some(info) = self.snapshot.alive(pid) else {
            return; // not running: the kill fails on its own
        };
        let name = info.exe_name().unwrap_or_else(|| "unknown".to_owned());
        if self.snapshot.is_self_or_ancestor(pid) {
            self.object(format!("pid {pid} ({name}) is Vibe Work itself"));
            return;
        }
        if self.inputs.vibe_servers.iter().any(|s| s.pid == pid) {
            self.object(format!(
                "pid {pid} ({name}) is Vibe's app server, which runs every chat"
            ));
            return;
        }
        let owner = self.attribution.process(pid).owner;
        match owner.session() {
            Some(s) if s == self.session => {}
            Some(other) => {
                let text = format!(
                    "pid {pid} ({name}) belongs to {}",
                    chat_name(self.shared, other)
                );
                self.object(text);
            }
            None => {
                // Several chats share the evidence (one folder, no registered ancestor): all of them are
                // named; "another app" is only for a process no chat and not Vibe Work itself started.
                // This session first: its own agent is the likeliest starter of what it now wants to stop.
                let candidates = match &owner {
                    vw_procmon::Owner::OtherApp { candidates, .. } => {
                        let mut ordered: Vec<&String> = candidates.iter().collect();
                        ordered.sort_by_key(|c| c.as_str() != self.session);
                        ordered
                            .into_iter()
                            .map(|c| {
                                if c == self.session {
                                    "this chat".to_owned()
                                } else {
                                    chat_name(self.shared, c)
                                }
                            })
                            .collect()
                    }
                    vw_procmon::Owner::Session { .. } => Vec::new(),
                };
                let ours = self.snapshot.descends_from_self(pid);
                self.object(not_attributed(pid, &name, &candidates, ours));
            }
        }
    }
}

/// At most this many candidate sessions are named; the rest are counted.
const NAMED_CANDIDATES: usize = 3;

/// The objection for a process no single session owns: the candidate sessions when there are any (the first
/// `NAMED_CANDIDATES` named, the rest counted), else Vibe Work when the app started it (the agent's own browser
/// window through the browser helper), else another app.
fn not_attributed(pid: u32, name: &str, candidates: &[String], started_by_app: bool) -> String {
    if candidates.is_empty() && started_by_app {
        format!("pid {pid} ({name}) belongs to Vibe Work")
    } else if candidates.is_empty() {
        format!("pid {pid} ({name}) belongs to another app")
    } else if candidates.len() > NAMED_CANDIDATES + 1 {
        format!(
            "pid {pid} ({name}) may belong to {} or one of {} other chats",
            candidates[..NAMED_CANDIDATES].join(" or "),
            candidates.len() - NAMED_CANDIDATES
        )
    } else {
        format!(
            "pid {pid} ({name}) may belong to {}",
            candidates.join(" or ")
        )
    }
}

fn matches(process: &ProcessInfo, pattern: &str, how: NameMatch) -> bool {
    let pattern_lower = pattern.to_ascii_lowercase();
    let stem = pattern_lower
        .strip_suffix(".exe")
        .unwrap_or(&pattern_lower)
        .to_owned();
    let exe = process
        .exe_name()
        .map(|n| n.to_ascii_lowercase())
        .unwrap_or_default();
    let exe_stem = exe.strip_suffix(".exe").unwrap_or(&exe).to_owned();
    let comm = process.name.to_ascii_lowercase();
    match how {
        NameMatch::Exact => exe_stem == stem || comm == stem,
        NameMatch::Substring => exe.contains(&pattern_lower) || comm.contains(&pattern_lower),
    }
}

#[cfg(test)]
mod kg1_tests {
    use super::{Asked, check, guard, hold_summary, not_attributed, scan};
    use crate::feature_test_core::Fixture;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use vw_gate::{Confirmation, ConfirmationRequest, Confirmer};

    #[derive(Clone, Default)]
    struct Decline(Arc<Mutex<Vec<serde_json::Value>>>);

    impl Confirmer for Decline {
        fn confirm(
            &self,
            request: &ConfirmationRequest,
        ) -> impl std::future::Future<Output = Confirmation> + Send {
            self.0
                .lock()
                .unwrap()
                .push(request.params["command"].clone());
            std::future::ready(Confirmation::Declined)
        }
    }

    #[tokio::test]
    async fn bare_shells_are_refused_without_a_dialog_in_each_access_mode() {
        let prompts = Decline::default();
        let fixture = Fixture::with_confirmer(prompts.clone()).await;
        let shared = &fixture.core.shared;
        let reason = "Not run: this only opens an interactive shell that waits for input. Run the command itself instead.";
        let mut mismatches = Vec::new();
        fixture.load("second", &fixture.root.join("second"), &[], false);
        for (session, mode) in [
            ("ask", "ask"),
            ("edits", "accept-edits"),
            ("full", "auto-approve"),
        ] {
            fixture.load(session, &fixture.root.join(session), &[], false);
            shared.access.observe_request(
                "session/agent/update",
                session,
                &json!({"agentName": mode}),
            );
            for command in [
                "pwsh.exe -NoLogo -NoExit",
                "powershell -NoExit",
                "pwsh",
                "cmd /k",
            ] {
                let found = scan(command);
                let (hook, start) = tokio::join!(
                    check(shared, json!({"sessionId": session, "command": command})),
                    guard(shared, "second", command, &found, Asked::Card(true)),
                );
                let hook = hook.unwrap();
                let start = start.unwrap();
                if hook != json!({"decision": "deny", "reason": reason})
                    || start.as_ref().map_err(String::as_str) != Err(reason)
                {
                    mismatches.push((mode, command, hook, start));
                }
            }
        }
        fixture.finish().await;
        assert!(mismatches.is_empty(), "{mismatches:?}");
        assert!(prompts.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unreadable_shell_commands_still_ask() {
        let prompts = Decline::default();
        let fixture = Fixture::with_confirmer(prompts.clone()).await;
        fixture.load("shell", &fixture.root.join("shell"), &[], false);
        let commands = [
            "Write-Output 'Get-Date' | pwsh -NoLogo -NoExit",
            "pwsh < commands.ps1",
            "pwsh -Command -",
            "pwsh -Command",
            "pwsh -NonInteractive",
            "powershell -File -",
            "pwsh -ServerMode",
            "pwsh -EncodedCommand not*base64",
            "pwsh -NoExit; Get-Date",
        ];
        for command in commands {
            let reply = check(
                &fixture.core.shared,
                json!({"sessionId":"shell", "command": command}),
            )
            .await
            .unwrap();
            assert_eq!(reply["decision"], "deny", "{command}");
            assert_eq!(
                reply["reason"],
                vw_agent_tools::hook::PROCESS_DECLINED,
                "{command}"
            );
        }
        for command in ["", "pwsh -NoExit -Command Get-Date", "pwsh -File build.ps1"] {
            let reply = check(
                &fixture.core.shared,
                json!({"sessionId":"shell", "command": command}),
            )
            .await
            .unwrap();
            assert_eq!(reply["decision"], "allow", "{command}");
        }
        fixture.finish().await;
        assert_eq!(
            *prompts.0.lock().unwrap(),
            commands.map(serde_json::Value::from)
        );
    }

    /// PREDICT (written before the fix): a process two chats share (same folder, started detached) and the
    /// agent's own Firefox window (started by the app's browser helper, no chat owns it) were both "belongs to
    /// another app"; now the chats, or Vibe Work, are named, and an unrelated process stays another app's.
    #[test]
    fn a_shared_process_names_its_candidate_sessions() {
        assert_eq!(
            not_attributed(
                435_229,
                "sleep",
                &["this chat".to_owned(), "another chat ('util')".to_owned()],
                false,
            ),
            "pid 435229 (sleep) may belong to this chat or another chat ('util')"
        );
        assert_eq!(
            not_attributed(12, "firefox", &[], true),
            "pid 12 (firefox) belongs to Vibe Work"
        );
        assert_eq!(
            not_attributed(7, "node", &[], false),
            "pid 7 (node) belongs to another app"
        );
    }

    /// PREDICT: a process many chats of one folder could have started (detached, no session fact) named every
    /// one of them, 17 names joined by "or". The first three are named and the rest are counted.
    #[test]
    fn a_long_candidate_list_names_three_and_counts_the_rest() {
        let mut candidates = vec!["this chat".to_owned()];
        candidates.extend((1..17).map(|i| format!("another chat ('chat {i}')")));
        assert_eq!(
            not_attributed(64_213, "sleep", &candidates, false),
            "pid 64213 (sleep) may belong to this chat or another chat ('chat 1') or another chat ('chat 2') or one of 14 other chats"
        );
        assert_eq!(
            not_attributed(64_213, "sleep", &candidates[..4], false),
            "pid 64213 (sleep) may belong to this chat or another chat ('chat 1') or another chat ('chat 2') or another chat ('chat 3')"
        );
    }

    #[test]
    fn held_kill_command_is_complete() {
        let command = format!("kill {}", "123 ".repeat(600));
        let text = hold_summary("Build session", &command, &["other session PID".to_owned()]);
        assert!(text.contains("Build session"));
        assert!(text.contains("other session PID"));
        assert!(text.ends_with(&format!("Command:\n{command}")));
    }

    /// The hook recognizes the user's No by this exact text, so it adds nothing to it.
    #[test]
    fn the_hook_knows_the_declined_result() {
        assert_eq!(vw_agent_tools::hook::DECLINED, vw_ask::DECLINED);
    }
}
