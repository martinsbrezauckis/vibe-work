//! Per-chat Stop generations invalidate earlier sends and tool decisions before the runtime is stopped.
//! Depends on: core channels, gate errors and session events. Called by: dispatch and permission continuations.
//! Uses channel identity and turn events; dispatch and the permission-answer routes call it.
//! Hook disconnect owns prompt cancellation when a call ends. Explicit Stop first fences earlier decisions, then
//! wakes its held local prompts before asking Vibe to interrupt; a final sweep closes cards registered in that race.
//! A person's Stop ends the turn it stopped, not the chat: once that Stop has finished and Vibe took it, a card or
//! turn start of any other turn (a scheduled loop's run, a queued message, a turn Vibe starts on its own) lifts it.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use vw_platform::sync::LockRecover;

use serde_json::Value;
use vw_gate::{DenyReason, GateError};

use crate::command::Command;
use crate::core::Shared;
use crate::error::{CoreError, ErrorCode};

#[path = "stops_checked_send.rs"]
mod checked_send;
#[path = "stops_epoch.rs"]
mod epoch;
#[path = "stops_hook_admission.rs"]
mod hook_admission;
#[path = "stops_observe.rs"]
mod observe_flow;
#[path = "stops_process.rs"]
mod process;
#[path = "stops_stale_interrupt.rs"]
mod stale_interrupt;
pub(crate) use checked_send::{admit, opened_after_stop, refused_as_stopped, sendable, still};
#[cfg(test)]
pub(crate) use checked_send::{retarget, sent};
pub(crate) use epoch::{admit_generation, sent_from};
pub(crate) use hook_admission::HookAdmission;
pub(crate) use observe_flow::{
    STOPPED_HOOK, hook_ticket, hook_ticket_still, hook_turn_denied, observe_from, turn_generation,
};
#[cfg(test)]
pub(crate) use observe_flow::{hook_fenced, observe};
pub(crate) use stale_interrupt::error as stale_interrupt_error;
pub(crate) use stale_interrupt::{SteerAdmission, stale_steer, steer_error, steer_params_error};
#[cfg(test)]
pub(crate) use stale_interrupt::{test_ended_turn, test_live_turn};

/// What the agent reads when an approval from before a Stop (or a turn that ended failed or interrupted) is used.
pub(crate) const APPROVAL_ENDED: &str = "This approval ended when the chat was stopped or its turn ended. Do not run this action unless the user asks again.";

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum HeldAskAtStop {
    #[default]
    None,
    Present,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HookFence {
    Unsettled(u64),
    Settled(u64),
}

impl HookFence {
    fn generation(self) -> u64 {
        match self {
            Self::Unsettled(generation) | Self::Settled(generation) => generation,
        }
    }

    fn set_settled(&mut self, settled: bool) {
        let generation = self.generation();
        *self = if settled {
            Self::Settled(generation)
        } else {
            Self::Unsettled(generation)
        };
    }
}

/// A turn the person's Stop ended, kept so that a late pre-tool hook of it is refused after later Stops too: the hook
/// fence lifts with the next message and `stopped_turns` forgets the turns of an earlier Stop.
struct Denied {
    turn: String,
    /// The Vibe server process that ran the turn when the Stop ended it. Once that process is gone no hook of the turn
    /// can still arrive. `None`: not known, so the turn stays until its session is removed.
    producer: Option<vw_procmon::ProcessRef>,
}

/// The most denied turns one chat keeps. A memory bound far beyond any real run, not a rule: a turn goes earlier only
/// when its producer or its session is gone ([`prune_denied`]).
const DENIED_MAX: usize = 4096;

#[derive(Default)]
struct Chat {
    generation: u64,
    /// Producer folded into the logical ticket generation, monotonically.
    admitted_generation: Option<u64>,
    /// The producer that installed `turn`, when known.
    turn_producer: Option<u64>,
    stopped_by_person: bool,
    /// Only a new person message clears this fence. Scheduled hooks must prove their own turn
    /// each time, so accepting one does not reopen the fenced turn's hooks.
    hook_fence: Option<HookFence>,
    /// The latest runtime-originated scheduled occurrence in this chat.
    scheduled_turn: Option<(String, u64)>,
    /// The generation the person's latest Stop moved the chat to: a message sent at a generation below it was on its
    /// way when that Stop came and does not lift it (`sent`). A later failed or interrupted turn raises `generation`
    /// but not this.
    stop_generation: u64,
    /// The browser Stop remains until a new person turn is accepted, even when a runtime turn
    /// independently clears the ordinary app fence.
    browser_stop_generation: Option<u64>,
    /// The Stop generation whose accepted message most recently reopened the browser.
    browser_lift_generation: Option<u64>,
    /// The last failed or interrupted turn counted, so a turn announced again counts once.
    ended: Option<String>,
    /// The turn the last checked app send started, with the generation it was checked under, until that turn ends,
    /// the person starts a turn of their own, or a Stop takes it.
    started: Option<(String, u64)>,
    /// The chat's latest turn, the generation it started under, and whether it ended: an app send for that turn
    /// (on-demand tools, secret-run completion) is bound to it, so a Stop during the turn also stops what it asks for
    /// later ([`turn_generation`]).
    turn: Option<(String, u64, bool)>,
    /// `session/compact` forwards in flight, which hold the chat's send lock until Vibe answers
    /// (`dispatch_compaction::stop_lock`: the chat's Stop does not wait for them).
    compacting: usize,
    /// Stop commands counted for this chat ([`stopped`]) that have not finished ([`finished`]).
    stopping: usize,
    /// An app ask was open when a currently running Stop fenced this chat.
    had_held_ask: HeldAskAtStop,
    /// While the person's Stop holds: the turns it ends (the turn it named or was pointed at, the chat's running
    /// turn, the turn of the chat's latest card). A late card of one of them closes; at most [`STOPPED_TURNS`].
    stopped_turns: Vec<String>,
    /// Every turn a Stop ended for this chat that a late hook can still name (see [`Denied`]).
    denied: Vec<Denied>,
    /// A stopped child was published without a turn ID. Its hooks stay denied until the stopped
    /// turn is identified and recorded, or the child's session is conclusively removed. Holds
    /// the fence generation, owner session, stopped owner turn used to prove that identity, and
    /// the stopped turn's original producer so later pruning cannot trust a newer server.
    unresolved_child_stop: Option<(u64, String, Option<String>, Option<vw_procmon::ProcessRef>)>,
    /// The latest turn of this chat the event stream itself has shown (`follow_stream`), not the one a send's reply
    /// announced. It only moves forward in the store's order of the chat's turns, and from nothing only to a turn that
    /// is running and was not stopped. A child the stream publishes while this is a turn a Stop ended was spawned by
    /// stopped work.
    stream_turn: Option<String>,
    /// The owner whose stream `deny_stopped_child` judged this chat's publication against, with the owner's
    /// `stop_generation` at that moment, set once a denial or fence was recorded for it or it was judged to belong to
    /// the owner's later work. A subagent of an owner whose stream shows only a stopped turn that was not judged under
    /// that owner and that very Stop is refused: a judgment made before a later Stop of the owner does not carry over.
    judged: Option<(String, u64)>,
    /// The chat the person's Stop named, as opposed to the subagents it reached through that chat.
    aimed: bool,
    /// The named Stop finished and Vibe took it (the turn was interrupted, none was running, or the channel closed):
    /// a turn of this chat other than `stopped_turns` started after it, so it lifts the Stop ([`lift`]).
    settled: bool,
    /// The turn of the chat's latest card: a Stop also ends a turn whose events have not reached the pump yet.
    card_turn: Option<String>,
}

/// The most turns one chat's Stop remembers as stopped (a few per Stop; overlapping Stops add theirs).
const STOPPED_TURNS: usize = 16;

/// Adds `turn` to the turns a Stop ends, once, keeping the newest [`STOPPED_TURNS`].
fn note_turn(turns: &mut Vec<String>, turn: Option<&str>) {
    let Some(turn) = turn.filter(|t| !t.is_empty()) else {
        return;
    };
    if turns.iter().any(|t| t == turn) {
        return;
    }
    if turns.len() == STOPPED_TURNS {
        turns.remove(0);
    }
    turns.push(turn.to_owned());
}

/// The Vibe server process running now: the producer of every turn a Stop ends now.
fn producer_now(shared: &Shared) -> Option<vw_procmon::ProcessRef> {
    process::identity(shared, process::server_pid(shared)?)
}

/// Records a turn a Stop ended, in both lists.
fn note_stopped(chat: &mut Chat, turn: Option<&str>, producer: Option<vw_procmon::ProcessRef>) {
    note_turn(&mut chat.stopped_turns, turn);
    let Some(turn) = turn.filter(|turn| !turn.is_empty()) else {
        return;
    };
    if chat.denied.iter().any(|denied| denied.turn == turn) {
        return;
    }
    if chat.denied.len() == DENIED_MAX {
        chat.denied.remove(0);
    }
    chat.denied.push(Denied {
        turn: turn.to_owned(),
        producer,
    });
}

/// Drops the denied turns of `sessions` whose producer is conclusively gone (the server process that ran them exited, or
/// its pid belongs to another process now, so none of their hooks can still arrive). The process lookups run outside the
/// Stops lock.
fn prune_denied(shared: &Shared, sessions: &[&str]) {
    let ids: Vec<String> = sessions
        .iter()
        .map(|session| shared.channels.canonical(session))
        .collect();
    let producers: Vec<vw_procmon::ProcessRef> = {
        let chats = shared.stops.chats();
        ids.iter()
            .filter_map(|id| chats.get(id))
            .flat_map(|chat| chat.denied.iter().filter_map(|denied| denied.producer))
            .collect()
    };
    // Gone means a confirmed exit or another process under the pid: a reading that could not tell (unreadable) keeps the
    // turns, because forgetting a live server's stopped turn would let its late hook through.
    let gone: Vec<vw_procmon::ProcessRef> = producers
        .into_iter()
        .filter(|producer| {
            matches!(
                process::state(shared, *producer),
                vw_procmon::ProcessState::Replaced | vw_procmon::ProcessState::Exited
            )
        })
        .collect();
    if gone.is_empty() {
        return;
    }
    let mut chats = shared.stops.chats();
    for id in ids {
        if let Some(chat) = chats.get_mut(&id) {
            chat.denied
                .retain(|denied| !denied.producer.is_some_and(|p| gone.contains(&p)));
        }
    }
}

/// Lifts a settled Stop of chat `id` for it and its subagents when `turn` is none of the turns it ended. True when
/// lifted. A subagent stopped on its own keeps its own Stop.
fn lift(shared: &Shared, chats: &mut HashMap<String, Chat>, id: &str, turn: &str) -> bool {
    if !chats.get(id).is_some_and(|chat| {
        chat.stopped_by_person && chat.settled && !chat.stopped_turns.iter().any(|t| t == turn)
    }) {
        return false;
    }
    let family = crate::stop_tree::family(shared, id);
    epoch::lift_family(chats, id, turn, family)
}

/// The Stop generation of every chat this core has seen stopped.
#[derive(Default)]
pub(crate) struct Stops {
    chats: Mutex<HashMap<String, Chat>>,
    /// Serializes browser Stop/resume after the chat decision, so late operations reconcile to
    /// the current decision instead of replaying an older one.
    browser_transition: Mutex<()>,
    /// Woken whenever a `session/compact` forward of any chat starts, so a waiting Stop re-checks at once
    /// (`dispatch_compaction::stop_lock`).
    compaction_started: tokio::sync::Notify,
    /// Woken whenever a chat's generation rises (a Stop, a failed or interrupted turn), a chat is removed or
    /// [`conditions_changed`] runs, so a job waiting in [`until_ended`] re-checks at once.
    ended: tokio::sync::Notify,
    /// Wakes an authenticated hook that overtook its own turn/occurrence notifications or Stop settlement.
    scheduled_hook_changed: tokio::sync::Notify,
    /// A test's script of what the system says about processes (`process::Script`); none in the app.
    #[cfg(test)]
    script: Mutex<Option<process::Script>>,
}

impl Stops {
    /// Whether any chat still remembers a Stop's turn: with none, the stream-order checks have nothing to judge.
    fn any_denied(&self) -> bool {
        self.chats().values().any(|chat| !chat.denied.is_empty())
    }

    // Lock order: Stops -> SessionStore. Admission never takes Stops under the store lock;
    // it only queues its Applied for the pump after unlocking.
    fn chats(&self) -> MutexGuard<'_, HashMap<String, Chat>> {
        self.chats.lock_or_recover()
    }
}

/// A `session/compact` forward of the chat started (`true`) or ended (`false`).
pub(crate) fn note_compaction(shared: &Shared, session: &str, started: bool) {
    let id = shared.channels.canonical(session);
    {
        let mut chats = shared.stops.chats();
        let chat = chats.entry(id).or_default();
        chat.compacting = if started {
            chat.compacting + 1
        } else {
            chat.compacting.saturating_sub(1)
        };
    }
    if started {
        shared.stops.compaction_started.notify_waiters();
    }
}

/// Resolves at the next compaction start of any chat. Enable it before checking [`compacting`]: a start between that
/// check and the wait still wakes it.
pub(crate) fn compaction_started(shared: &Shared) -> tokio::sync::futures::Notified<'_> {
    shared.stops.compaction_started.notified()
}

/// True while a `session/compact` forward of the chat is in flight.
pub(crate) fn compacting(shared: &Shared, session: &str) -> bool {
    let id = shared.channels.canonical(session);
    shared
        .stops
        .chats()
        .get(&id)
        .is_some_and(|c| c.compacting > 0)
}

/// Whether a held app ask was open when this chat's Stop fenced it.
pub(crate) fn had_held_ask_at_stop(shared: &Shared, session: &str) -> bool {
    let id = shared.channels.canonical(session);
    shared
        .stops
        .chats()
        .get(&id)
        .is_some_and(|chat| chat.had_held_ask == HeldAskAtStop::Present)
}

/// Wakes every [`until_ended`] wait to check its conditions again. Called where a job's authority changes without a
/// Stop generation or a chat removal: the person's agent access switch (`agent_access::set`), a chat mode change
/// (`chrome_control::mode_changed`) or load (`sessions`), and a session's tool credentials ending (`session_end`).
pub(crate) fn conditions_changed(shared: &Shared) {
    shared.stops.ended.notify_waiters();
}

/// Resolves once `ended()` is true: a running job's wait for its chat to be stopped, removed or to lose what it
/// runs under (video jobs, secret captures). It checks at once on every generation rise, chat removal and
/// [`conditions_changed`] (registered before each check, so an event between the check and the wait still wakes it);
/// it has no timer. Callers check their conditions again after the job, so a late wake never lets a stale result
/// through.
pub(crate) async fn until_ended(shared: &Shared, ended: impl Fn() -> bool) {
    loop {
        let event = shared.stops.ended.notified();
        tokio::pin!(event);
        event.as_mut().enable();
        if ended() {
            return;
        }
        event.await;
    }
}

/// The chat's current generation.
pub(crate) fn generation(shared: &Shared, session: &str) -> u64 {
    let id = shared.channels.canonical(session);
    let mut chats = shared.stops.chats();
    let current = shared.store.generation_guard();
    let chat = chats.entry(id).or_default();
    epoch::sync(chat, current.generation());
    chat.generation
}

/// A pending browser Stop prevents early turn accounting from reopening browser sessions.
pub(crate) fn begin_browser_turn(shared: &Shared, session: &str) {
    let _transition = shared.stops.browser_transition.lock_or_recover();
    let id = shared.channels.canonical(session);
    if shared
        .stops
        .chats()
        .get(&id)
        .is_some_and(|chat| chat.browser_stop_generation.is_some())
    {
        return;
    }
    crate::browser::turn_started(shared, session);
}

/// Applies a person's Stop using the latest chat decision. A newer accepted message may already
/// have lifted it while Stop was finishing its browser cleanup.
fn stop_browser_if_current(shared: &Shared, session: &str) {
    let _transition = shared.stops.browser_transition.lock_or_recover();
    let id = shared.channels.canonical(session);
    if shared
        .stops
        .chats()
        .get(&id)
        .is_some_and(|chat| chat.browser_stop_generation.is_some())
    {
        crate::browser::stop_for_chat(shared, session);
    }
}

/// Resume may wait for its first Vibe producer. It still loses authority at a person Stop
/// or when a producer it already knew is replaced.
pub(crate) struct ResumeTicket {
    stop_generation: u64,
    producer: Option<u64>,
}

impl ResumeTicket {
    pub(crate) fn same_person_stop(&self, current: &Self) -> bool {
        self.stop_generation == current.stop_generation
    }

    pub(crate) fn still_current(&self, current: &Self) -> bool {
        self.same_person_stop(current)
            && self
                .producer
                .is_none_or(|producer| current.producer == Some(producer))
    }
}

pub(crate) fn resume_ticket(shared: &Shared, session: &str) -> ResumeTicket {
    let id = shared.channels.canonical(session);
    let chats = shared.stops.chats();
    let admitted = shared.store.generation_guard();
    ResumeTicket {
        stop_generation: chats.get(&id).map_or(0, |chat| chat.stop_generation),
        producer: admitted.generation(),
    }
}

/// Holds Stop's chat lock until a carried native approval has been claimed by the Gate.
pub(crate) struct ClaimGenerationGuard<'a> {
    _chats: MutexGuard<'a, HashMap<String, Chat>>,
}

/// A callback claim and the person's Stop cannot pass each other between a check and a claim.
pub(crate) fn claim_generation_guard<'a>(
    shared: &'a Shared,
    session: &str,
    checked: u64,
) -> Result<ClaimGenerationGuard<'a>, GateError> {
    let id = shared.channels.canonical(session);
    let mut chats = shared.stops.chats();
    let current = shared.store.generation_guard();
    let chat = chats.entry(id).or_default();
    epoch::sync(chat, current.generation());
    if chat.generation != checked {
        return Err(GateError::Denied {
            method: "callback/result".into(),
            reason: DenyReason::Stopped,
        });
    }
    Ok(ClaimGenerationGuard { _chats: chats })
}

/// The top of `Core::execute`: a Stop command (`interruptTurn`, a raw `turn/interrupt` call, `stopSession`) counts
/// as soon as it arrives, before it waits for the chat's send lock or its session lease.
pub(crate) fn requested(shared: &Shared, command: &Command) -> Vec<String> {
    if stale_interrupt::is_stale(shared, command) {
        return Vec::new();
    }
    let session = match command {
        Command::InterruptTurn { session_id, .. } | Command::StopSession { session_id } => {
            Some(session_id.as_str())
        }
        Command::Call { method, params, .. } if method == "turn/interrupt" => {
            params["sessionId"].as_str()
        }
        _ => None,
    };
    let sessions = session.map_or_else(Vec::new, |session| {
        crate::stop_tree::family(shared, session)
    });
    for id in &sessions {
        if let Some(requests) = &shared.model_requests {
            requests.stop(&shared.channels.canonical(id));
        }
        stopped(shared, id);
    }
    if let Some(session) = session {
        let expected = match command {
            Command::InterruptTurn {
                expected_turn_id, ..
            } => Some(expected_turn_id.as_str()),
            Command::Call { params, .. } => params["expectedTurnId"].as_str(),
            _ => None,
        };
        aim(shared, session, expected);
    }
    sessions
}

/// The chat a person's Stop names (its subagents are marked by [`stopped`] only), with the turn it names.
pub(crate) fn aim(shared: &Shared, session: &str, turn: Option<&str>) {
    let id = shared.channels.canonical(session);
    let producer = producer_now(shared);
    let mut chats = shared.stops.chats();
    let chat = chats.entry(id).or_default();
    chat.aimed = true;
    note_stopped(chat, turn, producer);
}

/// A turn a running Stop interrupts (the turn its interrupt names after [`checked_send::retarget`], the root's active
/// turn when the chat is stopped as a whole, a subagent's turn): its late cards close too.
pub(crate) fn ends_turn(shared: &Shared, session: &str, turn: &str) {
    let id = shared.channels.canonical(session);
    let producer = producer_now(shared);
    if let Some(chat) = shared.stops.chats().get_mut(&id)
        && chat.stopping > 0
    {
        note_stopped(chat, Some(turn), producer);
    }
}

/// Invalidate earlier decisions immediately and stop protected-change work.
pub(crate) fn stopped(shared: &Shared, session: &str) {
    let id = shared.channels.canonical(session);
    let producer = producer_now(shared);
    prune_denied(shared, &[session, &id]);
    let held_ask = shared.asks.list().iter().any(|ask| {
        ask.session.as_deref() == Some(session) || ask.session.as_deref() == Some(id.as_str())
    });
    // Fence late helper replies before browser cleanup can wait on its own locks.
    {
        let mut chats = shared.stops.chats();
        let admitted = shared.store.generation_guard();
        let active = admitted.view(&id).and_then(|view| {
            view.state["session"]["status"]["activeTurnId"]
                .as_str()
                .map(str::to_owned)
        });
        let chat = chats.entry(id.clone()).or_default();
        epoch::sync(chat, admitted.generation());
        chat.generation += 1;
        if !chat.stopped_by_person {
            chat.stopped_turns.clear();
        }
        chat.stopped_by_person = true;
        chat.hook_fence = Some(HookFence::Unsettled(chat.generation));
        chat.stop_generation = chat.generation;
        chat.browser_stop_generation = Some(chat.stop_generation);
        chat.stopping += 1;
        if held_ask {
            chat.had_held_ask = HeldAskAtStop::Present;
        }
        chat.aimed = false;
        chat.settled = false;
        let superseded = chat.turn_producer.is_some_and(|producer| {
            admitted
                .generation()
                .is_some_and(|current| producer < current)
        });
        let latest = (!superseded)
            .then(|| chat.turn.as_ref().map(|(turn, _, _)| turn.clone()))
            .flatten();
        let started = chat.started.as_ref().map(|(turn, _)| turn.clone());
        let active =
            active.filter(|turn| !stale_interrupt::superseded(chat, admitted.generation(), turn));
        let card = chat
            .card_turn
            .as_ref()
            .filter(|card| {
                !superseded || chat.turn.as_ref().is_none_or(|(turn, _, _)| turn != *card)
            })
            .cloned();
        for turn in [active, latest, started, card] {
            note_stopped(chat, turn.as_deref(), producer);
        }
    }
    shared.stops.ended.notify_waiters();
    shared.stops.scheduled_hook_changed.notify_waiters();
    // A held app prompt can keep Vibe's turn/interrupt waiting on the tool it asked for. The generation fence
    // above rejects any late approval before this wake-up can resume that tool; only this chat's asks are settled.
    shared
        .asks
        .cancel_session(Some(session), "the turn was stopped");
    if id != session {
        shared
            .asks
            .cancel_session(Some(&id), "the turn was stopped");
    }
    // A paused call waiting for the person never runs after Stop.
    shared.paused_tools.stop_chat(session);
    shared.paused_tools.stop_chat(&id);
    crate::chrome_control::stop_chat(shared, session);
    stop_browser_if_current(shared, session);
    if id != session {
        crate::chrome_control::stop_chat(shared, &id);
        stop_browser_if_current(shared, &id);
    }
    crate::protected_changes::stop(shared, session);
    if id != session {
        crate::protected_changes::stop(shared, &id);
    }
}

/// Settle any remaining prompts after the existing runtime Stop operation has returned. `took`: Vibe took the Stop
/// ([`took`]); then a later turn of the named chat lifts it ([`lift`]). A Stop Vibe refused holds until the person's
/// next message.
pub(crate) fn finished(shared: &Shared, sessions: &[String], took: bool) {
    for session in sessions {
        let id = shared.channels.canonical(session);
        let stopped = {
            let mut chats = shared.stops.chats();
            let chat = chats.entry(id.clone()).or_default();
            chat.stopping = chat.stopping.saturating_sub(1);
            if chat.stopping == 0 {
                chat.had_held_ask = HeldAskAtStop::None;
                if let Some(fence) = &mut chat.hook_fence {
                    let settled = matches!(fence, HookFence::Settled(_))
                        || (chat.aimed && chat.stopped_by_person);
                    fence.set_settled(took && settled);
                }
            }
            // A turn that started after Vibe took the interrupt is a new one (a due loop starts as soon as the chat
            // is idle), so nothing seen since is added to the stopped turns.
            chat.aimed &= took && chat.stopped_by_person;
            chat.settled = chat.aimed && chat.stopping == 0;
            chat.stopped_by_person
        };
        // A new turn already lifted the Stop (`taken`): the cards open now are that turn's.
        if !stopped {
            continue;
        }
        shared
            .asks
            .cancel_session(Some(session), "the turn was stopped");
        if id != *session {
            shared
                .asks
                .cancel_session(Some(&id), "the turn was stopped");
        }
    }
    shared.stops.scheduled_hook_changed.notify_waiters();
}

/// Whether Vibe took a Stop command (`stopping`: the chats it counted, [`requested`]): it answered, or no turn was
/// running any more and the chat has no subagents (that answer skips stopping them).
pub(crate) fn took<T>(result: &Result<T, CoreError>, stopping: &[String]) -> bool {
    match result {
        Ok(_) => true,
        Err(error) => {
            stopping.len() <= 1
                && error.server_code.as_deref() == Some("conflict")
                && matches!(
                    error.message.as_str(),
                    "turn/interrupt failed: No active turn (conflict)"
                        | "session/subagents/interrupt failed: No active turn (conflict)"
                )
        }
    }
}

/// Vibe took the interrupt of the chat the person's Stop named and its subagents were stopped: from now on a turn
/// of the chat other than the stopped ones is new, even before the Stop command returns.
pub(crate) fn taken(shared: &Shared, session: &str) {
    let id = shared.channels.canonical(session);
    if let Some(chat) = shared.stops.chats().get_mut(&id)
        && chat.stopped_by_person
        && chat.aimed
        && chat.stopping <= 1
    {
        chat.settled = true;
        if let Some(fence) = &mut chat.hook_fence {
            fence.set_settled(true);
        }
    }
    shared.stops.scheduled_hook_changed.notify_waiters();
}

/// A card of `turn` registered for `session` (`stop_tree::cancel_late`, before it decides): a card of a turn other
/// than the ones the chat's settled Stop ended lifts that Stop; the turn is remembered for the chat's next Stop.
pub(crate) fn card(shared: &Shared, session: &str, turn: Option<&str>) {
    let Some(turn) = turn.filter(|t| !t.is_empty()) else {
        return;
    };
    let id = shared.channels.canonical(session);
    let mut chats = shared.stops.chats();
    lift(shared, &mut chats, &id, turn);
    chats.entry(id).or_default().card_turn = Some(turn.to_owned());
}

/// Native callbacks racing a personal Stop must be cancelled, including a newly registered child.
pub(crate) fn personally_stopped(shared: &Shared, session: &str) -> bool {
    shared
        .stops
        .chats()
        .get(&shared.channels.canonical(session))
        .is_some_and(|c| c.stopped_by_person)
}

/// A test's script of the system: the Vibe server it runs (`None`: no server and no guard) and what the system says about
/// a recorded process.
#[cfg(test)]
pub(crate) fn script_processes(
    shared: &Shared,
    server: Option<vw_procmon::ProcessRef>,
    state: fn(vw_procmon::ProcessRef) -> vw_procmon::ProcessState,
) {
    *shared.stops.script.lock().unwrap() = Some(process::Script { server, state });
}

/// A test's denied turn with the producer it names (the live process, or one that is gone).
#[cfg(test)]
fn deny_for_test(
    shared: &Shared,
    session: &str,
    turn: &str,
    producer: Option<vw_procmon::ProcessRef>,
) {
    let id = shared.channels.canonical(session);
    note_stopped(
        shared.stops.chats().entry(id).or_default(),
        Some(turn),
        producer,
    );
}

/// The denied turns kept for `session`, oldest first.
#[cfg(test)]
fn denied_for_test(shared: &Shared, session: &str) -> Vec<String> {
    let id = shared.channels.canonical(session);
    shared.stops.chats().get(&id).map_or_else(Vec::new, |chat| {
        chat.denied.iter().map(|d| d.turn.clone()).collect()
    })
}

#[cfg(test)]
#[path = "stops_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "stops_wait_tests.rs"]
mod wait_tests;

#[cfg(test)]
#[path = "stops_turn_tests.rs"]
mod turn_tests;

#[cfg(test)]
#[path = "stops_hook_turn_tests.rs"]
mod hook_turn_tests;

#[cfg(test)]
#[path = "stops_browser_tests.rs"]
mod browser_tests;

#[cfg(test)]
#[path = "stops_hook_child_tests.rs"]
mod hook_child_tests;

#[cfg(all(test, unix))]
#[path = "stops_pending_resume_tests.rs"]
mod pending_resume_tests;
