//! One approval per agent action: when the user approves a call once, the other approval
//! surface accepts that answer for the same call.
//!
//! The order of the two asks in Vibe's default runtime:
//! - **a `bash` call:** our `pre_tool` hook (the git guard `git_check`, the kill guard `kill_check`) runs FIRST; Vibe's
//!   approval card (`callback/call`, callback id `approval-<tool call id>-<nonce>`, the exact command in `effect.input`)
//!   comes after it, and only when the session's permissions ask (none in auto-approve, none when smart approve
//!   lets the call run, none when the user's config allows `bash`);
//! - **a call of our own MCP tools** (`mcp_vw.process_start`, `mcp_vw.secret_run`): Vibe's card comes FIRST (when the
//!   session asks for provided tools), then the call reaches the core, which runs the same guards inside the tool.
//!
//! So the core carries the user's one answer to the other ask of the same call:
//! - **guard first (bash):** a yes in the guard's native dialog is remembered for the exact call
//!   ([`Ledger::guard_said_yes`]: session, tool call id, command); when Vibe's card for that call arrives, the core
//!   answers it "approve" (once) itself and the card is not shown ([`Ledger::answer_for_card`], called by `pump`);
//! - **card first (our MCP tools):** a yes the user gave on Vibe's card is remembered for the exact call
//!   ([`Ledger::card_opened`] by `pump`, [`Ledger::card_answered`] by `dispatch`: session, tool, arguments); the guard
//!   inside the tool then does not ask again ([`Ledger::card_said_yes`]).
//!
//! Depends on: `serde_json`. Called by: `pump` (cards arriving), `dispatch` (the user's answers), `agent_tools`
//! (`gitcheck`, `killcheck`, `tools`, `secret_run`).
//! Invariants:
//! - Only an exact match counts: the same session, the same call (bash: the tool call id inside the card's id; MCP: the
//!   tool name and the whole argument object) and the same command text. Each memory is used once and forgotten when consumed; at most [`MAX`] of each kind are kept (the oldest go first).
//! - Nothing here turns a refusal into a yes: a push is refused before the guards read the ledger, a declined dialog
//!   records nothing, and a card answered with anything but an approval records nothing.
//! - The answer the core sends for the user is "approve" (once) only, never "for this session" or "always" (those
//!   change Vibe's permission rules, which the user did not choose).
//! - A yes on Vibe's card only answers the guards' "may this exact command run" question (`card_said_yes`); it never
//!   stands in for a dialog that asks something else (giving a vault secret, an MCP key, a vault login fill: those
//!   stay the user's own answer in the native dialog, whoever answered the card).
//! - A card the core cannot answer is shown to the user (`pump`): a second ask is better than a stuck turn.

use std::collections::VecDeque;
use std::sync::Mutex;
use vw_platform::sync::LockRecover;

use serde_json::{Value, json};

use crate::{ask::tool_calls::ToolRule, command::Origin};

/// Most remembered items of each kind.
pub(crate) const MAX: usize = 256;

/// Vibe's approval prefix; `callback_matches_call` validates the rest against a known hook call.
pub(crate) const CARD_PREFIX: &str = "approval-";

/// Match a known hook call against Vibe's callback identity. The current runtime appends
/// `secrets.token_hex(4)`; older stored callbacks use the exact unsuffixed form.
/// Never infer a call by trimming arbitrary ID text or accepting an unbounded prefix.
pub(crate) fn callback_matches_call(callback: &str, call: &str) -> bool {
    if call.is_empty() {
        return false;
    }
    let Some(tail) = callback
        .strip_prefix(CARD_PREFIX)
        .and_then(|id| id.strip_prefix(call))
    else {
        return false;
    };
    tail.is_empty()
        || tail.strip_prefix('-').is_some_and(|nonce| {
            nonce.len() == 8
                && nonce
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

/// Who else asks the user about the call a guard is deciding.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Asked<'a> {
    /// Vibe's `bash` hook: Vibe's own card (if the session's permissions ask) comes AFTER the guard's answer. A yes in
    /// the guard's dialog is remembered for this call (`call_id` = the hook's `tool_call_id`; empty from an old hook),
    /// so the card is answered with it.
    Hook {
        /// The hook's `tool_call_id`.
        call_id: &'a str,
        /// The session id the hook named (a subagent's own id; the guard decides for its parent).
        hook_session: &'a str,
    },
    /// Our own tool (`process_start`, `secret_run`), which runs after Vibe's card for this exact call: `true` when the
    /// user approved that card (`Ledger::card_said_yes`), so the guard does not ask the same question again.
    Card(bool),
}

/// The answer the core sends on the user's behalf: Vibe's `ApprovalCallbackOutput` with "approve" (once).
#[must_use]
pub(crate) fn approve_once() -> Value {
    json!({"type": "approval", "decision": {"type": "approve"}})
}

struct GuardYes {
    sessions: Vec<String>,
    call_id: String,
    command: String,
}

struct Card {
    session: String,
    callback_id: String,
    tool: String,
    input: Value,
    rule: Option<ToolRule>,
}

struct CardYes {
    session: String,
    callback_id: String,
    tool: String,
    input: Value,
    /// Who answered the card: the window or the Debug API (which acts as the user outside the vault).
    by: Origin,
    /// The native card can stand in for one person-rule card for this call.
    person_rule_used: bool,
    rule: Option<ToolRule>,
}

struct PersonYes {
    sessions: Vec<String>,
    call: String,
    tool: String,
    input: Value,
}

fn person_yes_matches(yes: &PersonYes, session: &str, id: &str, effect: &Value) -> bool {
    callback_matches_call(id, &yes.call)
        && yes.sessions.iter().any(|source| source == session)
        && effect["toolName"] == yes.tool
        && effect.get("input") == Some(&yes.input)
}

#[derive(Default)]
struct Inner {
    guard_yes: VecDeque<GuardYes>,
    /// Calls the user allowed in a guard's dialog whose result has not said so yet: (sessions, call id).
    allowed: VecDeque<(Vec<String>, String)>,
    cards: VecDeque<Card>,
    card_yes: VecDeque<CardYes>,
    /// Person-Ask cards answered in our hook, before Vibe can open its own card for that call.
    person_yes: VecDeque<PersonYes>,
    /// Answered Vibe cards whose tool result has not yet reported the approval.
    card_notes: VecDeque<(String, String)>,
}

/// The remembered answers of one core (kept in the agent tools, `AgentTools::one_ask`: the guards exist only with them).
#[derive(Default)]
pub(crate) struct Ledger {
    inner: Mutex<Inner>,
}

/// The core's ledger, when the agent tools are on (no agent tools: no guards, nothing to carry).
pub(crate) fn of(shared: &crate::core::Shared) -> Option<&Ledger> {
    shared.agent_tools.as_deref().map(|tools| &tools.one_ask)
}

/// The parts of an approval callback entry (`callback/call` params' `callback`) the ledger reads.
fn approval_parts(callback: &Value) -> Option<(&str, &str, &Value)> {
    let detail = callback.get("detail")?;
    if detail.get("kind").and_then(Value::as_str) != Some("approval") {
        return None;
    }
    let session = callback.get("sessionId").and_then(Value::as_str)?;
    let id = callback
        .get("callbackId")
        .or_else(|| callback.get("id"))
        .and_then(Value::as_str)?;
    Some((session, id, detail.get("effect")?))
}

impl Ledger {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock_or_recover()
    }

    /// The user approved `command` in a guard's native dialog for the bash call `call_id` (the hook's
    /// `tool_call_id`). `sessions`: the hook's session id and the one the guard decided for (a subagent's call is
    /// decided for its parent); Vibe's card may name either.
    pub(crate) fn guard_said_yes(&self, sessions: &[&str], call_id: &str, command: &str) {
        if call_id.is_empty() {
            return;
        }
        let mut inner = self.lock();
        let mut names: Vec<String> = sessions
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| (*s).to_owned())
            .collect();
        names.dedup();
        inner.allowed.push_back((names.clone(), call_id.to_owned()));
        while inner.allowed.len() > MAX {
            inner.allowed.pop_front();
        }
        inner.guard_yes.push_back(GuardYes {
            sessions: names,
            call_id: call_id.to_owned(),
            command: command.to_owned(),
        });
        while inner.guard_yes.len() > MAX {
            inner.guard_yes.pop_front();
        }
    }

    /// True once when the user allowed the bash call `call_id` of `session` in a guard's dialog (the after-call
    /// hook then adds that fact to the call's result). The memory is used up.
    pub(crate) fn user_allowed(&self, session: &str, call_id: &str) -> bool {
        if call_id.is_empty() {
            return false;
        }
        let mut inner = self.lock();
        let found = inner
            .allowed
            .iter()
            .position(|(sessions, id)| id == call_id && sessions.iter().any(|s| s == session));
        if found.is_some_and(|at| inner.allowed.remove(at).is_some()) {
            return true;
        }
        let found = inner.card_notes.iter().position(|(source, callback)| {
            source == session && callback_matches_call(callback, call_id)
        });
        found.is_some_and(|at| inner.card_notes.remove(at).is_some())
    }

    /// An app card or native dialog was presented and approved for this exact tool invocation.
    pub(crate) fn note_allowed(&self, sessions: &[&str], call: &str) {
        if call.is_empty() {
            return;
        }
        let mut inner = self.lock();
        if inner.allowed.iter().any(|(sources, id)| {
            id == call
                && sessions
                    .iter()
                    .any(|s| sources.iter().any(|source| source == s))
        }) {
            return;
        }
        inner.allowed.push_back((
            sessions.iter().map(|s| (*s).to_owned()).collect(),
            call.to_owned(),
        ));
        while inner.allowed.len() > MAX {
            inner.allowed.pop_front();
        }
    }

    pub(crate) fn note_person_ask_yes(&self, sessions: &[&str], call: &str, effect: &Value) {
        let (Some(tool), Some(input)) = (effect["toolName"].as_str(), effect.get("input")) else {
            return;
        };
        if call.is_empty() || tool.is_empty() {
            return;
        }
        let mut inner = self.lock();
        inner.person_yes.push_back(PersonYes {
            sessions: sessions.iter().map(|s| (*s).to_owned()).collect(),
            call: call.to_owned(),
            tool: tool.to_owned(),
            input: input.clone(),
        });
        while inner.person_yes.len() > MAX {
            inner.person_yes.pop_front();
        }
    }

    /// True when Vibe's approval card `callback` asks about a call whose guard already answered for the user: the
    /// same session, matching callback/call identity, and the same command. The memory is used up.
    pub(crate) fn answer_for_card(&self, callback: &Value) -> bool {
        let Some((session, id, effect)) = approval_parts(callback) else {
            return false;
        };
        let command = effect.pointer("/input/command").and_then(Value::as_str);
        let mut inner = self.lock();
        let found = inner.guard_yes.iter().position(|g| {
            command.is_some_and(|command| g.command == command)
                && callback_matches_call(id, &g.call_id)
                && g.sessions.iter().any(|s| s == session)
        });
        if found.is_some_and(|at| inner.guard_yes.remove(at).is_some()) {
            if let Some(at) = inner
                .person_yes
                .iter()
                .position(|yes| person_yes_matches(yes, session, id, effect))
            {
                inner.person_yes.remove(at);
            }
            return true;
        }
        // Only a person-Ask card in the authenticated hook can answer the duplicate Vibe card.
        // A guard's ordinary `allowed` result must not approve a different tool or command.
        let found = inner
            .person_yes
            .iter()
            .position(|yes| person_yes_matches(yes, session, id, effect));
        found.is_some_and(|at| inner.person_yes.remove(at).is_some())
    }

    /// Consume a person's per-call Ask answer before the native callback can be shown.
    /// The app card already supplies the audit record; the native callback only carries it.
    pub(crate) fn take_person_rule_answer(&self, callback: &Value) -> bool {
        let Some((session, id, effect)) = approval_parts(callback) else {
            return false;
        };
        let mut inner = self.lock();
        let Some(at) = inner
            .person_yes
            .iter()
            .position(|yes| person_yes_matches(yes, session, id, effect))
        else {
            return false;
        };
        inner.person_yes.remove(at);
        let command = effect.pointer("/input/command").and_then(Value::as_str);
        if let Some(at) = inner.guard_yes.iter().position(|g| {
            command.is_some_and(|command| g.command == command)
                && callback_matches_call(id, &g.call_id)
                && g.sessions.iter().any(|s| s == session)
        }) {
            inner.guard_yes.remove(at);
        }
        true
    }

    /// Remembers an approval card shown to the user (its session, id, tool and arguments), so the user's answer can
    /// be matched to the call it was about ([`Self::card_answered`]).
    pub(crate) fn card_opened(&self, callback: &Value) {
        self.card_opened_with_rule(callback, None);
    }

    pub(crate) fn card_opened_with_rule(&self, callback: &Value, rule: Option<ToolRule>) {
        let Some((session, id, effect)) = approval_parts(callback) else {
            return;
        };
        let Some(tool) = effect.get("toolName").and_then(Value::as_str) else {
            return;
        };
        let mut inner = self.lock();
        inner.cards.push_back(Card {
            session: session.to_owned(),
            callback_id: id.to_owned(),
            tool: tool.to_owned(),
            input: effect.get("input").cloned().unwrap_or(Value::Null),
            rule,
        });
        while inner.cards.len() > MAX {
            inner.cards.pop_front();
        }
    }

    /// The user answered card `callback_id` of `session` with `output` (sent to Vibe) from `by`: an approval
    /// ("approve", "for this session" or "always") is remembered for that exact call; anything else only forgets the
    /// card.
    pub(crate) fn card_answered(
        &self,
        session: &str,
        callback_id: &str,
        output: &Value,
        by: Origin,
    ) {
        let mut inner = self.lock();
        let Some(at) = inner
            .cards
            .iter()
            .position(|c| c.session == session && c.callback_id == callback_id)
        else {
            return;
        };
        let Some(card) = inner.cards.remove(at) else {
            return;
        };
        let approved = output.get("type").and_then(Value::as_str) == Some("approval")
            && output
                .pointer("/decision/type")
                .and_then(Value::as_str)
                .is_some_and(|d| d.starts_with("approve"));
        if approved {
            if card.callback_id.starts_with(CARD_PREFIX) {
                inner
                    .card_notes
                    .push_back((card.session.clone(), card.callback_id.clone()));
            }
            while inner.card_notes.len() > MAX {
                inner.card_notes.pop_front();
            }
            inner.card_yes.push_back(CardYes {
                session: card.session,
                callback_id: card.callback_id,
                tool: card.tool,
                input: card.input,
                by,
                person_rule_used: false,
                rule: card.rule,
            });
            while inner.card_yes.len() > MAX {
                inner.card_yes.pop_front();
            }
        }
    }

    /// A failed callback send cannot leave a reusable approval behind.
    pub(crate) fn card_answer_failed(&self, session: &str, callback_id: &str) {
        let mut inner = self.lock();
        inner
            .card_yes
            .retain(|yes| yes.session != session || yes.callback_id != callback_id);
        inner
            .card_notes
            .retain(|(source, id)| source != session || id != callback_id);
    }

    /// True when the user approved Vibe's card for this exact call of our own tool `tool` (`mcp_vw.<name>`) with
    /// `args` in `session` moments ago. The memory is used up.
    ///
    /// **Only for the guards' "may this exact command run" question** (the git guard and the kill guard inside
    /// `process_start` and `secret_run`), which is the question Vibe's card asks. A dialog that asks something the card
    /// does not (giving a vault secret to a program, an MCP key, filling a vault login: `secret_run`'s consent,
    /// `mcp_keys`, `browser_fill`, the confirmer's native-only methods) never reads this: it is always the user's own
    /// answer in the native dialog, also when the card was answered (from the window or the Debug API).
    /// The rule sampled before the person answered this exact native card. It can stand in for one
    /// person-rule approval, and the same record remains available to a guard inside its tool.
    pub(crate) fn card_rule_for_call(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        args: &Value,
    ) -> Option<ToolRule> {
        self.use_card_for_rule(session, call, tool, args, |yes| yes.rule.clone())
            .flatten()
    }

    #[cfg(test)]
    pub(crate) fn card_yes_for_call(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        args: &Value,
    ) -> bool {
        self.use_card_for_rule(session, call, tool, args, |_| ())
            .is_some()
    }

    fn use_card_for_rule<T>(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        args: &Value,
        read: impl FnOnce(&CardYes) -> T,
    ) -> Option<T> {
        let mut inner = self.lock();
        let yes = inner.card_yes.iter_mut().find(|yes| {
            yes.session == session
                && yes.tool == tool
                && &yes.input == args
                && callback_matches_call(&yes.callback_id, call)
        })?;
        if yes.person_rule_used {
            return None;
        }
        yes.person_rule_used = true;
        Some(read(yes))
    }

    pub(crate) fn card_said_yes(&self, session: &str, tool: &str, args: &Value) -> bool {
        let mut inner = self.lock();
        let found = inner
            .card_yes
            .iter()
            .position(|c| c.session == session && c.tool == tool && &c.input == args);
        let Some(yes) = found.and_then(|at| inner.card_yes.remove(at)) else {
            return false;
        };
        tracing::info!(
            session,
            tool,
            by = yes.by.as_str(),
            "guard question already answered on Vibe's card (one ask per call)"
        );
        true
    }
}

#[cfg(test)]
#[path = "one_ask_unit_tests.rs"]
mod tests;
