//! Supervisor configuration, its errors and its observable state.
//!
//! Depends on: vw-rpc, vw-protocol, `backoff`, `env`. Called by: the app (builds a config from
//! settings), tests, and `supervisor`.
//! Invariant: nothing here holds the API key; the key comes from the `SecretProvider` at each
//! start.

use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use vw_protocol::{InitializeParams, ServerInfo};
use vw_rpc::{ConnectionConfig, DeathReport, ExitInfo, RpcError, ServerRequestHandler};

use crate::backoff::Backoff;
use crate::env::{EnvError, SecretError};
use crate::handshake::default_initialize_params;

type LaunchCheck = dyn Fn(&Path) -> Result<(), String> + Send + Sync;
type DeferredProxyEnvironment =
    dyn Fn() -> Pin<Box<dyn Future<Output = ProxyLaunchEnvironment> + Send>> + Send + Sync;

/// A checked child proxy environment and its exact owned relay capabilities.
pub struct ProxyLaunchEnvironment {
    /// Proxy and bypass variables for the child.
    pub variables: Vec<(String, OsString)>,
    /// Exact owned capabilities permitted in the proxy variables.
    pub relay_urls: Vec<OsString>,
}

/// Everything needed to run and restart one `vibe-app-server`.
pub struct SupervisorConfig {
    /// The server executable (from `Discovery`). Must be absolute; `Supervisor::start`
    /// canonicalizes it and spawns exactly that path.
    pub program: PathBuf,
    /// The app's own launches require the Vibe safety adapter regardless of the selected executable's filename.
    /// A protocol fixture may leave this false to use its explicit direct test-server route. A named Vibe server
    /// still requires the adapter either way.
    pub require_guarded_vibe: bool,
    /// The Vibe version the app needs, named in the refusal of an install that cannot run with the app's guards.
    /// The hosts set it from the install pin; a fixture without one gets a refusal that names no version.
    pub required_vibe: Option<String>,
    /// Optional launcher argv placed before the program (e.g. a bubblewrap sandbox in tests).
    pub launcher: Vec<OsString>,
    /// Extra server arguments.
    pub extra_args: Vec<OsString>,
    /// `VIBE_HOME` for the server. Tests and dev runs use their own homes, never `~/.vibe`.
    pub vibe_home: PathBuf,
    /// `HOME` override (test isolation); `None` keeps the user's.
    pub home: Option<PathBuf>,
    /// Working directory of the server process.
    pub cwd: PathBuf,
    /// Explicit variables from our own code (validated against the hijack list).
    pub extra_env: Vec<(String, OsString)>,
    /// Exact current key-service relay capabilities allowed in proxy variables only.
    /// Never populate this from inherited or user-configured proxy values; never log it.
    pub proxy_relays: Vec<OsString>,
    /// Obtains the first launch's checked proxy environment after the vault can verify it.
    /// The supervisor holds that same environment for later child restarts.
    pub deferred_proxy_environment: Option<Arc<DeferredProxyEnvironment>>,
    /// Parent environment to filter; `None` reads this process's environment at each start.
    pub parent_env: Option<Vec<(OsString, OsString)>>,
    /// Our `initialize` params.
    pub initialize: InitializeParams,
    /// Transport tuning (the key is added to its stderr redactions at each start).
    pub connection: ConnectionConfig,
    /// Bound for the `initialize` answer of a restarted server (after a crash, the server's files are warm).
    pub handshake_timeout: Duration,
    /// Bound for the `initialize` answer of the first server this supervisor starts ([`crate::Supervisor::start`],
    /// [`crate::Supervisor::launch_installed`]). The first start after an install or a reboot reads every file of
    /// the new environment cold, and antivirus software scans each one first: a fresh Windows 11 with Defender
    /// real-time protection took 42.6 s where later starts took 0.2-2.2 s. The bound used is the larger of this
    /// and `handshake_timeout` ([`SupervisorConfig::handshake_bound`]).
    pub first_handshake_timeout: Duration,
    /// Restart policy.
    pub backoff: Backoff,
    /// After closing stdin, how long the server may take to exit before it is killed.
    pub shutdown_grace: Duration,
    /// Unix crash containment (`child.rs`): when THIS process dies without stopping the server, a
    /// watchdog waits this long for the server's graceful exit on stdin EOF, then kills the server's
    /// process group. `None` disables it (the next start's ledger sweep remains). Default 5 s. Windows
    /// ignores it: the kill-on-close job ends the tree at once.
    pub watchdog_grace: Option<Duration>,
    /// Bound for `session/resume` (a reopen right after a restart can take tens of seconds; allow
    /// enough time for recovery).
    pub resume_timeout: Duration,
    /// The resume wait we expect after a crash, shown with the progress.
    pub resume_expected: Duration,
    /// How often resume progress is published.
    pub progress_interval: Duration,
    /// Server-request handlers, registered on every new connection (restarts included).
    pub handlers: Vec<(String, Arc<dyn ServerRequestHandler>)>,
    /// Core-owned filesystem checks, completed before every first, deferred or restarted server spawn.
    pub before_launch: Option<Arc<LaunchCheck>>,
}

impl SupervisorConfig {
    /// A config with production defaults for the given program, home and working directory.
    #[must_use]
    pub fn new(program: PathBuf, vibe_home: PathBuf, cwd: PathBuf) -> Self {
        Self {
            program,
            require_guarded_vibe: false,
            required_vibe: None,
            launcher: Vec::new(),
            extra_args: Vec::new(),
            vibe_home,
            home: None,
            cwd,
            extra_env: Vec::new(),
            proxy_relays: Vec::new(),
            deferred_proxy_environment: None,
            parent_env: None,
            initialize: default_initialize_params(),
            connection: ConnectionConfig::default(),
            handshake_timeout: Duration::from_secs(30),
            first_handshake_timeout: Duration::from_secs(300),
            backoff: Backoff::default(),
            shutdown_grace: Duration::from_secs(5),
            watchdog_grace: Some(Duration::from_secs(5)),
            resume_timeout: Duration::from_secs(150),
            resume_expected: Duration::from_secs(31),
            progress_interval: Duration::from_secs(1),
            handlers: Vec::new(),
            before_launch: None,
        }
    }

    /// The `initialize` bound of a start: `first` is the first server of this supervisor (the app's start, or the
    /// start right after an install); later starts are restarts. A first start never gets less than a restart.
    #[must_use]
    pub fn handshake_bound(&self, first: bool) -> Duration {
        if first {
            self.first_handshake_timeout.max(self.handshake_timeout)
        } else {
            self.handshake_timeout
        }
    }
}

/// A session whose `session/resume` is in progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovering {
    /// The session being resumed.
    pub session_id: String,
    /// Time since the resume was sent.
    pub elapsed: Duration,
    /// Expected wait, shown with the progress.
    pub expected: Duration,
}

/// What the supervisor is doing; observe it through `Supervisor::state`.
#[derive(Debug, Clone, PartialEq)]
pub enum SupervisorState {
    /// An installed server is waiting for the vault to check the saved network settings.
    WaitingForVault,
    /// First start in progress.
    Starting,
    /// No server to start yet: Vibe is not installed. The user installs it at setup; the
    /// first server starts with [`crate::Supervisor::launch_installed`]. Nothing is spawned in this state.
    NotInstalled {
        /// Why (shown to the user), e.g. "Vibe is not installed yet".
        reason: String,
    },
    /// A server is running and initialized.
    Ready {
        /// Starts so far (1 for the first server; +1 per restart).
        generation: u64,
        /// `initialize` answer of this server (name and version).
        server: ServerInfo,
        /// Tracked sessions that existed before this server started and still need
        /// `session/resume` on it (empty after the first start).
        needs_resume: Vec<String>,
        /// Sessions whose resume is in progress, with elapsed time.
        recovering: Vec<Recovering>,
    },
    /// The server died; a restart is scheduled.
    Restarting {
        /// Restart attempt number since the last stable run (1-based).
        attempt: u32,
        /// Delay before this attempt.
        retry_in: Duration,
        /// How the previous server died.
        last_death: DeathReport,
    },
    /// Shut down on request.
    Stopped {
        /// Exit status of the last server, if known.
        exit: Option<ExitInfo>,
    },
    /// Gave up automatic restarts; explicit chat work can request a fresh attempt.
    Failed {
        /// Restarts tried.
        attempts: u32,
        /// How the last server died, if one ran.
        last_death: Option<DeathReport>,
        /// Last start error (no server output in it).
        reason: String,
    },
}

/// The first words of [`unproven_interpreter_sentence`], with or without a version; a start failure that begins with
/// them is the refusal of an install without a proven Python environment (`vw_vibe_install::FailKind::for_start`).
pub const UNPROVEN_INTERPRETER: &str = "This Vibe install cannot be used: Vibe Work needs ";

/// The one sentence for a Vibe install that cannot run with the app's guards: the setup list, the status bar and a
/// failed start all show it, with the Vibe version the app needs. A version is never shown empty: without one the
/// sentence names the supported version instead.
#[must_use]
pub fn unproven_interpreter_sentence(pinned: &str) -> String {
    let pinned = pinned.trim();
    if pinned.is_empty() {
        return format!(
            "{UNPROVEN_INTERPRETER}its supported Vibe version running in its own Python environment. Let Vibe Work install it, or choose one installed that way."
        );
    }
    format!(
        "{UNPROVEN_INTERPRETER}Vibe {pinned} running in its own Python environment. Let Vibe Work install it, or choose a Vibe {pinned} installed that way."
    )
}

/// Supervisor failure.
#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    /// A named Vibe server has no interpreter that can run the safety adapter. `pinned` is the Vibe version the app
    /// needs ([`SupervisorConfig::required_vibe`]); the sentence names it.
    #[error("{}", unproven_interpreter_sentence(.pinned))]
    UnprovenInterpreter {
        /// The Vibe version the app needs.
        pinned: String,
    },
    /// A core-owned prelaunch check refused to start the server.
    #[error("server startup check failed: {0}")]
    BeforeLaunch(String),
    /// The requested operation is unavailable in the current supervisor state.
    #[error("not supported: {0}")]
    Unsupported(&'static str),
    /// The secret provider failed.
    #[error(transparent)]
    Secret(#[from] SecretError),
    /// An explicit environment variable was refused.
    #[error(transparent)]
    Env(#[from] EnvError),
    /// The private, verified adapter file could not be prepared; no server is spawned.
    #[error("preparing Vibe launch adapter {} failed: {source}", .path.display())]
    AdapterFile {
        /// The content-addressed adapter file.
        path: PathBuf,
        /// The privacy or integrity check that failed.
        source: std::io::Error,
    },
    /// The app-owned startup file for agent command shells could not be prepared.
    #[error("preparing agent shell startup {} failed: {source}", .path.display())]
    ShellStartup {
        /// The managed startup file.
        path: PathBuf,
        /// The filesystem error.
        source: std::io::Error,
    },
    /// The configured program is relative or not an executable file. The supervisor only spawns
    /// an absolute, canonical path (never a bare name: a relative program may resolve against
    /// the child's working directory, where an agent could plant a binary).
    #[error("the server program must be an absolute path to an executable file: {}", .0.display())]
    ProgramNotUsable(PathBuf),
    /// The process could not be started.
    #[error("starting {} failed: {source}", .program.display())]
    Spawn {
        /// argv[0] that failed.
        program: PathBuf,
        /// OS error.
        source: std::io::Error,
    },
    /// The process started but the `initialize` handshake failed. `stderr_tail` is sensitive
    /// server output and is not part of this error's `Display`.
    #[error("initialize handshake failed: {source}")]
    Handshake {
        /// The transport error (boxed: it is large and errors travel by value).
        source: Box<RpcError>,
        /// Exit status, if the process exited.
        exit: Option<ExitInfo>,
        /// Last stderr lines (key redacted).
        stderr_tail: Vec<String>,
    },
    /// No ready server within the wait (state shows why).
    #[error("no ready server: {0}")]
    NotReady(String),
    /// A request on the current connection failed.
    #[error(transparent)]
    Rpc(#[from] RpcError),
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a fresh Windows 11 install with Defender on, the first start answered `initialize` after 42.6 s, and on
    /// a fresh test VM after 100-120 s, so a first start waits up to 300 s while a restart keeps the 30 s bound;
    /// raising the restart bound raises both.
    #[test]
    fn a_first_start_waits_longer_than_a_restart() {
        let mut config = SupervisorConfig::new("/v".into(), "/h".into(), "/c".into());
        assert_eq!(config.handshake_bound(true), Duration::from_secs(300));
        assert_eq!(config.handshake_bound(false), Duration::from_secs(30));
        config.handshake_timeout = Duration::from_secs(400);
        assert_eq!(config.handshake_bound(true), Duration::from_secs(400));
        assert_eq!(config.handshake_bound(false), Duration::from_secs(400));
    }
}
