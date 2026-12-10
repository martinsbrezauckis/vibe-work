//! Authenticated hook admission: the exact scheduled turn after a settled Stop, and, for every hook, the turn it belongs to
//! (a hook of a turn a Stop ended is refused even after the next message lifted the fence).
//! Depends on Vibe's managed-hook projection, producer identity and the admitted session state.

use super::{HookFence, STOPPED_HOOK, Shared, Value, hook_ticket, hook_ticket_still};

/// One pre-tool check's authority, held across permission waits and receipt preparation.
pub(crate) struct HookAdmission {
    source: String,
    owner: String,
    generations: (u64, u64),
    scheduled: Option<ScheduledHook>,
}

/// The turn a hook's payload names and the process that says it produced the payload.
struct TurnClaim {
    turn: String,
    producer: vw_procmon::ProcessRef,
}

impl TurnClaim {
    fn parse(supplied: &Value) -> Option<Self> {
        let turn = supplied["turnId"]
            .as_str()
            .filter(|turn| !turn.is_empty() && turn.len() <= 256)?;
        let pid = u32::try_from(supplied["pid"].as_u64()?).ok()?;
        Some(Self {
            turn: turn.to_owned(),
            producer: vw_procmon::ProcessRef {
                pid,
                start: vw_procmon::StartToken(supplied["startToken"].as_u64()?),
            },
        })
    }
}

/// The Vibe turn a hook's payload names (`vw_hook_turn`, added by the managed hook guard from Vibe's own turn context),
/// when the process that produced the payload is Vibe's own server. The usual producer is the server itself, which one
/// process-identity lookup proves; a producer below it takes the full ownership check.
async fn proven_turn(shared: &Shared, payload: &Value) -> Option<String> {
    let claim = TurnClaim::parse(&payload["vw_hook_turn"])?;
    let leader_pid = super::process::server_pid(shared)?;
    if claim.producer.pid == leader_pid {
        let proven = super::process::guard_installed(shared)
            && super::process::identity(shared, leader_pid) == Some(claim.producer);
        return proven.then_some(claim.turn);
    }
    let leader = super::process::identity(shared, leader_pid)?;
    prove_producer(shared, claim.producer, leader)
        .await
        .ok()
        .map(|()| claim.turn)
}

impl HookAdmission {
    /// Admits one hook. Every tool's hook is held to the turn it belongs to: a hook whose proven turn is one the
    /// person's Stop ended is refused (the fence lifts with the next message, so this is what keeps the stopped
    /// turn's late calls out), and so is a hook that cannot prove its turn while a Stop of the chat is remembered.
    pub(crate) async fn admit(
        shared: &Shared,
        source: &str,
        owner: &str,
        payload: &Value,
    ) -> Result<Self, String> {
        let turn = proven_turn(shared, payload).await;
        let (generations, scheduled) = match hook_ticket(shared, source, owner) {
            Ok(ticket) => (ticket, None),
            Err(error) if !source.is_empty() && source == owner => {
                let scheduled = ScheduledHook::capture(shared, source, &payload["vw_hook_turn"])
                    .ok_or(error)?;
                scheduled.prove_producer(shared).await?;
                let generation = scheduled.await_active(shared, source).await?;
                ((generation, generation), Some(scheduled))
            }
            Err(error) => return Err(error),
        };
        if super::hook_turn_denied(shared, source, owner, turn.as_deref()) {
            return Err(STOPPED_HOOK.into());
        }
        Ok(Self {
            source: source.to_owned(),
            owner: owner.to_owned(),
            generations,
            scheduled,
        })
    }

    pub(crate) fn check(&self, shared: &Shared) -> Result<(), String> {
        if let Some(scheduled) = &self.scheduled {
            if scheduled.active_generation(shared, &self.source)? != Some(self.generations.0) {
                return Err(STOPPED_HOOK.into());
            }
            return Ok(());
        }
        hook_ticket_still(shared, &self.source, &self.owner, self.generations)
    }

    /// Receipt preparation can wait internally. Check before it can continue after a pending poll.
    pub(crate) async fn during<F: std::future::Future>(
        &self,
        shared: &Shared,
        work: F,
    ) -> Result<F::Output, String> {
        tokio::pin!(work);
        std::future::poll_fn(|cx| {
            if let Err(error) = self.check(shared) {
                return std::task::Poll::Ready(Err(error));
            }
            work.as_mut().poll(cx).map(Ok)
        })
        .await
    }
}

/// Proves that `producer` is Vibe's own server (the leader the supervisor started, or a process it owns), with the
/// managed hook guard installed.
async fn prove_producer(
    shared: &Shared,
    producer: vw_procmon::ProcessRef,
    leader: vw_procmon::ProcessRef,
) -> Result<(), String> {
    if !shared.supervisor.mcp_refresh_guard_installed()
        || vw_procmon::identity(producer.pid) != Some(producer)
    {
        return Err(STOPPED_HOOK.into());
    }
    if producer == leader {
        return Ok(());
    }
    let program = shared.supervisor.program();
    let launchers = shared.supervisor.launcher_programs();
    let adapter = shared.supervisor.adapter_path();
    let (producer, leader) = (producer.pid, leader.pid);
    if tokio::task::spawn_blocking(move || {
        crate::own_server::is_server(producer, leader, &program, &launchers, &adapter, true)
    })
    .await
    .unwrap_or(false)
    {
        Ok(())
    } else {
        Err(STOPPED_HOOK.into())
    }
}

struct ScheduledHook {
    turn: String,
    producer: vw_procmon::ProcessRef,
    leader: vw_procmon::ProcessRef,
    channel: crate::channels::ChannelKey,
    person_stop: u64,
}

impl ScheduledHook {
    fn capture(shared: &Shared, id: &str, supplied: &Value) -> Option<Self> {
        let turn = supplied["turnId"]
            .as_str()
            .filter(|turn| !turn.is_empty() && turn.len() <= 256)?;
        let pid = u32::try_from(supplied["pid"].as_u64()?).ok()?;
        let producer = vw_procmon::ProcessRef {
            pid,
            start: vw_procmon::StartToken(supplied["startToken"].as_u64()?),
        };
        let leader = vw_procmon::identity(shared.supervisor.server_pid()?)?;
        let channel = shared.channels.key_of(id)?;
        let person_stop = shared.stops.chats().get(id)?.hook_fence?.generation();
        Some(Self {
            turn: turn.to_owned(),
            producer,
            leader,
            channel,
            person_stop,
        })
    }

    async fn prove_producer(&self, shared: &Shared) -> Result<(), String> {
        prove_producer(shared, self.producer, self.leader).await
    }

    fn active_generation(&self, shared: &Shared, id: &str) -> Result<Option<u64>, String> {
        if shared.channels.canonical(id) != id
            || shared.channels.key_of(id) != Some(self.channel)
            || shared.supervisor.server_pid() != Some(self.leader.pid)
            || vw_procmon::identity(self.leader.pid) != Some(self.leader)
            || vw_procmon::identity(self.producer.pid) != Some(self.producer)
            || shared
                .supervisor
                .current_tagged()
                .map(|(_, generation)| generation)
                != Some(self.channel.0)
        {
            return Err(STOPPED_HOOK.into());
        }
        let chats = shared.stops.chats();
        let current = shared.store.generation_guard();
        let chat = chats.get(id).ok_or(STOPPED_HOOK)?;
        if current.generation() != Some(self.channel.0)
            || chat.hook_fence.map(HookFence::generation) != Some(self.person_stop)
            || chat.stopped_turns.contains(&self.turn)
        {
            return Err(STOPPED_HOOK.into());
        }
        if chat.hook_fence != Some(HookFence::Settled(self.person_stop))
            || chat.stopping != 0
            || !chat
                .scheduled_turn
                .as_ref()
                .is_some_and(|(turn, producer)| turn == &self.turn && *producer == self.channel.0)
            || !current.view(id).is_some_and(|view| {
                view.turn_generations.get(&self.turn) == Some(&self.channel.0)
                    && view.state["session"]["status"]["activeTurnId"].as_str() == Some(&self.turn)
            })
        {
            return Ok(None);
        }
        Ok(Some(chat.generation))
    }

    async fn await_active(&self, shared: &Shared, id: &str) -> Result<u64, String> {
        // The local hook socket may overtake the turn's notifications on the app's channel.
        // Give that exact turn a bounded chance to appear; never admit without the evidence.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let changed = shared.stops.scheduled_hook_changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if let Some(generation) = self.active_generation(shared, id)? {
                    return Ok(generation);
                }
                changed.await;
            }
        })
        .await
        .unwrap_or_else(|_| Err(STOPPED_HOOK.into()))
    }
}

/// Record the marker from the runtime's live scheduled-turn path, never from a history reload.
pub(super) fn observe_schedule(
    shared: &Shared,
    session_id: &str,
    entry: &Value,
    producer: Option<u64>,
) {
    let Some((turn, producer)) = entry["turnId"].as_str().zip(producer) else {
        return;
    };
    let is_marker = entry["type"] == "notice"
        && entry["sessionId"].as_str() == Some(session_id)
        && entry["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("scheduled-loop-"))
            == Some(turn)
        && entry
            .get("detail")
            .or_else(|| entry.get("details"))
            .is_some_and(|detail| {
                detail["kind"] == "scheduled_loop_fired"
                    && detail["loopId"].as_str().is_some_and(|id| !id.is_empty())
            });
    if is_marker {
        let id = shared.channels.canonical(session_id);
        let mut chats = shared.stops.chats();
        let current = shared.store.generation_guard();
        if Some(producer) == current.generation() {
            chats.entry(id).or_default().scheduled_turn = Some((turn.to_owned(), producer));
            shared.stops.scheduled_hook_changed.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn a_live_schedule_marker_still_needs_an_authenticated_hook_turn() {
        let core = crate::offline_core::start("scheduled-hook-marker").await;
        let shared = &core.shared;
        let id = "chat";
        let _ = shared.store.advance_generation(2).unwrap();
        super::super::stopped(shared, id);
        super::super::aim(shared, id, Some("old-turn"));
        super::super::finished(shared, &[id.to_owned()], true);
        let marker = json!({
            "type":"notice", "id":"scheduled-loop-new-turn", "sessionId":id, "turnId":"new-turn",
            "detail":{"kind":"scheduled_loop_fired","loopId":"loop"}
        });

        observe_schedule(shared, id, &marker, Some(1));
        assert!(shared.stops.chats()[id].scheduled_turn.is_none());
        observe_schedule(shared, "different-chat", &marker, Some(2));
        assert!(!shared.stops.chats().contains_key("different-chat"));
        observe_schedule(shared, id, &marker, Some(2));
        assert_eq!(
            shared.stops.chats()[id].scheduled_turn,
            Some(("new-turn".to_owned(), 2))
        );
        let result = HookAdmission::admit(
            shared,
            id,
            id,
            &json!({"tool_input":{"vw_hook_turn":{"turnId":"new-turn"}}}),
        )
        .await;
        assert_eq!(result.err().as_deref(), Some(STOPPED_HOOK));
        core.shutdown().await;
    }

    #[tokio::test]
    async fn each_person_stop_has_its_own_settlement() {
        let core = crate::offline_core::start("scheduled-hook-stop-again").await;
        let shared = &core.shared;
        let id = "chat";
        let scope = [id.to_owned()];
        super::super::stopped(shared, id);
        super::super::aim(shared, id, Some("first-turn"));
        super::super::finished(shared, &scope, true);
        let first = shared.stops.chats()[id].hook_fence.unwrap().generation();
        assert!(shared.stops.chats()[id].hook_fence == Some(HookFence::Settled(first)));

        super::super::stopped(shared, id);
        super::super::aim(shared, id, Some("second-turn"));
        super::super::finished(shared, &scope, false);
        let second = shared.stops.chats()[id].hook_fence.unwrap().generation();
        assert!(second > first);
        assert!(shared.stops.chats()[id].hook_fence == Some(HookFence::Unsettled(second)));
        core.shutdown().await;
    }
}
