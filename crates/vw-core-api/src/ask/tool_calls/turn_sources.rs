//! Synchronise observed rule sources before dispatching new work on an attached chat.
use super::{LockRecover, explicit_rules, person_policy};
use crate::{Core, CoreError, ErrorCode, Origin};
use serde_json::{Value, json};
use tokio::sync::OwnedMutexGuard;
use vw_gate::ConfirmationToken;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Snapshot {
    context: explicit_rules::Context,
    revisions: Vec<explicit_rules::Revision>,
    channel: Option<crate::channels::ChannelKey>,
}

fn changed(method: &str) -> CoreError {
    let mut error = CoreError::new(
        ErrorCode::ServerUnavailable,
        vw_vocabulary::texts::RULE_SOURCES_CHANGED,
    )
    .with_method(method);
    error.server_code = Some("ruleSourcesChanged".into());
    error
}

pub(super) async fn sample(core: &Core, id: &str) -> Result<Option<Snapshot>, CoreError> {
    let Some(tools) = core.shared.agent_tools.clone() else {
        return Ok(None);
    };
    let channel = core.shared.channels.key_of(id);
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
    Ok(Some(Snapshot {
        context,
        revisions,
        channel,
    }))
}

impl Core {
    pub(crate) async fn refresh_turn_sources(
        &self,
        origin: Origin,
        method: &str,
        params: &Value,
        stop: Option<u64>,
        token: Option<&ConfirmationToken>,
        mut held: Option<OwnedMutexGuard<()>>,
    ) -> Result<Option<OwnedMutexGuard<()>>, CoreError> {
        let Some(id) = params["sessionId"]
            .as_str()
            .filter(|_| crate::instructions_refresh::sends_work(method))
        else {
            return Ok(held);
        };
        if !self.shared.channels.has_channel(id) {
            return Ok(held);
        }
        let checked = stop.or_else(|| Some(crate::stops::generation(&self.shared, id)));
        for pass in 0..=2 {
            crate::stops::still(&self.shared, checked, method, params)?;
            let Some(mut before) = sample(self, id)
                .await
                .map_err(|error| error.with_method(method))?
            else {
                return Ok(held);
            };
            crate::stops::still(&self.shared, checked, method, params)?;
            if before.channel.is_none() || before.channel != self.shared.channels.key_of(id) {
                return Err(changed(method));
            }
            let Some(calls) = super::calls(&self.shared) else {
                return Ok(held);
            };
            let previous = calls.turn_sources.lock_or_recover().get(id).cloned();
            // A saved runtime may keep older rules even on its first Send in this core.
            // Only a known unused chat can trust Vibe to build its runtime from the files at first use.
            if previous.as_ref() == Some(&before)
                || (previous.is_none() && self.shared.plugin_refresh.unstarted(&self.shared, id))
            {
                calls
                    .turn_sources
                    .lock_or_recover()
                    .insert(id.to_owned(), before);
                return Ok(held);
            }
            if pass == 2 {
                return Err(changed(method));
            }
            let cache = vw_agent_tools::folders::resolve(
                &before.context.home.join("managed_config_cache.json"),
            )
            .ok();
            // A guarded reload must succeed before this work can use the attached runtime.
            self.shared
                .gate
                .check(method, params, token)
                .map_err(|error| CoreError::from_gate(method, &error))?;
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
            let Some(after) = sample(self, id)
                .await
                .map_err(|error| error.with_method(method))?
            else {
                return Ok(held);
            };
            if before.channel != after.channel || after.channel != self.shared.channels.key_of(id) {
                continue;
            }
            // Vibe writes the managed-config cache during reload. Acknowledge only that
            // post-reload revision; bindings and every other source must survive the next check.
            for revision in &mut before.revisions {
                if matches!(&revision.source, explicit_rules::Source::File(path) if Some(path) == cache.as_ref())
                    && let Some(updated) =
                        after.revisions.iter().find(|r| r.source == revision.source)
                {
                    revision.number = updated.number;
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
