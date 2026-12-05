//! Windows-only verified process lifecycle. No config, refresh or tool request can call the start method.

use super::{
    CHOICE_FILE, CutConnectorAction as Action, CutConnectorReply as Reply, complete_stop,
    may_restore, saved_choice,
};
use crate::core::{Core, Shared};
use serde_json::json;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    process::Child,
    sync::{Mutex, watch},
    task::JoinHandle,
};
use vw_platform::cut_trust::{CutImage, Purpose};
use vw_rpc::{Connection, ConnectionBuilder, ConnectionConfig};

#[path = "cut_connector_wire.rs"]
mod wire;

const ENV: &str = "VW_SHELLX_CUT_BRIDGE";
pub(crate) const NAME: &str = "shellx-cut";

struct Process {
    child: Child,
    connection: Connection,
    generation: String,
    attached: HashMap<String, String>,
}

#[derive(Default)]
struct Slot {
    live: Option<Process>,
    stopping: Option<Child>,
    off: bool,
    error: Option<String>,
}

pub(crate) struct CutConnector {
    data: PathBuf,
    slot: Mutex<Slot>,
    transitions: Mutex<u64>,
    restore_done: watch::Sender<bool>,
    listener: JoinHandle<()>,
}

impl Drop for CutConnector {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

impl CutConnector {
    pub(crate) async fn configure(
        supervisor: &mut vw_supervisor::SupervisorConfig,
        data: Option<&Path>,
    ) -> Option<Arc<Self>> {
        supervisor
            .extra_env
            .retain(|(key, _)| !key.eq_ignore_ascii_case(ENV));
        let data = data?;
        let configured = Self::open(data).await;
        match configured {
            Ok((connector, endpoint)) => {
                supervisor.extra_env.push((ENV.to_owned(), endpoint.into()));
                Some(connector)
            }
            Err(error) => {
                tracing::warn!(%error, "ShellX Cut transport unavailable");
                None
            }
        }
    }

    async fn open(data: &Path) -> std::io::Result<(Arc<Self>, String)> {
        let (listener, own_port) = vw_netguard::listeners::bind_own_tokio().await?;
        let token = random_hex()?;
        let endpoint = format!("{}:{token}", own_port.port());
        let (saved, reason) = match saved_choice(data) {
            Ok(saved) => (saved, None),
            Err(error) => (Some(false), Some(choice_read_error(&error))),
        };
        let off = saved == Some(false);
        let connector = Arc::new_cyclic(|this| Self {
            data: data.to_owned(),
            slot: Mutex::new(Slot {
                off,
                error: reason,
                ..Slot::default()
            }),
            transitions: Mutex::new(0),
            restore_done: watch::channel(saved != Some(true)).0,
            listener: {
                let connector = this.clone();
                tokio::spawn(async move {
                    let _own_port = own_port;
                    wire::listen(connector, listener, token).await;
                })
            },
        });
        Ok((connector, endpoint))
    }

    async fn status(&self) -> Reply {
        let mut slot = self.slot.lock().await;
        if slot.live.as_mut().is_some_and(|process| !running(process)) {
            slot.stopping = slot.live.take().map(|process| process.child);
            slot.error = Some("The ShellX Cut tool server stopped. Try Add again.".to_owned());
        }
        let stopped = slot
            .stopping
            .as_mut()
            .is_none_or(|child| matches!(child.try_wait(), Ok(Some(_))));
        if !complete_stop(&mut slot.stopping, stopped) {
            return stop_pending();
        }
        if slot.live.is_some() {
            Reply::Connected
        } else if let Some(reason) = &slot.error {
            Reply::Refused {
                reason: reason.clone(),
            }
        } else if slot.off {
            Reply::Off
        } else {
            Reply::Available
        }
    }

    async fn status_after_startup(&self) -> Reply {
        let _ = self.restore_done.subscribe().wait_for(|done| *done).await;
        self.status().await
    }

    async fn add(&self, shared: &Shared, admitted: impl Fn() -> bool) -> Reply {
        let mut epoch = self.transitions.lock().await;
        if !admitted() {
            return denied_window();
        }
        *epoch = epoch.saturating_add(1);
        let status = self.status().await;
        if matches!(status, Reply::Connected | Reply::StopPending { .. }) {
            return status;
        }
        let outcome = match self.prepare(shared, admitted).await {
            Ok(process) => save_choice(&self.data.join(CHOICE_FILE), true).map(|()| process),
            Err(reason) => Err(reason),
        };
        self.finish_start(outcome, false).await
    }

    async fn restore_saved_choice(&self, shared: &Shared) -> bool {
        let epoch = self.transitions.lock().await;
        let eligible = match saved_choice(&self.data) {
            Ok(saved) => may_restore(*epoch, saved),
            Err(error) => {
                if *epoch == 0 {
                    self.finish_start(Err(choice_read_error(&error)), true)
                        .await;
                }
                false
            }
        };
        if !eligible || !shared.supervisor.mcp_refresh_guard_installed() {
            return false;
        }
        let result = self.prepare(shared, || true).await;
        matches!(self.finish_start(result, true).await, Reply::Connected)
    }

    async fn finish_start(&self, outcome: Result<Process, String>, restoring: bool) -> Reply {
        let mut slot = self.slot.lock().await;
        match outcome {
            Ok(process) => {
                slot.live = Some(process);
                slot.off = false;
                slot.error = None;
                Reply::Connected
            }
            Err(reason) => {
                if restoring {
                    slot.off = true;
                }
                slot.error = Some(reason.clone());
                Reply::Refused { reason }
            }
        }
    }

    async fn prepare(
        &self,
        shared: &Shared,
        admitted: impl Fn() -> bool,
    ) -> Result<Process, String> {
        let _mutation = shared.developer_permissions.mutation_lock().await;
        if crate::connectors_config::configured_servers(&shared.instructions.own_home)
            .iter()
            .any(|server| cut_name(&server.name))
        {
            return Err(
                "A connector named ShellX Cut is already configured. Manage it in Connectors."
                    .to_owned(),
            );
        }
        let installed = verified_install_path()?;
        let image =
            tokio::task::spawn_blocking(move || CutImage::verify(&installed, Purpose::Sidecar))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?;
        let [major, minor, patch, _] = image.version();
        if [major, minor, patch] < [0, 6, 202] {
            return Err("Update ShellX Cut before adding the verified connection.".to_owned());
        }
        if !admitted() {
            return Err(window_required());
        }
        let process = initialize(image).await?;
        if !admitted() {
            return Err(window_required());
        }
        Ok(process)
    }

    async fn off(&self, admitted: impl Fn() -> bool) -> Reply {
        let mut epoch = self.transitions.lock().await;
        if !admitted() {
            return denied_window();
        }
        *epoch = epoch.saturating_add(1);
        if let Err(reason) = save_choice(&self.data.join(CHOICE_FILE), false) {
            return Reply::Refused { reason };
        }
        let mut slot = self.slot.lock().await;
        slot.error = None;
        slot.off = true;
        if let Some(process) = slot.live.take() {
            slot.stopping = Some(process.child);
        }
        if let Some(child) = slot.stopping.as_mut() {
            let exited = terminate(child).await;
            if !complete_stop(&mut slot.stopping, exited) {
                return stop_pending();
            }
        }
        Reply::Off
    }

    pub(crate) fn start(self: &Arc<Self>, shared: &Arc<Shared>) {
        let shared = Arc::downgrade(shared);
        let connector = Arc::downgrade(self);
        tokio::spawn(async move {
            if let (Some(shared), Some(connector)) = (shared.upgrade(), connector.upgrade()) {
                let connected = connector.restore_saved_choice(&shared).await;
                connector.restore_done.send_replace(true);
                if connected {
                    crate::connectors::refresh_servers(&shared).await;
                }
            }
        });
    }

    pub(crate) async fn attached(&self, session: &str) -> bool {
        self.slot
            .lock()
            .await
            .live
            .as_mut()
            .is_some_and(|process| running(process) && process.attached.contains_key(session))
    }
}

impl Core {
    /// Reads or changes the Windows verified connection from its own desktop card.
    pub async fn shellx_cut_connector(
        &self,
        current_document: impl Fn() -> bool,
        action: Action,
    ) -> Reply {
        let Some(connector) = &self.shared.cut_connector else {
            return Reply::Unavailable;
        };
        if !self.shared.supervisor.mcp_refresh_guard_installed() {
            return Reply::Unavailable;
        }
        let admitted = || self.admits_shellx_cut_window(current_document());
        let result = match action {
            Action::State => return connector.status_after_startup().await,
            Action::Add => connector.add(&self.shared, admitted).await,
            Action::Off => connector.off(admitted).await,
        };
        if matches!(
            result,
            Reply::Connected | Reply::Off | Reply::StopPending { .. }
        ) {
            crate::connectors::refresh_servers(&self.shared).await;
        }
        result
    }
}

fn window_required() -> String {
    "Use the ShellX Cut buttons in the Vibe Work window.".to_owned()
}

fn denied_window() -> Reply {
    Reply::Refused {
        reason: window_required(),
    }
}

fn stop_pending() -> Reply {
    Reply::StopPending {
        reason: "Vibe Work could not confirm ShellX Cut stopped. Try Turn off again.".to_owned(),
    }
}

async fn terminate(child: &mut Child) -> bool {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return true;
    }
    if child.start_kill().is_err() {
        return matches!(child.try_wait(), Ok(Some(_)));
    }
    matches!(
        tokio::time::timeout(Duration::from_secs(8), child.wait()).await,
        Ok(Ok(_))
    )
}

pub(crate) fn cut_name(name: &str) -> bool {
    crate::command_servers_config::vibe_server_name(name)
        .replace('_', "-")
        .eq_ignore_ascii_case(NAME)
}

fn choice_read_error(error: &std::io::Error) -> String {
    tracing::debug!(%error, "ShellX Cut choice could not be read");
    "Vibe Work could not read the saved ShellX Cut choice. Try Add again.".to_owned()
}

fn save_choice(path: &Path, on: bool) -> Result<(), String> {
    let bytes: &[u8] = if on { b"true\n" } else { b"false\n" };
    vw_platform::replace_private_durable(path, bytes).map_err(|error| error.to_string())
}

fn verified_install_path() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .map(|root| root.join("ShellX Cut").join("cutd.exe"))
        .filter(|path| path.is_file())
        .ok_or_else(|| "ShellX Cut could not be found in its usual install folder.".to_owned())
}

fn random_hex() -> std::io::Result<String> {
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(hex::encode(random))
}

fn running(process: &mut Process) -> bool {
    process.connection.death().is_none() && matches!(process.child.try_wait(), Ok(None))
}

async fn initialize(image: CutImage) -> Result<Process, String> {
    let mut child = image.start_sidecar().map_err(|error| error.to_string())?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "ShellX Cut did not open its input.".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "ShellX Cut did not open its output.".to_owned())?;
    let connection = ConnectionBuilder::new(ConnectionConfig {
        max_frame_bytes: wire::MAX_REPLY,
        default_timeout: Duration::from_secs(8),
        outbound_queue: 16,
        ..ConnectionConfig::default()
    })
    .start(stdout, stdin);
    let ready = connection
        .request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "Vibe Work", "version": crate::version()},
            }),
        )
        .await;
    if !ready.is_ok_and(|ready| {
        ready
            .pointer("/capabilities/tools")
            .is_some_and(serde_json::Value::is_object)
    }) {
        return Err("The verified ShellX Cut program did not start its tool server.".to_owned());
    }
    connection
        .notify("notifications/initialized", serde_json::Value::Null)
        .await
        .map_err(|_| "The verified ShellX Cut program did not open its tools.".to_owned())?;
    let tools = connection.request("tools/list", json!({})).await;
    if !tools.is_ok_and(|value| value.get("tools").is_some_and(serde_json::Value::is_array)) {
        return Err("The verified ShellX Cut program did not list its tools.".to_owned());
    }
    Ok(Process {
        child,
        connection,
        generation: random_hex().map_err(|error| error.to_string())?,
        attached: HashMap::new(),
    })
}
