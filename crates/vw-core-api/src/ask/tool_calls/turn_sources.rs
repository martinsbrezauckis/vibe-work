//! Synchronise observed rule sources before an attached chat's next turn.
use super::{LockRecover, explicit_rules, person_policy};
use crate::{Core, CoreError, ErrorCode, Origin};
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Snapshot {
    context: explicit_rules::Context,
    revisions: Vec<explicit_rules::Revision>,
}

pub(super) async fn sample(core: &Core, id: &str) -> Result<Option<Snapshot>, CoreError> {
    let Some(tools) = core.shared.agent_tools.clone() else {
        return Ok(None);
    };
    let context = person_policy::person_context(&core.shared, id, id);
    let lookup = context.clone();
    // Parsing failures still return their revisions: Vibe supplies the existing config diagnosis on reload.
    let revisions = tokio::task::spawn_blocking(move || {
        tools.tool_asks.rules.lock_or_recover().read(&lookup).1
    })
    .await
    .map_err(|error| {
        CoreError::new(ErrorCode::Internal, error.to_string()).with_method("turn/start")
    })?;
    if core.shared.ask_grants.advance_revisions(&revisions) {
        core.shared.emit(super::super::grants::event(&core.shared));
    }
    Ok(Some(Snapshot { context, revisions }))
}

impl Core {
    pub(crate) async fn refresh_turn_sources(
        &self,
        origin: Origin,
        method: &str,
        params: &Value,
        stop: Option<u64>,
        mut held: Option<OwnedMutexGuard<()>>,
    ) -> Result<Option<OwnedMutexGuard<()>>, CoreError> {
        let Some(id) = params["sessionId"]
            .as_str()
            .filter(|_| method == "turn/start")
        else {
            return Ok(held);
        };
        if !self.shared.channels.has_channel(id) {
            return Ok(held);
        }
        let checked = stop.or_else(|| Some(crate::stops::generation(&self.shared, id)));
        for pass in 0..=2 {
            crate::stops::still(&self.shared, checked, method, params)?;
            let Some(mut before) = sample(self, id).await? else {
                return Ok(held);
            };
            let Some(calls) = super::calls(&self.shared) else {
                return Ok(held);
            };
            let previous = calls.turn_sources.lock_or_recover().get(id).cloned();
            if previous.as_ref().is_none_or(|old| old == &before) {
                calls
                    .turn_sources
                    .lock_or_recover()
                    .insert(id.to_owned(), before);
                return Ok(held);
            }
            if pass == 2 {
                let mut error = CoreError::new(
                    ErrorCode::ServerUnavailable,
                    vw_vocabulary::texts::RULE_SOURCES_CHANGED,
                )
                .with_method(method);
                error.server_code = Some("ruleSourcesChanged".into());
                return Err(error);
            }
            let cache = vw_agent_tools::folders::resolve(
                &before.context.home.join("managed_config_cache.json"),
            )
            .ok();
            // Instruction refresh precedes this comparison. Changed sampled revisions require a normal reload
            // (about 150ms on pinned 3.1.5); failure refuses this Send without acknowledging the change.
            drop(held);
            Box::pin(self.forward(
                origin,
                "config/reload",
                json!({"sessionId":id,"reloadRuntime":true}),
                None,
            ))
            .await?;
            held = self.plugin_refresh_lock(method, params, checked).await?;
            crate::stops::still(&self.shared, checked, method, params)?;
            if let Some(after) = sample(self, id).await? {
                // Vibe's store_cached_managed_config writes this cache during reload. Acknowledge only its
                // post-reload file revision; bindings and every other source must survive the next check.
                for revision in &mut before.revisions {
                    if matches!(&revision.source, explicit_rules::Source::File(path) if Some(path) == cache.as_ref())
                        && let Some(updated) =
                            after.revisions.iter().find(|r| r.source == revision.source)
                    {
                        revision.number = updated.number;
                    }
                }
            }
            calls
                .turn_sources
                .lock_or_recover()
                .insert(id.to_owned(), before);
        }
        unreachable!("bounded rule reload always returns")
    }
}
