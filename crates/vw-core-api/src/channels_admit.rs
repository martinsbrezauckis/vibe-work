//! The last registry check of a project's command servers, before handing a request to its connection.
//!
//! Vibe reads the project's `.vibe` files itself, after the request arrives, when the request opens a runtime
//! (`session/start`, `continue`, `resume`, `fork`) or re-reads files into one (`config/reload`, the MCP refreshes,
//! `plugin/reload`, a trust decision). Registry waits include the plugin sweep, the chat's channel lock and
//! the channel's own open. An earlier check cannot see a command server another chat or
//! program adds in that time, so these requests are checked once more after the registry's last wait.
//! No registry wait follows the check before the connection hand-off. The connection can still wait for an
//! in-flight permit or its outbound queue, and Vibe reads the files after receiving the request.
//!
//! Depends on `project_mcp` (the check itself) and the core, which `core_start` hands over once it exists.
//! Called by `channels_requests` and `channels_resume` before each hand-off of a gated request; `admit_tests` counts the
//! registry's raw writes, so a new one has to be decided on purpose.
//! Invariants:
//! - A refused request is not written. A channel this request just opened is closed again; nothing else was
//!   taken here, and no other chat's channel and no server process is touched.
//! - A core that is gone or never handed over refuses the request as unchecked, never lets it through.
//! - The earlier checks stay as early refusals before side effects; this one follows the registry's waits. In `reattach_session`
//!   they come before the wait for the old chat's lease and before the token, the model hold and the folder
//!   capture exist: a model hold that is dropped unreleased leaves the chat's model requests refused until its
//!   next reopen (`vw-keyproxy` `resume.rs`, `Hold`). In `dispatch_forward` they come before the confirmation
//!   dialogs, the review baseline, the persisted input and the reopen.
use std::sync::{Arc, OnceLock, Weak};

use serde_json::Value;

use super::{Channels, Connection, RpcError, local_error};

/// Every method whose request makes Vibe read the project's command servers from disk, from the pinned Vibe 3.1.5
/// source: the ones that open a runtime and the ones that re-read files into one. The one list
/// the product uses; `admit_tests` compares it with its own table of Vibe's methods, so a method missing here fails.
///
/// Every other method is answered from the config the runtime already holds, so it needs no check here: the
/// turn methods, `session/history/clear` and `session/rewind` (they derive from the source's own runtime),
/// MCP add, toggle, remove and login (they re-read only the user's file), `config/write` and the reads.
pub(crate) const READING_METHODS: [&str; 9] = [
    "session/start",
    "session/continue",
    "session/resume",
    "session/fork",
    "config/reload",
    "mcp_catalog/refresh",
    "mcp/refresh",
    "plugin/reload",
    "workspace/trust/decision",
];

/// Whether Vibe reads the project's command servers from disk because of this request.
pub(super) fn reads_project_commands(method: &str) -> bool {
    READING_METHODS.contains(&method)
}

/// The core a registry checks against, set once.
#[derive(Default)]
pub(super) struct Link(OnceLock<Weak<crate::core::Shared>>);

impl Channels {
    /// Recheck a steer's captured channel and turn after transport capacity waits. This
    /// authorizes queue commitment only; the writer can await the OS afterwards.
    pub(super) fn with_steer_check<'a>(
        &self,
        method: &'a str,
        params: &Value,
        incoming: Option<vw_rpc::CommitCheck<'a>>,
    ) -> Result<Option<vw_rpc::CommitCheck<'a>>, RpcError> {
        if method != "turn/steer" {
            return Ok(incoming);
        }
        let shared = self
            .admission_core()
            .ok_or_else(|| local_error(method, crate::stops::stale_steer()))?;
        let Some(captured) = crate::stops::SteerAdmission::capture(&shared, method, params)
            .map_err(|error| local_error(method, error))?
        else {
            return Ok(incoming);
        };
        Ok(Some(Box::new(move |commit| {
            captured
                .check(&shared)
                .map_err(|error| local_error(method, error))?;
            // All snapshot locks have ended before another owner's check or the enqueue.
            if let Some(check) = incoming {
                check(commit)
            } else {
                commit();
                Ok(())
            }
        })))
    }

    /// Hands the registry the core it checks against (see `Link`). Weak, because the core owns the registry.
    pub(crate) fn bind_last_admit(&self, shared: Weak<crate::core::Shared>) {
        let _ = self.admit_core.0.set(shared);
    }

    pub(super) fn admission_core(&self) -> Option<Arc<crate::core::Shared>> {
        self.admit_core.0.get().and_then(Weak::upgrade)
    }

    /// The last registry check before handing off `method`. `Ok` for a method Vibe does not read the project for.
    ///
    /// # Errors
    /// The project check's refusal, or "cannot be checked" when no core is bound or it is closing. Carried as
    /// `RpcError::Local`, so the caller gets the core's own error and no server answer is faked.
    pub(super) async fn admit_write(&self, method: &str, params: &Value) -> Result<(), RpcError> {
        if !reads_project_commands(method) {
            return Ok(());
        }
        let Some(shared) = self.admission_core() else {
            return Err(local_error(method, crate::project_mcp::unchecked(method)));
        };
        // Boxed: the check may read an unlisted chat through the gate, which comes back to this registry.
        Box::pin(crate::project_mcp::admit(&shared, method, params))
            .await
            .map_err(|error| local_error(method, error))
    }

    /// [`Self::admit_write`] on a channel this request opened itself: a refusal closes it before returning.
    /// The channel has attached no session and holds no request, so Vibe's close has nothing to interrupt
    /// (`vw-rpc` `close.rs`, `stop_attached`) and ends only this channel, the way every failed resume does.
    /// The producer boundary (`admit_generation`, the generation this channel was opened under) is checked right
    /// after the project, inside the same refusal, so that no wait sits between the last check and the hand-off.
    pub(super) async fn admit_opened(
        &self,
        conn: &Connection,
        generation: u64,
        method: &str,
        params: &Value,
    ) -> Result<(), RpcError> {
        let checked = match self.admit_write(method, params).await {
            Ok(()) => self.admit_generation(generation, method),
            Err(error) => Err(error),
        };
        if let Err(error) = checked {
            conn.close_input().await;
            return Err(error);
        }
        Ok(())
    }
}
