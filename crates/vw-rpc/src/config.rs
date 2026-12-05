//! Connection tuning: frame limit, timeouts, queue sizes, wedge rules.
//!
//! Depends on: `stderr_ring::StderrLimits`. Called by: callers building a connection (the
//! supervisor, tests).
//! Invariant: every value is bounded; there is no "wait forever" setting.

use std::time::Duration;

use crate::stderr_ring::{Redactions, StderrLimits};

/// Methods whose unanswered request means the server is wedged, not just slow.
///
/// `callback/result`: Vibe Work treats a callback answer that gets no response in time as a
/// stopped server, so the supervisor restarts it and the turn does not wait without end.
pub const DEFAULT_WEDGE_METHODS: &[&str] = &["callback/result"];

/// Budget of a request that pins plugins (see [`DEFAULT_LONG_METHODS`]).
pub const SESSION_OPEN_TIMEOUT: Duration = Duration::from_secs(120);

/// Methods that need more than the ordinary 30 s request timeout.
///
/// `mcp_catalog/login` (and its alias `mcp/login`) answers only after the user finished the sign-in in
/// the browser: Vibe 2.26.0 waits up to 600 s for the OAuth callback (`core/auth/mcp_oauth.py:44`,
/// `_CALLBACK_TIMEOUT_SECONDS`). 660 s leaves Vibe the time to answer its own timeout.
///
/// Opening a session with the current plugins (`session/start`, `session/continue`, `session/fork`) and re-pinning a
/// chat's plugins (`plugin/reload`) make Vibe copy every plugin file not yet in its package store and flush each one
/// to disk (`mistralai_vibe_local_harness/vibe/plugins/_store.py` `ingest`, one `fsync` per file and per folder),
/// which happens on the first start in a fresh Vibe home and after plugin content changes. On a busy or slow disk that
/// took 7-42 s on a loaded test machine; when the request gives up, Vibe cancels the open half way. 120 s leaves room
/// for a slow disk without letting a wedged server hang a start for minutes.
///
/// A chat's first `turn/start` answers only after Vibe's deferred session setup (a copy's folder, the first-turn
/// fetches, the model pin) and the session's promotion to a stored one (`_unified_harness_backend_adapter.py`
/// `_start_turn`); Vibe runs the turn even when the request gave up, so it gets the same budget as an open.
pub const DEFAULT_LONG_METHODS: &[(&str, Duration)] = &[
    // The model proxy bounds compaction at 60 s; leave time for Vibe to persist its result
    // and answer with either the summary or the explicit proxy failure.
    ("session/compact", Duration::from_secs(90)),
    ("session/start", SESSION_OPEN_TIMEOUT),
    ("session/continue", SESSION_OPEN_TIMEOUT),
    ("session/fork", SESSION_OPEN_TIMEOUT),
    ("plugin/reload", SESSION_OPEN_TIMEOUT),
    ("turn/start", SESSION_OPEN_TIMEOUT),
    ("mcp_catalog/login", Duration::from_secs(660)),
    ("mcp/login", Duration::from_secs(660)),
];

/// Vibe answers a manual shell run after stopping the command and recording its effects.
/// Leave room for that settlement after Vibe's own execution deadline.
pub(crate) fn manual_shell_reply_timeout(
    method: &str,
    params: &serde_json::Value,
) -> Option<Duration> {
    if method != "session/shellCommand"
        || params.get("action").is_some_and(|action| action != "run")
    {
        return None;
    }
    // Vibe's shell parameters accept at most 600 seconds. The adapter runs for 30
    // seconds when timeoutSeconds is absent, independently of our RPC deadline.
    let seconds = params["timeoutSeconds"]
        .as_f64()
        .filter(|seconds| *seconds > 0.0 && *seconds <= 600.0)
        .unwrap_or(30.0);
    Some(Duration::from_secs_f64(seconds) + Duration::from_secs(5))
}

/// Tuning for one connection. `Default` gives production values.
#[derive(Debug, Clone)]
pub struct ConnectionConfig {
    /// Stop an attached Vibe session before channel close or process EOF. Enabled by the supervisor;
    /// raw transport peers can leave this off. A failed check makes the process dead for its owner to kill.
    /// Direct turn/subagent interrupts have a separate finite fatal budget, overriding request options.
    pub interrupt_before_close: bool,
    /// Total budget for draining admitted requests, interrupt acknowledgement and idle verification.
    /// Also caps interrupts made *during* channel close. Default 5 s.
    pub close_timeout: Duration,
    /// Fatal cap for direct app Stop interrupts before channel close. Vibe 3.1.5 may wait five seconds for its
    /// core turn before interrupt/recovery work, so the default is seven seconds; channel close keeps its own cap.
    pub direct_interrupt_timeout: Duration,
    /// Longest accepted frame (content bytes, newline excluded). Longer frames are discarded and
    /// reported as a gap. Default 64 MiB: a long session's `session/read` carries its history.
    pub max_frame_bytes: usize,
    /// Timeout for requests that do not set their own. Default 30 s.
    pub default_timeout: Duration,
    /// Timeout for one stdin write; expiry means the server stopped reading (dead). Default 5 s,
    /// the same bound ShellX uses (`provider_sessions.rs:54 @ e38c2b5c`).
    pub write_timeout: Duration,
    /// Frames queued for the writer before senders wait. Default 1024.
    pub outbound_queue: usize,
    /// Items buffered per subscriber; a subscriber that falls this far behind is dropped.
    /// Default 4096.
    pub subscriber_capacity: usize,
    /// After stdout EOF, how long to wait for the exit status and the last stderr lines before
    /// declaring the server dead. Default 2 s.
    pub exit_grace: Duration,
    /// How many stderr lines a death report carries. Default 40.
    pub death_stderr_lines: usize,
    /// stderr ring limits.
    pub stderr: StderrLimits,
    /// Secret values (the API key) replaced in captured stderr before it is stored.
    pub stderr_redactions: Redactions,
    /// Methods whose timeout declares the server dead (see [`DEFAULT_WEDGE_METHODS`]).
    pub wedge_methods: Vec<String>,
    /// Methods with their own default timeout instead of `default_timeout` (see
    /// [`DEFAULT_LONG_METHODS`]); a request's own `RequestOptions::timeout` normally wins.
    /// Opted-in interrupt requests remain capped at the appropriate close or direct interrupt budget.
    pub method_timeouts: Vec<(String, Duration)>,
    /// Unanswered requests allowed at once on one channel of a multiplexed process; more wait for a
    /// free slot (inside their own timeout). Default 64. Why: Vibe's `multiplex.py` gives each channel
    /// an inbox of 256 client messages and closes a channel whose inbox is full
    /// (`_CHANNEL_INBOX_SIZE`); a channel's server handles requests concurrently, so the inbox only
    /// fills when far more frames arrive than it can take in. Plain connections have no such bound.
    pub channel_max_in_flight: usize,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            interrupt_before_close: false,
            close_timeout: Duration::from_secs(5),
            direct_interrupt_timeout: Duration::from_secs(7),
            max_frame_bytes: 64 * 1024 * 1024,
            default_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(5),
            outbound_queue: 1024,
            subscriber_capacity: 4096,
            exit_grace: Duration::from_secs(2),
            death_stderr_lines: 40,
            stderr: StderrLimits::default(),
            stderr_redactions: Redactions::default(),
            wedge_methods: DEFAULT_WEDGE_METHODS
                .iter()
                .map(|m| (*m).to_owned())
                .collect(),
            method_timeouts: DEFAULT_LONG_METHODS
                .iter()
                .map(|(m, t)| ((*m).to_owned(), *t))
                .collect(),
            channel_max_in_flight: 64,
        }
    }
}

/// What a request timeout means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutPolicy {
    /// The request fails with `RpcError::Timeout`; the connection stays up.
    Fail,
    /// The server is declared dead (`DeathCause::Wedged`).
    ServerDead,
}

/// Per-request overrides. With `interrupt_before_close`, turn/subagent interrupts always have a
/// fatal timeout capped at `close_timeout`; options cannot extend that budget or make it nonfatal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestOptions {
    /// Timeout; `None` uses the connection default.
    pub timeout: Option<Duration>,
    /// Timeout meaning; `None` uses the wedge list (wedge methods are fatal, others fail).
    pub on_timeout: Option<TimeoutPolicy>,
}

impl RequestOptions {
    /// Options with only a timeout set.
    #[must_use]
    pub fn timeout(timeout: Duration) -> Self {
        Self {
            timeout: Some(timeout),
            on_timeout: None,
        }
    }
}
