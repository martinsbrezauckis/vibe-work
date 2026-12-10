//! The install task: the steps in order, their progress on the view channel, cleanup on failure,
//! and the hand-off to the `on_ready` hook that starts Vibe.
//!
//! Steps (the offer lists exactly these commands):
//! 1. Download uv: Astral's archive, SHA-256 checked before unpacking; only `uv(.exe)` is taken out.
//! 2. Install Python: `uv python install <py> --no-bin` (+ `--no-registry` on Windows: no PEP 514 registry entry)
//!    into the install folder (`UV_PYTHON_INSTALL_DIR`); nothing on PATH.
//! 3. Create the environment: `uv venv --python <py> --no-project --no-config --clear <venv>` (no Python download
//!    here; `--clear` replaces a venv an earlier attempt left in the app-owned install folder).
//! 4. Install Vibe: `uv pip install --require-hashes --only-binary:all: --no-deps --compile-bytecode --link-mode
//!    copy --index-url https://pypi.org/simple --no-config -r requirements.txt` (every package and hash pinned; no
//!    source builds; `--no-deps`: the file is the complete install set, so a security override in it is installed
//!    even where `mistral-vibe`'s own metadata pins the older version, and nothing outside the file is resolved in;
//!    bytecode compiled once so the first start is fast; copies, so the uv cache can go).
//! 5. Check: the `mistral_vibe-<version>.dist-info` and the server executable exist; sizes; `installed.json`.
//! 6. Start Vibe: the `on_ready` hook. Its seconds go on from the install's own count while it waits (the first start
//!    after an install can take a minute or more on Windows while antivirus software checks the new files). A start
//!    cannot be cancelled: Cancel is refused from this step on.
//!
//! Try again after a failed start ([`crate::VibeInstaller::retry_start`]): only step 6 runs again, with the server
//! and the `installed` view the failed start kept, without a new offer. A failed first start at app start is reported
//! the same way ([`crate::VibeInstaller::start_failed`]). A confirmed offer over this version's complete install
//! (`installed.json` matches the pinned requirements and uv) also skips steps 1-5 ([`reusable`]).
//!
//! Every uv step: `UV_NO_CONFIG=1` (a user's uv.toml / index settings cannot redirect it), `UV_CACHE_DIR` in the
//! install folder, `UV_SYSTEM_CERTS=1` (the OS trust store, so corporate CAs work), `UV_NO_PROGRESS=1`, the proxy
//! and certificate variables of the allowlist ([`crate::steps::environment`]).
//!
//! A Vibe **update** ([`Slot::Update`]) runs the same steps into its own version folder next to the
//! running install, with one difference in step 1: the hash-locked requirements file comes from the release channel
//! and must have the SHA-256 the signed manifest states before anything else is downloaded. Its progress goes to the
//! view's `update` part (the running Vibe and the setup phase stay as they are); it ends with `active.json` written
//! (the next start uses it) instead of a start.
//!
//! A runtime **refresh** ([`Slot::Refresh`], [`crate::refresh`]) runs steps 1-5 for the running version into a second
//! venv of the same folder (`venv-<hash>`), from the embedded requirements; step 1 keeps the install's uv when it is
//! the pinned version (only packages change). It reports nothing on the view. Before
//! its commit the new server must answer the version probe as the pinned Vibe; the commit switches `installed.json`
//! to it (the next start uses it). A failure removes only the new venv; the running install is never touched.
//!
//! Depends on: [`crate::fetch`], [`crate::steps`], [`crate::layout`], [`crate::manager`]. Called by: the manager.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing::{info, warn};

use crate::fetch::{self, FetchError};
use crate::layout::{Installed, Layout, has_dist_info, tree_bytes};
use crate::manager::{Inner, Limits};
use crate::pin::{Sources, UvAsset};
use crate::steps::{self, Step, StepError, Tail};
use crate::view::{FailKind, InstallPhase, InstallSource, VibeUpdatePhase};

pub(crate) const TOTAL: u32 = 6;
/// The last step of an install: Vibe's first start.
pub(crate) const START_STEP: &str = "Start Vibe";
/// An update has no start step (it starts with Vibe Work's next start).
const UPDATE_TOTAL: u32 = 5;

/// Which part of the view an install reports to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    /// The install at setup (the main phase).
    Setup,
    /// A Vibe update next to the running install.
    Update,
    /// The running version's environment rebuilt from newer requirements, beside the running one.
    Refresh,
}

/// One install to run.
pub(crate) struct Job {
    pub(crate) sources: Sources,
    pub(crate) layout: Layout,
    pub(crate) slot: Slot,
    /// The requirements file to download and check (updates); `None`: `sources.requirements` (the embedded pin).
    pub(crate) requirements: Option<UvAsset>,
}

pub(crate) fn installing(
    step: &str,
    index: u32,
    elapsed_ms: u64,
    output_tail: String,
) -> InstallPhase {
    InstallPhase::Installing {
        step: step.to_owned(),
        index,
        total: TOTAL,
        elapsed_ms,
        output_tail,
    }
}

pub(crate) fn update_installing(
    step: &str,
    index: u32,
    elapsed_ms: u64,
    output_tail: String,
) -> VibeUpdatePhase {
    VibeUpdatePhase::Installing {
        step: step.to_owned(),
        index,
        total: UPDATE_TOTAL,
        elapsed_ms,
        output_tail,
    }
}

/// The uv commands of steps 2-4, as they run.
pub(crate) fn steps(sources: &Sources, layout: &Layout, limits: &Limits) -> Vec<Step> {
    let uv = layout.uv_dir().join(fetch::uv_name());
    let os = |s: &str| OsString::from(s);
    let mut python_args = vec![
        os("python"),
        os("install"),
        os(&sources.python),
        os("--no-bin"),
    ];
    if cfg!(windows) {
        python_args.push(os("--no-registry"));
    }
    vec![
        Step {
            name: format!("Install Python {}", sources.python),
            program: uv.clone(),
            args: python_args,
            limit: limits.python,
        },
        Step {
            name: "Create the environment".to_owned(),
            program: uv.clone(),
            args: vec![
                os("venv"),
                os("--python"),
                os(&sources.python),
                os("--no-project"),
                os("--no-config"),
                // Only ever the app-owned `<install folder>/venv`: a venv left by an earlier attempt is replaced
                // instead of failing the step (uv refuses an existing venv without it).
                os("--clear"),
                layout.venv().into_os_string(),
            ],
            limit: limits.venv,
        },
        Step {
            name: format!("Install Vibe {}", sources.vibe_version),
            program: uv,
            args: vec![
                os("pip"),
                os("install"),
                os("--python"),
                layout.venv_python().into_os_string(),
                os("--require-hashes"),
                os("--only-binary"),
                os(":all:"),
                // The requirements file is the complete, hash-locked set (generate_pin.py checks it against the
                // wheel's Requires-Dist and applies its SECURITY_OVERRIDES); see step 4 above.
                os("--no-deps"),
                os("--compile-bytecode"),
                os("--link-mode"),
                os("copy"),
                os("--index-url"),
                os(&sources.index_url),
                os("--no-config"),
                os("-r"),
                layout.requirements().into_os_string(),
            ],
            limit: limits.packages,
        },
    ]
}

fn uv_env(inner: &Inner, layout: &Layout, step_index: usize) -> Vec<(OsString, OsString)> {
    let dir = layout.install_dir();
    let mut own: Vec<(String, OsString)> = vec![
        ("UV_NO_CONFIG".into(), "1".into()),
        ("UV_NO_PROGRESS".into(), "1".into()),
        ("UV_SYSTEM_CERTS".into(), "1".into()),
        ("UV_CACHE_DIR".into(), dir.join("cache").into_os_string()),
        (
            "UV_PYTHON_INSTALL_DIR".into(),
            dir.join("python").into_os_string(),
        ),
        (
            "UV_PYTHON_BIN_DIR".into(),
            dir.join("python-bin").into_os_string(),
        ),
        ("UV_PYTHON_PREFERENCE".into(), "only-managed".into()),
        // Only step 2 may download a Python; later steps use the one installed.
        (
            "UV_PYTHON_DOWNLOADS".into(),
            if step_index == 0 {
                "automatic"
            } else {
                "never"
            }
            .into(),
        ),
    ];
    own.extend(inner.config.extra_env.iter().cloned());
    steps::environment(inner.config.parent_env.iter().cloned(), &own)
}

pub(crate) struct Run<'a> {
    pub(crate) inner: &'a Arc<Inner>,
    pub(crate) started: Instant,
    pub(crate) slot: Slot,
}

impl Run<'_> {
    fn progress(&self, step: &str, index: u32, tail: String) {
        let mut state = self.inner.lock();
        let elapsed = millis(self.started);
        match self.slot {
            Slot::Setup if matches!(state.phase, InstallPhase::Installing { .. }) => {
                state.phase = installing(step, index, elapsed, tail);
            }
            Slot::Update if matches!(state.update, VibeUpdatePhase::Installing { .. }) => {
                state.update = update_installing(step, index, elapsed, tail);
            }
            _ => return,
        }
        self.inner.publish(&state);
    }
}

fn millis(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub(crate) struct Failure {
    pub(crate) step: String,
    pub(crate) kind: FailKind,
    pub(crate) error: String,
    pub(crate) tail: String,
    /// The failed uv step's exit code (`None`: no step failed, or it ended without one).
    pub(crate) exit_code: Option<i32>,
}

/// The install, from the download to the start. Publishes progress; ends in `installed` or `failed`.
pub(crate) async fn install(inner: Arc<Inner>, job: Job, cancel: watch::Receiver<bool>) {
    let started = Instant::now();
    let run = Run {
        inner: &inner,
        started,
        slot: job.slot,
    };
    if job.slot == Slot::Update {
        let outcome = install_steps(&run, &job, cancel).await;
        update_outcome(&inner, &job.layout, outcome);
        return;
    }
    let layout = &job.layout;
    let outcome = match reusable(&job) {
        Some(record) => {
            info!("the install is complete; only Vibe is started again");
            Ok(record)
        }
        None => install_steps(&run, &job, cancel).await,
    };
    match outcome {
        Ok(record) => {
            info!(
                ms = record.install_ms,
                bytes = record.disk_bytes,
                "Vibe installed"
            );
            if let Err(error) = layout.clear_choice() {
                // The install is whole, but the saved choice of the earlier Vibe stays and the next start would
                // pick that one: the person is told, and Try again finds the install complete.
                warn!(%error, "the earlier Vibe choice could not be removed");
                let failure = disk("Check the install", &error);
                let mut state = inner.lock();
                state.cancel = None;
                state.phase = InstallPhase::Failed {
                    step: failure.step,
                    kind: failure.kind,
                    error: failure.error,
                    output_tail: failure.tail,
                };
                inner.publish(&state);
                return;
            }
            let installed = InstallPhase::Installed {
                version: record.version,
                server: record.server.display().to_string(),
                source: InstallSource::Private,
                disk_bytes: Some(record.disk_bytes),
                install_ms: Some(record.install_ms),
                warning: None,
            };
            start(&inner, record.server, installed, START_STEP, TOTAL, started).await;
        }
        Err(failure) => {
            warn!(step = %failure.step, kind = ?failure.kind, error = %failure.error, "Vibe install failed");
            if let Err(error) = layout.remove_unfinished() {
                warn!(%error, "the unfinished install folder could not be removed");
            }
            let mut state = inner.lock();
            state.cancel = None;
            state.phase = InstallPhase::Failed {
                step: failure.step,
                kind: failure.kind,
                error: failure.error,
                output_tail: failure.tail,
            };
            inner.publish(&state);
        }
    }
}

/// This version's finished install, when it was made from exactly the pinned requirements and uv: a retry after a
/// failed start uses it as it is (re-running the steps would only repeat the downloads and make the next start cold
/// again). `None` for anything else, which runs the full install.
fn reusable(job: &Job) -> Option<Installed> {
    job.layout.installed().filter(|record| {
        record.requirements_sha256 == job.sources.requirements_sha256
            && record.uv == job.sources.uv_version
    })
}

/// The end of an update install: `active.json` names the new version (the next start uses it) and the update
/// part says `installed`; or `failed` with the unfinished folder removed. The running Vibe is never touched.
fn update_outcome(inner: &Inner, layout: &Layout, outcome: Result<Installed, Failure>) {
    let outcome = outcome.and_then(|record| {
        crate::layout::save_active(&layout.root, &record.version)
            .map(|()| record)
            .map_err(|e| disk("Check the install", &e))
    });
    let phase = match outcome {
        Ok(record) => {
            info!(version = %record.version, ms = record.install_ms, "Vibe update installed; used from the next start");
            VibeUpdatePhase::Installed {
                version: record.version,
            }
        }
        Err(failure) => {
            warn!(step = %failure.step, kind = ?failure.kind, error = %failure.error, "Vibe update failed");
            if let Err(error) = layout.remove_unfinished() {
                warn!(%error, "the unfinished update folder could not be removed");
            }
            VibeUpdatePhase::Failed {
                step: failure.step,
                kind: failure.kind,
                error: failure.error,
                output_tail: failure.tail,
            }
        }
    };
    let mut state = inner.lock();
    state.cancel = None;
    state.update = phase;
    inner.publish(&state);
}

/// Runs the `on_ready` hook and publishes `installed` (or `failed` with kind `start`, keeping what to start again for
/// [`crate::VibeInstaller::retry_start`]).
pub(crate) async fn start(
    inner: &Arc<Inner>,
    server: PathBuf,
    installed: InstallPhase,
    step: &str,
    index: u32,
    counted_from: Instant,
) {
    {
        let mut state = inner.lock();
        // A start cannot be cancelled: Cancel is refused from here on (`VibeInstaller::cancel`).
        state.cancel = None;
        state.phase = installing(step, index, millis(counted_from), String::new());
        inner.publish(&state);
    }
    let outcome = match inner.on_ready() {
        Some(hook) => waiting_start(inner, hook(server.clone()), step, index, counted_from).await,
        None => Ok(()),
    };
    let mut state = inner.lock();
    state.cancel = None;
    let output_tail = std::mem::take(&mut state.start_output);
    state.phase = match outcome {
        Ok(()) => {
            state.start_again = None;
            installed
        }
        Err(error) => {
            state.start_again = Some((server, installed));
            InstallPhase::Failed {
                step: step.to_owned(),
                kind: FailKind::for_start(&error),
                error,
                output_tail,
            }
        }
    };
    if let InstallPhase::Installed {
        source: InstallSource::Private,
        ..
    } = &state.phase
    {
        if let Some(support) = state.deferred_support.take() {
            state.support = support;
        }
    } else if matches!(
        state.phase,
        InstallPhase::Installed {
            source: InstallSource::Existing,
            ..
        }
    ) {
        state.deferred_support = None;
    }
    inner.publish(&state);
}

/// Shown under a start that takes longer than [`SLOW_START`]: the first start after an install reads every new file
/// cold, and antivirus software checks each one first (42.6 s measured on a fresh Windows 11 with Defender).
const SLOW_START_NOTE: &str = "The first start after an install can take a few minutes while the computer checks the new files.";
const SLOW_START: Duration = Duration::from_secs(5);

/// Waits for the start hook while the elapsed time keeps counting on the view (once a second, on from
/// `counted_from`: the install's own count when the start follows it), so a slow first start reads as progress rather
/// than a stalled screen. The slow-start note goes by the start's own time.
async fn waiting_start(
    inner: &Arc<Inner>,
    start: impl std::future::Future<Output = Result<(), String>>,
    step: &str,
    index: u32,
    counted_from: Instant,
) -> Result<(), String> {
    let started = Instant::now();
    tokio::pin!(start);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            outcome = &mut start => return outcome,
            _ = tick.tick() => {
                let elapsed = started.elapsed();
                let note = if elapsed >= SLOW_START { SLOW_START_NOTE } else { "" };
                let mut state = inner.lock();
                if matches!(state.phase, InstallPhase::Installing { .. }) {
                    state.phase = installing(step, index, millis(counted_from), note.to_owned());
                    inner.publish(&state);
                }
            }
        }
    }
}

pub(crate) fn fail(step: &str, kind: FailKind, error: String, tail: String) -> Failure {
    Failure {
        step: step.to_owned(),
        kind,
        error,
        tail,
        exit_code: None,
    }
}

fn disk(step: &str, error: &std::io::Error) -> Failure {
    fail(step, FailKind::Disk, error.to_string(), String::new())
}

/// Steps 1-5: download, uv steps, check. Ends with `installed.json` written (the commit point); a refresh's new
/// server must first answer as the pinned Vibe ([`crate::refresh::answers_as`]).
pub(crate) async fn install_steps(
    run: &Run<'_>,
    job: &Job,
    cancel: watch::Receiver<bool>,
) -> Result<Installed, Failure> {
    let (sources, layout) = (&job.sources, &job.layout);
    download_uv(run, job, cancel.clone()).await?;
    run_uv_steps(run, sources, layout, cancel).await?;
    let record = finish(run, sources, layout)?;
    if run.slot == Slot::Refresh {
        crate::refresh::answers_as(run.inner, &record).await?;
    }
    layout
        .save_installed(&record)
        .map_err(|e| disk("Check the install", &e))?;
    Ok(record)
}

/// Kind of a failed download.
fn fetch_kind(error: &FetchError) -> FailKind {
    match error {
        FetchError::Network { .. } | FetchError::Status { .. } | FetchError::ProxyUnreachable => {
            FailKind::Network
        }
        FetchError::Checksum { .. } | FetchError::TooLarge(_) | FetchError::Archive(_) => {
            FailKind::Checksum
        }
        FetchError::Refused { .. } => FailKind::Refused,
        FetchError::Timeout(_) => FailKind::Timeout,
        FetchError::Disk { .. } => FailKind::Disk,
    }
}

/// Step 1: a fresh install folder, the requirements file (embedded, or for an update downloaded and checked against
/// the signed SHA-256 first), uv downloaded (checksum first) and unpacked.
async fn download_uv(
    run: &Run<'_>,
    job: &Job,
    mut cancel: watch::Receiver<bool>,
) -> Result<(), Failure> {
    let (sources, layout) = (&job.sources, &job.layout);
    let dir = layout.install_dir();
    let first = match job.slot {
        Slot::Setup | Slot::Refresh => "Download uv",
        Slot::Update => "Download the requirements and uv",
    };
    layout.remove_unfinished().map_err(|e| disk(first, &e))?;
    for sub in ["dl", "uv"] {
        std::fs::create_dir_all(dir.join(sub)).map_err(|e| disk(first, &e))?;
    }
    let requirements = layout.requirements();
    match &job.requirements {
        None => {
            std::fs::write(&requirements, &sources.requirements).map_err(|e| disk(first, &e))?;
        }
        Some(asset) => {
            run.progress(first, 1, format!("{} from {}", asset.sha256, asset.url));
            let fetched = tokio::select! {
                result = fetch::download(asset, &requirements, run.inner.config.limits.download, |_| {}) => result,
                _ = cancel.wait_for(|c| *c) => {
                    return Err(fail(first, FailKind::Cancelled, "cancelled".into(), String::new()));
                }
            };
            fetched.map_err(|e| {
                fail(
                    first,
                    fetch_kind(&e),
                    format!("the requirements file: {e}"),
                    String::new(),
                )
            })?;
        }
    }
    if job.slot == Slot::Refresh && installed_uv_is_pinned(job) {
        // Only the packages change: the install's uv is the pinned version (checked when it was installed).
        return Ok(());
    }
    let archive = dir.join("dl").join(format!("uv.{}", sources.uv.archive));
    let mut next_report = 0_u64;
    let download = fetch::download(
        &sources.uv,
        &archive,
        run.inner.config.limits.download,
        |received| {
            if received >= next_report {
                next_report = received + 1024 * 1024;
                let tail = format!(
                    "{} of {} bytes from {}",
                    received, sources.uv.bytes, sources.uv.url
                );
                run.progress(first, 1, tail);
            }
        },
    );
    let fetched = tokio::select! {
        result = download => result,
        _ = cancel.wait_for(|c| *c) => {
            return Err(fail(first, FailKind::Cancelled, "cancelled".into(), String::new()));
        }
    };
    fetched.map_err(|error| fail(first, fetch_kind(&error), error.to_string(), String::new()))?;
    fetch::unpack_uv(&archive, &sources.uv.archive, &layout.uv_dir())
        .map_err(|e| fail(first, FailKind::Checksum, e.to_string(), String::new()))?;
    Ok(())
}

/// The finished install's uv is there and is the version the job installs with.
fn installed_uv_is_pinned(job: &Job) -> bool {
    job.layout
        .installed()
        .is_some_and(|record| record.uv == job.sources.uv_version)
        && job.layout.uv_dir().join(fetch::uv_name()).is_file()
}

/// Steps 2-4: the uv commands, with their progress and output tail.
async fn run_uv_steps(
    run: &Run<'_>,
    sources: &Sources,
    layout: &Layout,
    cancel: watch::Receiver<bool>,
) -> Result<(), Failure> {
    let dir = layout.install_dir();
    for (index, step) in steps(sources, layout, &run.inner.config.limits)
        .iter()
        .enumerate()
    {
        let number = u32::try_from(index).unwrap_or(0) + 2;
        run.progress(&step.name, number, step.display(&dir));
        let env = uv_env(run.inner, layout, index);
        let mut tail = Tail::default();
        let mut lines_since = 0_u32;
        let mut shown = Tail::default();
        let result = steps::run(step, &env, &dir, cancel.clone(), &mut tail, |line| {
            shown.push_line(line);
            lines_since += 1;
            if lines_since >= 5 {
                lines_since = 0;
                run.progress(&step.name, number, shown.text());
            }
        })
        .await;
        result.map_err(|error| {
            let exit_code = match error {
                StepError::Failed(code) => code,
                _ => None,
            };
            let kind = match error {
                StepError::Timeout(_) => FailKind::Timeout,
                StepError::Cancelled => FailKind::Cancelled,
                StepError::Failed(_) | StepError::Spawn(_) => network_or_step(&tail.text()),
            };
            Failure {
                exit_code,
                ..fail(
                    &step.name,
                    kind,
                    format!("{} did not finish: {error}", step.name),
                    tail.text(),
                )
            }
        })?;
    }
    Ok(())
}

/// Step 5: Vibe and its server are there; the download and cache go. The record is written by the caller.
fn finish(run: &Run<'_>, sources: &Sources, layout: &Layout) -> Result<Installed, Failure> {
    let dir = layout.install_dir();
    let check = "Check the install";
    run.progress(check, 5, String::new());
    if !has_dist_info(&layout.venv(), "mistral_vibe", &sources.vibe_version)
        || !layout.server().is_file()
    {
        return Err(fail(
            check,
            FailKind::Step,
            format!(
                "mistral-vibe {} or its app server is missing after the install",
                sources.vibe_version
            ),
            String::new(),
        ));
    }
    for sub in ["dl", "cache"] {
        let _ = std::fs::remove_dir_all(dir.join(sub));
    }
    let record = Installed {
        version: sources.vibe_version.clone(),
        server: layout.server(),
        uv: sources.uv_version.clone(),
        requirements_sha256: sources.requirements_sha256.clone(),
        disk_bytes: tree_bytes(&dir),
        install_ms: millis(run.started),
        finished_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    };
    Ok(record)
}

/// uv's own words for a connection problem make the failure a network one (clear message, "check your
/// connection or proxy"), everything else a step failure.
fn network_or_step(tail: &str) -> FailKind {
    let lower = tail.to_ascii_lowercase();
    let network = [
        "failed to fetch",
        "dns error",
        "connection refused",
        "error sending request",
        "tcp connect error",
        "network is unreachable",
        "timed out",
        "proxy",
        "certificate",
    ];
    if network.iter().any(|n| lower.contains(n)) {
        FailKind::Network
    } else {
        FailKind::Step
    }
}

#[cfg(test)]
#[path = "run_choice_tests.rs"]
mod choice_tests;
