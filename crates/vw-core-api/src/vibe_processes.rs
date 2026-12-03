//! Independent receipts for Vibe's background processes, before their reader can reap the pid.
//! The pinned launcher authenticates over loopback; Core verifies launcher-observed native identities in vw-procmon.
//! Called by Core startup and the session panel. Turn cancellation and missing Vibe snapshots never
//! erase receipts. No project files or inferred command/cwd matches can register a process.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use vw_procmon::{OwnProcess, OwnProcessRegistry, ProcessClass, ProcessGroup, ProcessRef};

use crate::error::CoreStartError;

#[cfg(test)]
#[path = "vibe_processes_listener_tests.rs"]
mod listener_tests;

#[cfg(all(test, unix))]
#[path = "vibe_processes_registration_tests.rs"]
mod registration_tests;

#[cfg(all(test, unix))]
#[path = "vibe_processes_handoff_tests.rs"]
mod handoff_tests;

#[derive(Clone)]
pub(crate) struct Tracked {
    /// The original chat, as reported by Vibe; ownership never follows a clear.
    pub(crate) session: String,
    pub(crate) id: String,
    pub(crate) command: String,
    pub(crate) process: ProcessRef,
}

/// Keyed by Vibe's own (session, process) ids.
type Records = Arc<Mutex<HashMap<(String, String), Tracked>>>;

/// Owned by Core, including its authenticated listener and monitor registrations.
pub(crate) struct VibeProcesses {
    /// The local listener's port (a port of Vibe Work itself).
    port: u16,
    records: Records,
    /// Immediate predecessor edges, read transitively; the edge never grants process authority.
    lineage: Mutex<HashMap<String, HashSet<String>>>,
    #[cfg(test)]
    pub(crate) panel_snapshots: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    stop_barrier: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    registry: OwnProcessRegistry,
    task: JoinHandle<()>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    session: String,
    id: String,
    command: String,
    pid: u32,
    start_token: u64,
}

impl VibeProcesses {
    pub(crate) async fn start(
        config: &mut vw_supervisor::SupervisorConfig,
        monitor: &vw_procmon::ProcMon,
    ) -> Result<Self, CoreStartError> {
        let fail = |e: String| CoreStartError::ProcessTracking(e);
        let mut random = [0_u8; 32];
        getrandom::fill(&mut random).map_err(|e| fail(e.to_string()))?;
        let token = hex::encode(random);
        let (listener, own) = vw_netguard::listeners::bind_own_tokio()
            .await
            .map_err(|e| fail(e.to_string()))?;
        let port = listener
            .local_addr()
            .map_err(|e| fail(e.to_string()))?
            .port();
        config.extra_env.push((
            "VW_PROCESS_TRACKER".into(),
            format!("{port}:{token}").into(),
        ));
        let records = Records::default();
        let registry = monitor.registry().clone();
        let held = records.clone();
        let registrations = registry.clone();
        let task = tokio::spawn(async move {
            // The port stays one of Vibe Work's own (refused for every browser page) until the listener closes.
            let _own = own;
            let mut clients = tokio::task::JoinSet::new();
            let mut headers = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    // Fairly reap both bounded sets while the accept queue is busy.
                    _ = clients.join_next(), if !clients.is_empty() => {}
                    ready = headers.join_next(), if !headers.is_empty() => {
                        if let Some(Ok(Ok(socket))) = ready {
                            receive_client(&mut clients, socket, &held, &registrations);
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((socket, _)) = accepted else { break };
                        match begin_authentication(socket, &token) {
                            Ok(Authentication::Ready(socket)) => {
                                // A complete valid header does not need a pending slot,
                                // even while idle local peers occupy all of them.
                                receive_client(&mut clients, socket, &held, &registrations);
                            }
                            Ok(Authentication::Pending(header)) if headers.len() < 128 => {
                                let token = token.clone();
                                headers.spawn(async move {
                                    tokio::time::timeout(Duration::from_millis(75),
                                        header.authenticate(&token)).await
                                        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
        });
        Ok(Self {
            port,
            records,
            lineage: Mutex::new(HashMap::new()),
            #[cfg(test)]
            panel_snapshots: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            stop_barrier: Mutex::new(None),
            registry,
            task,
        })
    }

    /// The port the process receipts arrive on (a port of Vibe Work itself: never reachable from a browser page).
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn shutdown(&self) {
        self.task.abort();
    }

    /// Live receipts, pruned only by OS identity. A missing upstream listing is not an exit.
    pub(crate) fn live(&self, session: &str) -> Vec<Tracked> {
        self.live_for(&[session.to_owned()])
    }

    /// Live receipts of all named owners from one record snapshot (one panel poll).
    pub(crate) fn live_for(&self, sessions: &[String]) -> Vec<Tracked> {
        #[cfg(test)]
        if sessions.iter().all(|s| !s.is_empty()) {
            self.panel_snapshots
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let snapshot: Vec<_> = self
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        let mut live = Vec::new();
        for item in snapshot {
            if vw_procmon::is_alive(item.process) {
                if sessions.contains(&item.session) {
                    live.push(item);
                }
            } else {
                self.registry.unregister_process(item.process);
                let mut records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
                let key = (item.session, item.id);
                if records
                    .get(&key)
                    .is_some_and(|current| current.process == item.process)
                {
                    records.remove(&key);
                }
            }
        }
        live
    }

    #[cfg(test)]
    pub(crate) async fn pause_stop_for_test(&self) {
        let barrier = self
            .stop_barrier
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((entered, resume)) = barrier {
            let _ = entered.send(());
            let _ = resume.await;
        }
    }

    /// Record a read-only predecessor relationship. Edges may arrive out of order.
    pub(crate) fn link_predecessor(&self, old: &str, new: &str) {
        if old != new {
            self.lineage
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(new.to_owned())
                .or_default()
                .insert(old.to_owned());
        }
    }

    /// Original owners visible from this chat; cycles cannot add the chat itself.
    pub(crate) fn predecessors(&self, session: &str) -> HashSet<String> {
        let lineage = self.lineage.lock().unwrap_or_else(PoisonError::into_inner);
        let mut seen = HashSet::new();
        let mut pending = vec![session.to_owned()];
        while let Some(current) = pending.pop() {
            if let Some(parents) = lineage.get(&current) {
                for parent in parents {
                    if parent != session && seen.insert(parent.clone()) {
                        pending.push(parent.clone());
                    }
                }
            }
        }
        seen
    }

    /// Move other process registrations while receipt publication is locked. A racing receipt either exists
    /// in `retained` or registers under its original owner after the sweep.
    pub(crate) fn hand_off_other_processes(
        &self,
        monitor: &vw_procmon::ProcMon,
        old: &str,
        new: &str,
    ) -> Result<vw_procmon::HandOffReport, vw_procmon::LedgerError> {
        let records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        let retained = records.values().map(|tracked| tracked.process).collect();
        monitor.session_handed_off_except(old, new, &retained)
    }
}

impl Drop for VibeProcesses {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn receive_client(
    clients: &mut tokio::task::JoinSet<()>,
    socket: TcpStream,
    records: &Records,
    registry: &OwnProcessRegistry,
) {
    if clients.len() >= 16 {
        return;
    }
    let (records, registry) = (records.clone(), registry.clone());
    clients.spawn(async move {
        let _ =
            tokio::time::timeout(Duration::from_secs(5), receive(socket, records, registry)).await;
    });
}

enum Authentication {
    Ready(TcpStream),
    Pending(PendingHeader),
}

struct PendingHeader {
    socket: TcpStream,
    bytes: [u8; 65],
    filled: usize,
}

impl PendingHeader {
    async fn authenticate(mut self, token: &str) -> std::io::Result<TcpStream> {
        self.socket
            .read_exact(&mut self.bytes[self.filled..])
            .await?;
        validate_header(&self.bytes, token)?;
        Ok(self.socket)
    }
}

/// Fixed-size header acquisition has its own bounded capacity and 75 ms deadline.
/// No receipt parsing, OS lookup or ownership publication happens before authentication.
fn begin_authentication(socket: TcpStream, token: &str) -> std::io::Result<Authentication> {
    // Tokio's accepted stream may not yet have cached readiness. Read the underlying
    // nonblocking socket once so already-queued bytes work on every platform.
    let mut socket = socket.into_std()?;
    let mut header = [0_u8; 65];
    let read = match std::io::Read::read(&mut socket, &mut header) {
        Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => 0,
        Err(error) => return Err(error),
    };
    let socket = TcpStream::from_std(socket)?;
    if read == header.len() {
        validate_header(&header, token)?;
        Ok(Authentication::Ready(socket))
    } else {
        Ok(Authentication::Pending(PendingHeader {
            socket,
            bytes: header,
            filled: read,
        }))
    }
}

fn validate_header(header: &[u8; 65], token: &str) -> std::io::Result<()> {
    if header[64] != b'\n' || !bool::from(header[..64].ct_eq(token.as_bytes())) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

async fn receive(
    socket: TcpStream,
    records: Records,
    registry: OwnProcessRegistry,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(socket.take(1024 * 1024));
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    if !line.ends_with('\n') {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let receipt: Receipt = serde_json::from_str(&line)?;
    if receipt.session.is_empty() || receipt.id.is_empty() {
        return Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    }
    let tracked = register(receipt, records, registry, vw_procmon::identity).await?;
    reader
        .into_inner()
        .into_inner()
        .write_all(if tracked { b"ok\n" } else { b"gone\n" })
        .await
}

async fn register(
    receipt: Receipt,
    records: Records,
    registry: OwnProcessRegistry,
    lookup: impl FnOnce(u32) -> Option<ProcessRef> + Send + 'static,
) -> std::io::Result<bool> {
    // Blocking work only reads: dropping the receive future (timeout/shutdown) must
    // leave no detached task able to publish ownership after the launcher cleans up.
    let pid = receipt.pid;
    let process = tokio::task::spawn_blocking(move || lookup(pid))
        .await
        .map_err(std::io::Error::other)?;
    let expected = ProcessRef {
        pid,
        start: vw_procmon::StartToken(receipt.start_token),
    };
    if process != Some(expected) {
        return Ok(false);
    }
    // The receipt binds the identity the launcher observed before retries/cleanup.
    // Even if lookup was delayed past PID reuse, a replacement cannot become ours.
    let mut records = records.lock().unwrap_or_else(PoisonError::into_inner);
    let key = (receipt.session.clone(), receipt.id.clone());
    if let Some(old) = records.get(&key) {
        if old.process == expected {
            return Ok(true);
        }
        registry.unregister_process(old.process);
    }
    let _ = registry.register(OwnProcess {
        session_id: Some(receipt.session.clone()),
        process: expected,
        group: ProcessGroup::None,
        class: ProcessClass::Agent,
        label: "background process".into(),
        keep_running: false,
    });
    records.insert(
        key,
        Tracked {
            session: receipt.session,
            id: receipt.id,
            command: receipt.command,
            process: expected,
        },
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleeping_child() -> tokio::process::Child {
        #[cfg(unix)]
        let mut command = {
            // The Unix sleep utility owns its PID for the whole fixture lifetime.
            let mut command = tokio::process::Command::new("sleep");
            command.arg("30");
            command
        };
        #[cfg(windows)]
        let mut command = {
            // cmd's built-in read waits on Child's retained stdin pipe; no grandchild can outlive cleanup.
            let mut command = tokio::process::Command::new("cmd.exe");
            command
                .args(["/D", "/Q", "/C", "set", "/p", "receipt_wait="])
                .stdin(std::process::Stdio::piped())
                .creation_flags(0x0800_0000);
            command
        };
        command.kill_on_drop(true).spawn().unwrap()
    }

    #[allow(clippy::unwrap_used)]
    async fn send(config: &vw_supervisor::SupervisorConfig, receipt: serde_json::Value) -> String {
        let endpoint = config
            .extra_env
            .iter()
            .find(|(name, _)| name == "VW_PROCESS_TRACKER")
            .unwrap()
            .1
            .to_str()
            .unwrap();
        let (port, _) = endpoint.split_once(':').unwrap();
        listener_tests::report(format!("127.0.0.1:{port}"), receipt).await
    }

    #[tokio::test]
    async fn authenticated_receipts_keep_exact_identities_until_exit() {
        let monitor = vw_procmon::ProcMon::new(vw_procmon::ProcMonConfig::default()).unwrap();
        let mut config = vw_supervisor::SupervisorConfig::new(
            "/unused".into(),
            "/unused".into(),
            "/unused".into(),
        );
        let tracker = VibeProcesses::start(&mut config, &monitor).await.unwrap();
        let mut child = sleeping_child();
        let pid = child.id().unwrap();
        let identity = vw_procmon::identity(pid).unwrap();
        #[cfg(any(windows, target_os = "macos"))]
        assert_eq!(
            identity.start.0,
            vw_platform::process_facts(pid).unwrap().start_token,
            "receipt identity must retain the native start token"
        );
        let mut receipt = serde_json::json!({"token":"wrong", "session":"one", "id":"process-one",
            "command":"test process", "pid":pid, "startToken":identity.start.0});
        assert_eq!(send(&config, receipt.clone()).await, "");
        assert_eq!(monitor.registry().list(), []);
        receipt["token"] = config
            .extra_env
            .last()
            .unwrap()
            .1
            .to_str()
            .unwrap()
            .split_once(':')
            .unwrap()
            .1
            .into();
        assert_eq!(send(&config, receipt.clone()).await, "ok\n");
        assert_eq!(send(&config, receipt).await, "ok\n");
        assert_eq!(monitor.registry().list().len(), 1, "idempotent receipt");
        assert!(tracker.live("two").is_empty(), "session isolation");
        assert_eq!(tracker.live("one")[0].process, identity);
        child.kill().await.unwrap();
        child.wait().await.unwrap();
        assert!(tracker.live("one").is_empty());
        assert_eq!(monitor.registry().list(), []);
        // A stale receipt with a live, reused pid must not appear or signal that pid.
        let own = vw_procmon::identity(std::process::id()).unwrap();
        let mut stale = own;
        stale.start.0 += 1;
        tracker.records.lock().unwrap().insert(
            ("one".into(), "stale".into()),
            Tracked {
                session: "one".into(),
                id: "stale".into(),
                command: "old process".into(),
                process: stale,
            },
        );
        assert!(tracker.live("one").is_empty());
        assert!(vw_procmon::is_alive(own));
    }

    #[tokio::test]
    async fn concurrent_chats_register_independent_native_processes() {
        let monitor = vw_procmon::ProcMon::new(vw_procmon::ProcMonConfig::default()).unwrap();
        let mut config = vw_supervisor::SupervisorConfig::new(
            "/unused".into(),
            "/unused".into(),
            "/unused".into(),
        );
        let tracker = VibeProcesses::start(&mut config, &monitor).await.unwrap();
        let mut first = sleeping_child();
        let mut second = sleeping_child();
        let first_identity = vw_procmon::identity(first.id().unwrap()).unwrap();
        let second_identity = vw_procmon::identity(second.id().unwrap()).unwrap();
        let (_, token) = config
            .extra_env
            .last()
            .unwrap()
            .1
            .to_str()
            .unwrap()
            .split_once(':')
            .unwrap();
        let receipt = |session: &str, process: ProcessRef| {
            serde_json::json!({
                "token":token, "session":session, "id":"background", "command":"test process",
                "pid":process.pid, "startToken":process.start.0,
            })
        };
        let (one, two) = tokio::join!(
            send(&config, receipt("first-chat", first_identity)),
            send(&config, receipt("second-chat", second_identity)),
        );
        let first_live = tracker.live("first-chat");
        let second_live = tracker.live("second-chat");
        let first_registered = monitor.registry().for_session("first-chat");
        let second_registered = monitor.registry().for_session("second-chat");
        first.kill().await.unwrap();
        second.kill().await.unwrap();
        first.wait().await.unwrap();
        second.wait().await.unwrap();
        assert_eq!((one.as_str(), two.as_str()), ("ok\n", "ok\n"));
        assert_eq!(first_live.len(), 1);
        assert_eq!(second_live.len(), 1);
        assert_eq!(first_live[0].process, first_identity);
        assert_eq!(second_live[0].process, second_identity);
        assert_eq!(first_registered.len(), 1);
        assert_eq!(second_registered.len(), 1);
        assert_eq!(first_registered[0].process, first_identity);
        assert_eq!(second_registered[0].process, second_identity);
    }
}
