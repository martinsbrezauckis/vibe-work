//! Vault-key resolution and process lifetime for MCP servers.
//! Depends on the parent's checked key path (`mcp_keys_gate`), grant counters and key proxy; called at core start/stop.
//! Values stay in the outgoing request. Every request reads the key only through the gate, which checks current
//! authority and binding state before and after the read. A request to a server without a grant may first wait for
//! the person's answer to the first-use dialog (`mcp_keys_first_use`).
use crate::core::Shared;
use crate::{CoreError, CoreEvent, ErrorCode};
use std::future::Future;
use std::sync::{Arc, Weak};
use tokio::sync::watch;
use vw_keyproxy::{McpFuture, McpRefusal, McpResolver, McpTarget};
use vw_keys::KeyService;
use zeroize::Zeroizing;

pub(crate) enum RevokedCommandKey {
    Binding(String),
    Secret(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopUncertainty {
    /// The server or its group/job may still be running, or a check failed.
    NotProven,
    /// An escaped descendant was observed or the leader was absent at the first scan.
    PossibleEscape,
}

/// Stop proof for a spawned command server. `None` means no command was spawned or selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandStopOutcome {
    /// Every selected server was contained in an empty Windows Job Object.
    Contained,
    /// Every selected Unix server and its process group ended; detached descendants may remain.
    GroupEnded,
    /// At least one selected stop check was inconclusive.
    Unconfirmed(StopUncertainty),
}

impl CommandStopOutcome {
    pub(crate) fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unconfirmed(StopUncertainty::PossibleEscape), _)
            | (_, Self::Unconfirmed(StopUncertainty::PossibleEscape)) => {
                Self::Unconfirmed(StopUncertainty::PossibleEscape)
            }
            (Self::Unconfirmed(StopUncertainty::NotProven), _)
            | (_, Self::Unconfirmed(StopUncertainty::NotProven)) => {
                Self::Unconfirmed(StopUncertainty::NotProven)
            }
            (Self::GroupEnded, _) | (_, Self::GroupEnded) => Self::GroupEnded,
            (Self::Contained, Self::Contained) => Self::Contained,
        }
    }

    /// The text emitted in the internal stop receipt log.
    pub(crate) const fn log_description(self) -> &'static str {
        match self {
            Self::Contained => "Windows Job Object empty; descendants ended",
            Self::GroupEnded => {
                "server and process group ended; out-of-group descendants not ruled out"
            }
            Self::Unconfirmed(StopUncertainty::NotProven) => {
                "server or process group stop unconfirmed"
            }
            Self::Unconfirmed(StopUncertainty::PossibleEscape) => {
                "possible detached descendant; command stop unconfirmed"
            }
        }
    }
}

pub(crate) fn combine_stop_receipts(
    left: Option<CommandStopOutcome>,
    right: Option<CommandStopOutcome>,
) -> Option<CommandStopOutcome> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.combine(right)),
        (Some(outcome), None) | (None, Some(outcome)) => Some(outcome),
        (None, None) => None,
    }
}

pub(crate) const fn stop_receipt_description(outcome: Option<CommandStopOutcome>) -> &'static str {
    match outcome {
        Some(outcome) => outcome.log_description(),
        None => "no command server started",
    }
}

pub(crate) fn stop_needs_warning(outcome: Option<CommandStopOutcome>) -> bool {
    matches!(outcome, Some(CommandStopOutcome::Unconfirmed(_)))
}

struct LiveCommandKey {
    binding: String,
    secret: String,
    revoked: watch::Sender<bool>,
    exited: watch::Receiver<Option<CommandStopOutcome>>,
}

/// Per-core bridge lifetimes. Its mutex orders the vault mutation against final child spawn.
#[derive(Default)]
pub(crate) struct CommandKeyRuns(Vec<LiveCommandKey>);

pub(crate) struct CommandKeyRun {
    revoked: watch::Receiver<bool>,
    exited: watch::Sender<Option<CommandStopOutcome>>,
}

impl CommandKeyRun {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn recorded_state(&self) -> Option<CommandStopOutcome> {
        *self.exited.borrow()
    }
    pub(crate) fn is_revoked(&self) -> bool {
        *self.revoked.borrow()
    }

    pub(crate) async fn revoked(&mut self) {
        let _ = self.revoked.wait_for(|requested| *requested).await;
    }

    pub(crate) fn started(&self) {
        self.exited
            .send_replace(Some(CommandStopOutcome::Unconfirmed(
                StopUncertainty::NotProven,
            )));
    }

    #[cfg(windows)]
    pub(crate) fn contained(&self) {
        self.exited
            .send_replace(Some(CommandStopOutcome::Contained));
    }

    #[cfg(unix)]
    pub(crate) fn group_ended(&self) {
        self.exited
            .send_replace(Some(CommandStopOutcome::GroupEnded));
    }

    #[cfg(unix)]
    pub(crate) fn left_group(&self) {
        self.exited
            .send_replace(Some(CommandStopOutcome::Unconfirmed(
                StopUncertainty::PossibleEscape,
            )));
    }
}

impl CommandKeyRuns {
    fn retain_stop_receipts(&mut self) {
        // Keep bounded and inconclusive receipts across retries. A later request must not turn a
        // group-only result into a claim that no command was started or all descendants ended.
        self.0.retain(|run| {
            !run.revoked.is_closed()
                || matches!(
                    *run.exited.borrow(),
                    Some(CommandStopOutcome::GroupEnded | CommandStopOutcome::Unconfirmed(_))
                )
        });
    }

    pub(crate) fn track(&mut self, binding: &str, secret: &str) -> CommandKeyRun {
        self.retain_stop_receipts();
        let (stop, revoked) = watch::channel(false);
        // A bridge refused before spawn never has a child to reap.
        let (exited, done) = watch::channel(None);
        self.0.push(LiveCommandKey {
            binding: binding.into(),
            secret: secret.into(),
            revoked: stop,
            exited: done,
        });
        CommandKeyRun { revoked, exited }
    }

    fn stop(
        &mut self,
        key: &RevokedCommandKey,
    ) -> Vec<watch::Receiver<Option<CommandStopOutcome>>> {
        self.retain_stop_receipts();
        self.0
            .iter()
            .filter(|run| match key {
                RevokedCommandKey::Binding(id) => &run.binding == id,
                RevokedCommandKey::Secret(id) => &run.secret == id,
            })
            .map(|run| {
                let _ = run.revoked.send(true);
                run.exited.clone()
            })
            .collect()
    }
}

const UNCONFIRMED_COMMAND_STOP: &str =
    "Vibe Work removed access to the key but could not confirm that the command server stopped.";
const LEFT_GROUP_COMMAND_STOP: &str = "Vibe Work removed access to the key but could not confirm that every program started by the connector stopped. A program may still have the key.";

async fn wait_command_exits(
    exits: Vec<watch::Receiver<Option<CommandStopOutcome>>>,
) -> Option<CommandStopOutcome> {
    let mut outcome = None;
    for mut exit in exits {
        // Wait for the bridge to drop its receipt, even if it has already published an outcome.
        while exit.changed().await.is_ok() {}
        outcome = combine_stop_receipts(outcome, *exit.borrow());
    }
    outcome
}

/// Keep the persisted mutation and its stop request together if the request caller goes away.
pub(crate) async fn stop_command_keys_after<T: Send + 'static>(
    shared: &Shared,
    key: RevokedCommandKey,
    mutate: impl Future<Output = Result<T, CoreError>> + Send + 'static,
) -> Result<(T, Option<CommandStopOutcome>), CoreError> {
    let runs = shared.connectors.mcp_keys.command_runs.clone();
    tokio::spawn(async move {
        let mut tracked = runs.lock().await;
        let result = mutate.await?;
        let exits = tracked.stop(&key);
        drop(tracked);
        let outcome = wait_command_exits(exits).await;
        tracing::info!(
            stop_receipt = stop_receipt_description(outcome),
            "command MCP key stop checked"
        );
        Ok((result, outcome))
    })
    .await
    .map_err(|error| CoreError::new(ErrorCode::Internal, error.to_string()))?
}

fn stop_error_message(outcome: Option<CommandStopOutcome>) -> Option<&'static str> {
    match outcome {
        None | Some(CommandStopOutcome::Contained | CommandStopOutcome::GroupEnded) => None,
        Some(CommandStopOutcome::Unconfirmed(StopUncertainty::NotProven)) => {
            Some(UNCONFIRMED_COMMAND_STOP)
        }
        Some(CommandStopOutcome::Unconfirmed(StopUncertainty::PossibleEscape)) => {
            Some(LEFT_GROUP_COMMAND_STOP)
        }
    }
}

pub(crate) fn report_command_stop(
    shared: &Shared,
    outcome: Option<CommandStopOutcome>,
) -> Result<(), CoreError> {
    let Some(message) = stop_error_message(outcome) else {
        return Ok(());
    };
    shared.emit(CoreEvent::SecretsChanged {});
    Err(CoreError::new(ErrorCode::Internal, message))
}

/// Revoke both kinds of grant. A previously admitted HTTP request can finish. On Unix, the stop
/// receipt covers the server's recorded process group; an escaped helper may remain outside
/// it. On Windows, the Job Object covers the server and its descendants. Copies of the key an
/// untrusted server already saved or sent before revocation cannot be recalled.
/// Returns `(revoked, stop_outcome)` so callers can refresh Vibe's servers before surfacing an
/// unconfirmed stop error via [`report_command_stop`].
pub(crate) async fn revoke(
    shared: &Shared,
    id: &str,
) -> Result<(bool, Option<CommandStopOutcome>), CoreError> {
    let keys = super::keys(shared)?.clone();
    let now = super::now_ms();
    shared.connectors.mcp_keys.plain().remove(id);
    let binding = id.to_owned();
    let mutation = async move {
        keys.update_mcp_binding(binding, move |record| {
            record.always = false;
            // Keep the revoke stamp monotonic even when the clock steps back.
            record.revoked_ms = (record.revoked_ms + 1).max(now);
            true
        })
        .await
        .map_err(|error| crate::keys::key_error(&error))
    };
    let (after, outcome) =
        stop_command_keys_after(shared, RevokedCommandKey::Binding(id.into()), mutation).await?;
    Ok((after.is_some(), outcome))
}

/// The resolver the proxy's MCP forwarder asks (module docs). Holds the core weakly: the key service outlives it.
struct Resolver {
    shared: Weak<Shared>,
}

impl McpResolver for Resolver {
    fn resolve<'a>(&'a self, id: &'a str) -> McpFuture<'a> {
        Box::pin(async move {
            let shared = self.shared.upgrade().ok_or(McpRefusal::Unknown)?;
            let Some(keys) = shared.config.keys.as_ref() else {
                return Err(McpRefusal::Unknown);
            };
            let paused = || crate::agent_access::locked(&shared);
            let gate = super::gate::Gate {
                vault: keys.as_ref(),
                grants: &shared.connectors.mcp_keys,
                paused: &paused,
                id,
            };
            // No grant yet: a never-revoked server asks the person once per run (`first_use`); the gate asks only
            // after its Never checks, so a User only key never opens a dialog, and checks the answer on a new read.
            let shared_ref = &shared;
            let (binding, key) = gate
                .open(move |shown| async move { super::first_use::ask(shared_ref, &shown).await })
                .await?;
            // Command bindings use the same vault grant record but may only launch through the private stdio
            // bridge. The HTTP forwarder must never resolve their key or interpret command metadata as a URL.
            if binding
                .upstream
                .starts_with(crate::command_vault_env::PREFIX)
            {
                return Err(McpRefusal::NotAllowed);
            }
            key.register_named(vw_secrets::SecretKind::ConnectorCredential, &binding.server);
            let value = if binding.bearer {
                Zeroizing::new(format!("Bearer {}", key.expose()))
            } else {
                Zeroizing::new(key.expose().to_owned())
            };
            shared.connectors.mcp_keys.count(&binding.id);
            Ok(McpTarget {
                upstream: binding.upstream,
                header: binding.header,
                value,
            })
        })
    }
}

/// Before the server starts: points Vibe Work's forwarder entries at this run's proxy port (`mcp_keys_config`).
pub(crate) fn prepare_config(home: &std::path::Path, keys: Option<&Arc<KeyService>>) {
    let Some(keys) = keys else {
        return;
    };
    match crate::mcp_keys_config::rewrite_ports(home, keys.proxy_base()) {
        Ok(0) => {}
        Ok(n) => tracing::info!(
            entries = n,
            "mcp key servers: forwarder port updated in Vibe's config"
        ),
        Err(error) => tracing::warn!(%error, "mcp key servers: Vibe's config not updated"),
    }
}

/// Core start: registers the credentials of Vibe Work's own Vibe config as stored secrets and installs
/// the resolver in the key service's proxy.
pub(crate) fn at_start(shared: &Arc<Shared>) {
    crate::connectors_config::register_at_start(&shared.instructions.own_home);
    install(shared);
}

/// Installs the resolver in the key service's proxy.
fn install(shared: &Arc<Shared>) {
    if let Some(keys) = shared.config.keys.as_ref() {
        keys.set_mcp_resolver(Arc::new(Resolver {
            shared: Arc::downgrade(shared),
        }));
    }
}

/// Removes the resolver (core shutdown): forwarded requests answer 503 until a core installs one again.
pub(crate) fn uninstall(shared: &Shared) {
    if let Some(keys) = shared.config.keys.as_ref() {
        keys.clear_mcp_resolver();
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::LEFT_GROUP_COMMAND_STOP;
    use super::{
        CommandKeyRuns, CommandStopOutcome, RevokedCommandKey, StopUncertainty,
        UNCONFIRMED_COMMAND_STOP, wait_command_exits,
    };

    #[cfg(unix)]
    #[test]
    fn group_ended_log_and_error_text_do_not_claim_every_program_stopped() {
        let receipt = Some(CommandStopOutcome::GroupEnded);
        assert_eq!(
            super::stop_receipt_description(receipt),
            "server and process group ended; out-of-group descendants not ruled out"
        );
        assert_eq!(super::stop_error_message(receipt), None);
        assert_eq!(
            super::stop_receipt_description(None),
            "no command server started"
        );
        assert_eq!(super::stop_error_message(None), None);
    }

    #[tokio::test]
    async fn command_key_runs_records_bounded_exit_and_retains_unconfirmed_receipt() {
        let mut runs = CommandKeyRuns::default();
        let reaped = runs.track("bind-1", "sec-1");
        reaped.started();
        let exits = runs.stop(&RevokedCommandKey::Secret("sec-1".into()));
        assert!(reaped.is_revoked());
        #[cfg(unix)]
        reaped.group_ended();
        #[cfg(windows)]
        reaped.contained();
        drop(reaped);
        assert_eq!(wait_command_exits(exits).await, {
            #[cfg(unix)]
            {
                Some(CommandStopOutcome::GroupEnded)
            }
            #[cfg(windows)]
            {
                Some(CommandStopOutcome::Contained)
            }
            #[cfg(not(any(unix, windows)))]
            {
                Some(CommandStopOutcome::Unconfirmed(StopUncertainty::NotProven))
            }
        });

        let unreaped = runs.track("bind-2", "sec-2");
        unreaped.started();
        let exits = runs.stop(&RevokedCommandKey::Binding("bind-2".into()));
        assert!(unreaped.is_revoked());
        drop(unreaped);
        assert_eq!(
            wait_command_exits(exits).await,
            Some(CommandStopOutcome::Unconfirmed(StopUncertainty::NotProven))
        );

        let retry_exits = runs.stop(&RevokedCommandKey::Binding("bind-2".into()));
        assert_eq!(retry_exits.len(), 1);
        assert_eq!(
            wait_command_exits(retry_exits).await,
            Some(CommandStopOutcome::Unconfirmed(StopUncertainty::NotProven))
        );
        assert_eq!(
            UNCONFIRMED_COMMAND_STOP,
            "Vibe Work removed access to the key but could not confirm that the command server stopped."
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_key_runs_retains_left_group_receipt_across_retries() {
        let mut runs = CommandKeyRuns::default();
        let escaped = runs.track("bind-4", "sec-4");
        escaped.started();
        let exits = runs.stop(&RevokedCommandKey::Binding("bind-4".into()));
        escaped.left_group();
        drop(escaped);
        assert_eq!(
            wait_command_exits(exits).await,
            Some(CommandStopOutcome::Unconfirmed(
                StopUncertainty::PossibleEscape
            ))
        );

        let retry_exits = runs.stop(&RevokedCommandKey::Secret("sec-4".into()));
        assert_eq!(retry_exits.len(), 1);
        assert_eq!(
            wait_command_exits(retry_exits).await,
            Some(CommandStopOutcome::Unconfirmed(
                StopUncertainty::PossibleEscape
            ))
        );
        assert_eq!(
            LEFT_GROUP_COMMAND_STOP,
            "Vibe Work removed access to the key but could not confirm that every program started by the connector stopped. A program may still have the key."
        );
    }

    #[tokio::test]
    async fn command_key_runs_pre_spawn_revocation_has_no_stop_outcome() {
        let mut runs = CommandKeyRuns::default();
        let pending = runs.track("bind-3", "sec-3");
        let exits = runs.stop(&RevokedCommandKey::Binding("bind-3".into()));
        assert!(pending.is_revoked());
        drop(pending);
        assert_eq!(wait_command_exits(exits).await, None);
        assert_eq!(wait_command_exits(Vec::new()).await, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn command_key_runs_retry_never_upgrades_group_ended_to_contained() {
        let mut runs = CommandKeyRuns::default();
        let group = runs.track("bind-group", "sec-group");
        group.started();
        let exits = runs.stop(&RevokedCommandKey::Binding("bind-group".into()));
        group.group_ended();
        drop(group);
        assert_eq!(
            wait_command_exits(exits).await,
            Some(CommandStopOutcome::GroupEnded)
        );
        let retry = runs.stop(&RevokedCommandKey::Binding("bind-group".into()));
        assert_eq!(retry.len(), 1);
        assert_eq!(
            wait_command_exits(retry).await,
            Some(CommandStopOutcome::GroupEnded)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn concurrent_command_runs_keep_possible_escape_unconfirmed() {
        let mut runs = CommandKeyRuns::default();
        let group = runs.track("bind-group", "same-secret");
        let escaped = runs.track("bind-escaped", "same-secret");
        group.started();
        escaped.started();
        let exits = runs.stop(&RevokedCommandKey::Secret("same-secret".into()));
        assert_eq!(exits.len(), 2);
        group.group_ended();
        escaped.left_group();
        drop(group);
        drop(escaped);
        let expected = Some(CommandStopOutcome::Unconfirmed(
            StopUncertainty::PossibleEscape,
        ));
        assert_eq!(wait_command_exits(exits).await, expected);
        let retry = runs.stop(&RevokedCommandKey::Secret("same-secret".into()));
        assert_eq!(retry.len(), 2);
        assert_eq!(wait_command_exits(retry).await, expected);
    }
}
