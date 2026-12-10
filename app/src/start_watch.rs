//! The start watch: a window that never comes up at start is never left silent. Armed at setup, it ends when the main
//! page first connects to the core (`core_subscribe`). Setup itself runs on the UI thread (host files, the Git Bash
//! copy, the main window's `WebView2`), and the UI thread cannot answer a question before setup returns: so the watch
//! asks nothing while setup runs. A slow setup (a busy machine took 60 s and more) is waited for; only a setup that has
//! not returned within [`SETUP_LIMIT`] means the UI thread never left it (restart, as below). Once setup returned, the
//! page's own time starts. On Windows the host configuration is then prepared off the UI thread on the same machine
//! (the Git Bash copy, the program probes): while it is still running and younger than [`SETUP_LIMIT`], a slow page is
//! waited for as well (a busy machine, a virus scanner reading fresh files took 88 s and more), and the page's
//! [`PAGE_LIMIT`] starts when preparation ends. If the page has not connected after [`PAGE_LIMIT`], the main (UI)
//! thread is asked to answer:
//! - it answers: the page is the problem, and it is handled as a page that stopped answering (`page_crash`: reloaded
//!   and the person told; a second time the person is asked);
//! - it does not answer within [`MAIN_LIMIT`]: the UI thread itself is stuck, so nothing can be shown in this process.
//!   The app stops its host (bounded), starts itself again and ends; the next start tells the person once. At most
//!   once per [`AGAIN_WITHIN`], so a start that keeps getting stuck never loops (later ones are only logged).
//!
//! On Windows the restart notice is a desktop notification, so it cannot disable the first-run setup window.
//! Only the start is watched, on purpose: later, a native dialog or menu the person has open can hold the UI thread's
//! queued tasks for as long as it stays open, and that must never restart the app.
//! Depends on: `page_crash`, `vw_host` (instance restart mark, exit), the native dialogs. Called by: setup, lib
//! (`core_subscribe` through `page_connected`).
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager};

/// How long the main page may take to connect after setup before the UI thread is asked.
pub(crate) const PAGE_LIMIT: Duration = Duration::from_secs(45);
/// How long the UI thread may take to answer that question.
pub(crate) const MAIN_LIMIT: Duration = Duration::from_secs(15);
/// How long setup may run on the UI thread before the UI thread counts as stuck inside it. Setup took 60 s to 100 s on
/// a Windows machine kept busy by other programs; judged by the page's 60 s, that start was ended and started again
/// in the middle of setup, and the second start was as slow. Far above those, so only a start that is dead is ended.
pub(crate) const SETUP_LIMIT: Duration = Duration::from_secs(5 * 60);
/// A second stuck start within this time is not restarted again.
pub(crate) const AGAIN_WITHIN: Duration = Duration::from_secs(10 * 60);
/// Pages handled as "stopped answering" before the watch gives up (the second one asks the person first).
const PAGE_ROUNDS: u32 = 2;
/// The marker of the last restart after a stuck start (data folder): "<unix ms>" and, once the person was told, " told".
const MARKER: &str = "start-restart";

/// The notice at the start after such a restart (heading, then the detail); its one button.
const RESTARTED: &str = "Vibe Work stopped answering while it started and was started again.\n\nYour chats and \
                         settings are kept.";
#[cfg(not(windows))]
const OK: &str = "OK";

/// What a silent start is, once the UI thread was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The UI thread answered: only the page is silent.
    PageSilent,
    /// The UI thread did not answer: the app's window cannot work in this process.
    UiThreadStuck,
}

/// What the watch concludes while setup has not connected the page yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupWait {
    /// The page connected: the start is over.
    Connected,
    /// Setup returned (the main window exists): the page's time starts now.
    Done,
    /// Setup has not returned within [`SETUP_LIMIT`]: the UI thread never left it.
    Overdue,
}

/// Where a start is, `elapsed` after the watch was armed; `None` = keep waiting. A setup still running is never
/// judged before [`SETUP_LIMIT`]: the UI thread cannot answer while it runs, so its silence says nothing.
pub(crate) fn setup_wait(
    connected: bool,
    setup_done: bool,
    elapsed: Duration,
) -> Option<SetupWait> {
    if connected {
        Some(SetupWait::Connected)
    } else if setup_done {
        Some(SetupWait::Done)
    } else if elapsed >= SETUP_LIMIT {
        Some(SetupWait::Overdue)
    } else {
        None
    }
}

/// The verdict for a page still silent after [`PAGE_LIMIT`], the UI thread having answered or not.
pub(crate) fn verdict(ui_thread_answered: bool) -> Verdict {
    if ui_thread_answered {
        Verdict::PageSilent
    } else {
        Verdict::UiThreadStuck
    }
}

/// Whether a stuck start may restart the app now (`now_ms`), the last such restart having been at `last_ms`.
pub(crate) fn may_restart(last_ms: Option<u64>, now_ms: u64) -> bool {
    let again = u64::try_from(AGAIN_WITHIN.as_millis()).unwrap_or(u64::MAX);
    last_ms.is_none_or(|last| now_ms.saturating_sub(last) >= again)
}

/// The marker's restart time and whether the person was told.
fn read_marker(data: &Path) -> Option<(u64, bool)> {
    let text = std::fs::read_to_string(data.join(MARKER)).ok()?;
    let mut words = text.split_whitespace();
    let at = words.next()?.parse().ok()?;
    Some((at, words.next() == Some("told")))
}

fn write_marker(data: &Path, at: u64, told: bool) {
    let text = if told {
        format!("{at} told")
    } else {
        at.to_string()
    };
    if let Err(error) = vw_platform::replace_private(&data.join(MARKER), text.as_bytes()) {
        tracing::warn!(%error, "start watch: the restart marker could not be written");
    }
}

/// The watch's state: whether setup returned and whether the main page has connected.
#[derive(Default)]
pub(crate) struct StartWatch {
    connected: AtomicBool,
    setup_done: AtomicBool,
    /// Windows: the host configuration (shipped-program probes, the Git Bash copy) is still being prepared off the
    /// UI thread. It competes with the page for a busy machine's disk and virus scanner.
    preparing: AtomicBool,
}

/// Setup returned on the UI thread (the main window exists): from here the UI thread can answer, and the page's own
/// time starts.
pub(crate) fn setup_finished(app: &AppHandle) {
    if let Some(watch) = app.try_state::<StartWatch>() {
        watch.setup_done.store(true, Ordering::Release);
        tracing::info!("start watch: setup returned on the UI thread");
    }
}

/// The host configuration's preparation began (`true`) or ended (`false`) off the UI thread (Windows).
#[cfg(windows)]
pub(crate) fn host_preparing(app: &AppHandle, preparing: bool) {
    if let Some(watch) = app.try_state::<StartWatch>() {
        watch.preparing.store(preparing, Ordering::Release);
    }
}

/// The main page connected to the core: the start is over.
pub(crate) fn page_connected(app: &AppHandle) {
    if crate::startup::DEV_BUILD && std::env::var_os("VW_E2E_START_WATCH_SILENT_PAGE").is_some() {
        return;
    }
    if let Some(delay) = test_page_delay() {
        // Development builds only: the page counts as connected late, as on a machine too busy to load it.
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            set_connected(&app);
        });
        return;
    }
    set_connected(app);
}

fn set_connected(app: &AppHandle) {
    if let Some(watch) = app.try_state::<StartWatch>() {
        watch.connected.store(true, Ordering::Release);
        tracing::info!("start watch: the main page connected");
    }
}

/// Development builds only: `VW_E2E_START_WATCH_PAGE_DELAY_MS` holds the page's connection back that long.
fn test_page_delay() -> Option<Duration> {
    if !crate::startup::DEV_BUILD {
        return None;
    }
    let ms = std::env::var("VW_E2E_START_WATCH_PAGE_DELAY_MS").ok()?;
    ms.parse().ok().map(Duration::from_millis)
}

/// Development builds only: `VW_E2E_START_WATCH_PREP_DELAY_MS` makes the host preparation take that much longer.
#[cfg(windows)]
pub(crate) fn test_prep_delay() {
    if crate::startup::DEV_BUILD
        && let Some(ms) = std::env::var("VW_E2E_START_WATCH_PREP_DELAY_MS")
            .ok()
            .and_then(|ms| ms.parse().ok())
    {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// Whether a silent page is still given time: the host configuration is being prepared on the same busy machine and
/// the start is younger than [`SETUP_LIMIT`] (the bound that preparation itself has). Once preparation ended, the
/// page gets its own [`PAGE_LIMIT`] again; a page that is silent after that is a page that stopped answering.
pub(crate) fn page_patient(preparing: bool, since_armed: Duration) -> bool {
    preparing && since_armed < SETUP_LIMIT
}

/// A Windows host preparation or publication task failed its startup bound. Use the same restart and notice
/// outcome as a setup that never returned; commands waiting for the host cannot recover in this process.
#[cfg(windows)]
pub(crate) fn preparation_failed(app: &AppHandle) {
    tracing::error!("start watch: the host was not published within the startup bound");
    let data = crate::startup::data_dir(app).ok();
    restart(app, data.as_deref(), SETUP_LIMIT);
}

/// Arms the watch (setup, before the main window exists).
pub(crate) fn start(app: &AppHandle) {
    app.manage(StartWatch::default());
    tracing::info!("start watch: armed before main window creation");
    let data = crate::startup::data_dir(app).ok();
    stick_for_test(app, data.as_deref());
    let watched = app.clone();
    let spawned = std::thread::Builder::new()
        .name("start-watch".to_owned())
        .spawn(move || watch(&watched, data.as_deref()));
    if let Err(error) = spawned {
        tracing::warn!(%error, "start watch: not started");
    }
}

fn watch(app: &AppHandle, data: Option<&Path>) {
    let armed = Instant::now();
    match wait_for_setup(app) {
        SetupWait::Connected => return,
        SetupWait::Overdue => {
            restart(app, data, SETUP_LIMIT);
            return;
        }
        SetupWait::Done => {}
    }
    for _ in 0..PAGE_ROUNDS {
        if wait_for_page_patiently(app, armed) {
            return;
        }
        let ui_thread_answered = ask_ui_thread(app, MAIN_LIMIT);
        if wait_for_page(app, Duration::ZERO) {
            return;
        }
        match verdict(ui_thread_answered) {
            Verdict::PageSilent => {
                tracing::warn!(
                    limit_s = PAGE_LIMIT.as_secs(),
                    "start watch: the main page has not connected; reloading it"
                );
                let page = app.clone();
                let _ = app.run_on_main_thread(move || {
                    crate::page_crash::crashed(&page, vw_webview::PageCrash::Unresponsive);
                });
            }
            Verdict::UiThreadStuck => {
                restart(app, data, PAGE_LIMIT + MAIN_LIMIT);
                return;
            }
        }
    }
    tracing::warn!("start watch: the main page still has not connected; the watch ends");
}

/// Waits while setup runs on the UI thread (nothing is asked of it meanwhile), until the page connected, setup
/// returned, or [`SETUP_LIMIT`] passed.
fn wait_for_setup(app: &AppHandle) -> SetupWait {
    let armed = Instant::now();
    let mut said_slow = false;
    loop {
        let watch = app.state::<StartWatch>();
        let elapsed = armed.elapsed();
        if let Some(wait) = setup_wait(
            watch.connected.load(Ordering::Acquire),
            watch.setup_done.load(Ordering::Acquire),
            elapsed,
        ) {
            return wait;
        }
        if !said_slow && elapsed >= PAGE_LIMIT + MAIN_LIMIT {
            said_slow = true;
            tracing::warn!(
                waited_s = elapsed.as_secs(),
                limit_s = SETUP_LIMIT.as_secs(),
                "start watch: setup is slow on the UI thread (a busy machine); waiting for it"
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The page's [`PAGE_LIMIT`], measured from the moment host preparation ends (from now when none runs), see
/// [`wait_patiently`]. True once the page connected.
fn wait_for_page_patiently(app: &AppHandle, armed: Instant) -> bool {
    let watch = app.state::<StartWatch>();
    let mut said = false;
    wait_patiently(
        || watch.connected.load(Ordering::Acquire),
        || {
            let patient = page_patient(watch.preparing.load(Ordering::Acquire), armed.elapsed());
            if patient && !said {
                said = true;
                tracing::warn!(
                    waited_s = armed.elapsed().as_secs(),
                    "start watch: the main page waits while the host is prepared (a busy machine)"
                );
            }
            patient
        },
        Instant::now,
        std::thread::sleep,
    )
}

/// Waits for the page: true once `connected`, false when the page was silent for [`PAGE_LIMIT`] with no preparation
/// running. While `patient` (preparation running and within its bound) the page's time does not run: its
/// [`PAGE_LIMIT`] is measured from the last moment preparation was seen running (within one poll of its end), or from
/// the call when none ran. The clock and the sleep are parameters so tests can run a whole start in no time.
fn wait_patiently<T: Copy + std::ops::Sub<Output = Duration>>(
    mut connected: impl FnMut() -> bool,
    mut patient: impl FnMut() -> bool,
    now: impl Fn() -> T,
    sleep: impl Fn(Duration),
) -> bool {
    let mut silent_since = now();
    loop {
        if connected() {
            return true;
        }
        if patient() {
            silent_since = now();
        } else if now() - silent_since >= PAGE_LIMIT {
            return false;
        }
        sleep(Duration::from_millis(250));
    }
}

/// True once the page connected; waits up to `limit` for it.
fn wait_for_page(app: &AppHandle, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if app.state::<StartWatch>().connected.load(Ordering::Acquire) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Whether a task queued on the UI thread runs within `limit`.
fn ask_ui_thread(app: &AppHandle, limit: Duration) -> bool {
    let (answer, answered) = mpsc::channel();
    if app
        .run_on_main_thread(move || {
            let _ = answer.send(());
        })
        .is_err()
    {
        return false;
    }
    answered.recv_timeout(limit).is_ok()
}

/// The UI thread is stuck at start (`limit` is how long it was given): stop the host, start the app again and end this
/// process (it cannot show anything). Not again within [`AGAIN_WITHIN`] of the last such restart.
fn restart(app: &AppHandle, data: Option<&Path>, limit: Duration) {
    let now = vw_platform::wall_clock::unix_ms();
    let last = data.and_then(read_marker).map(|(at, _)| at);
    if !may_restart(last, now) {
        tracing::error!(
            "start watch: the app's UI thread is stuck at start again soon after a restart; not restarted again \
             (quit Vibe Work and start it again)"
        );
        return;
    }
    tracing::error!(
        limit_s = limit.as_secs(),
        "start watch: the app's UI thread is stuck at start; starting Vibe Work again"
    );
    if let Some(data) = data {
        write_marker(data, now, false);
        if let Err(error) = vw_host::instance::mark_restart(data) {
            tracing::warn!(%error, "start watch: no restart mark; the new start may only find this one");
        }
    }
    if let Some(host) = app.state::<vw_host::HostHandle>().try_get() {
        host.shutdown_at_exit(
            tauri::async_runtime::handle().inner(),
            vw_host::exit::EXIT_LIMIT,
        );
    }
    relaunch(app);
    // Its UI thread is stuck: nothing that waits for it (exit handlers) may run.
    vw_platform::end_process::now(0);
}

/// Starts this app again: through `LaunchServices` from a macOS bundle (`open -n`, as Tauri's own restart), else the
/// current program with this run's arguments.
fn relaunch(app: &AppHandle) {
    let env = app.env();
    let Ok(program) = tauri::process::current_binary(&env) else {
        tracing::error!(
            "start watch: this program's path is unknown; start Vibe Work again by hand"
        );
        return;
    };
    let args = env.args_os.iter().skip(1);
    let bundle = program
        .parent()
        .filter(|dir| dir.ends_with("Contents/MacOS"))
        .and_then(Path::parent)
        .and_then(Path::parent);
    let started = match bundle {
        Some(bundle) if cfg!(target_os = "macos") => {
            vw_platform::process_command::hidden("/usr/bin/open")
                .arg("-n")
                .arg(bundle)
                .arg("--args")
                .args(args)
                .spawn()
        }
        _ => vw_platform::process_command::hidden(&program)
            .args(args)
            .spawn(),
    };
    if let Err(error) = started {
        tracing::error!(%error, "start watch: Vibe Work could not be started again");
    }
}

/// At the start after a restart from a stuck start: tells the person once (after the main window exists).
/// Windows uses its notification surface so the setup review stays enabled and clickable.
pub(crate) fn notice(app: &AppHandle) {
    let Ok(data) = crate::startup::data_dir(app) else {
        return;
    };
    let Some((at, false)) = read_marker(&data) else {
        return;
    };
    #[cfg(windows)]
    {
        use vw_platform::Notifier as _;

        let Some((title, body)) = RESTARTED.split_once("\n\n") else {
            return;
        };
        let request = vw_platform::NotificationRequest {
            title: title.to_owned(),
            body: body.to_owned(),
        };
        let focus = app.clone();
        let shown = crate::notifications::notifier(app, !crate::startup::DEV_BUILD).show(
            request,
            Box::new(move || {
                let _ = crate::tray::reveal_main_window(&focus);
            }),
        );
        match shown {
            Ok(()) => write_marker(&data, at, true),
            Err(error) => {
                tracing::warn!(%error, "start watch: the restart notification could not be shown");
            }
        }
    }
    #[cfg(not(windows))]
    {
        write_marker(&data, at, true);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            crate::dialogs::ask_person(&app, RESTARTED.to_owned(), &[OK.to_owned()]).await;
        });
    }
}

/// Development builds only: `VW_E2E_START_WATCH_STUCK_UI` holds the UI thread at start (once: not after the watch's
/// own restart), so the restart path can be tested in the real app.
fn stick_for_test(app: &AppHandle, data: Option<&Path>) {
    if !crate::startup::DEV_BUILD
        || std::env::var_os("VW_E2E_START_WATCH_STUCK_UI").is_none()
        || data.and_then(read_marker).is_some()
    {
        return;
    }
    tracing::warn!("start watch test: the UI thread is held at start");
    // Queued from another thread: called on the UI thread itself, `run_on_main_thread` would run it here, inline,
    // before setup has finished.
    let app = app.clone();
    std::thread::spawn(move || {
        let _ = app.run_on_main_thread(|| std::thread::sleep(Duration::from_secs(600)));
    });
}

#[cfg(test)]
mod tests {
    use super::{
        AGAIN_WITHIN, MAIN_LIMIT, PAGE_LIMIT, SETUP_LIMIT, SetupWait, Verdict, may_restart,
        page_patient, read_marker, setup_wait, verdict, wait_patiently, write_marker,
    };
    use std::time::Duration;

    /// PREDICT: setup runs on the UI thread, which cannot answer the watch before setup returns, so a setup that is
    /// slow (a busy machine took 60 s and more, 0.1.25 on Windows) is waited for and never judged a stuck UI thread
    /// at the old 60 s; the start is restarted only when setup has not returned within `SETUP_LIMIT`. Once setup has
    /// returned the page's own time starts.
    #[test]
    fn a_slow_setup_is_waited_for_and_only_a_setup_that_never_returns_is_overdue() {
        let old_restart_time = PAGE_LIMIT + MAIN_LIMIT;
        assert_eq!(setup_wait(false, false, Duration::from_secs(1)), None);
        assert_eq!(
            setup_wait(false, false, old_restart_time + Duration::from_secs(1)),
            None,
            "a setup still running at the old 60 s is slow, not stuck"
        );
        assert_eq!(
            setup_wait(
                false,
                false,
                SETUP_LIMIT.saturating_sub(Duration::from_secs(1))
            ),
            None
        );
        assert_eq!(
            setup_wait(false, false, SETUP_LIMIT),
            Some(SetupWait::Overdue)
        );
        assert_eq!(
            setup_wait(false, true, old_restart_time + Duration::from_secs(1)),
            Some(SetupWait::Done),
            "setup that returned late still gets the page's own time"
        );
        assert_eq!(
            setup_wait(true, false, SETUP_LIMIT * 2),
            Some(SetupWait::Connected),
            "a connected page ends the watch whatever the clock says"
        );
    }

    /// PREDICT: a start whose page stays silent is never left silent: with the UI thread answering it is a page
    /// problem (reload and tell), without it the app restarts itself; a second stuck start within ten minutes of
    /// the last restart is not restarted again, so a start that keeps getting stuck never loops.
    #[test]
    fn a_silent_start_reloads_the_page_or_restarts_the_app_once_per_ten_minutes() {
        assert_eq!(verdict(true), Verdict::PageSilent);
        assert_eq!(verdict(false), Verdict::UiThreadStuck);
        let again = u64::try_from(AGAIN_WITHIN.as_millis()).unwrap();
        let now = 10 * again;
        assert!(may_restart(None, now));
        assert!(!may_restart(Some(now - 1000), now));
        assert!(!may_restart(Some(now - again + 1), now));
        assert!(may_restart(Some(now - again), now));
        // A clock set back counts as "just now".
        assert!(!may_restart(Some(now + 5000), now));
    }

    /// PREDICT: a page that is slow while the host configuration is still being prepared on the same busy machine
    /// (87.7 s on Windows with the virus scanner running) is waited for, not reloaded or reported at `PAGE_LIMIT`;
    /// preparation that never ends is bounded by `SETUP_LIMIT`, and a page silent with no preparation running is
    /// a real hang that still gets the reload and the question.
    #[test]
    fn a_slow_page_during_host_preparation_is_waited_for_and_a_real_hang_is_not() {
        let after_page_limit = PAGE_LIMIT + Duration::from_secs(1);
        assert!(
            page_patient(true, after_page_limit),
            "preparation running at 46 s: slow, not crashed"
        );
        assert!(page_patient(true, Duration::from_secs(88)));
        assert!(
            !page_patient(true, SETUP_LIMIT),
            "preparation is bounded: a page still silent then is judged"
        );
        assert!(
            !page_patient(false, after_page_limit),
            "no preparation running: a silent page is a real hang"
        );
    }

    /// Runs [`wait_patiently`] on a fake clock: the preparation runs until `prep_ends` (`None` = never started,
    /// `Some(MAX)` = never ends), the page connects at `connects` (`None` = never). Returns the result and the time.
    fn run_wait(prep_ends: Option<Duration>, connects: Option<Duration>) -> (bool, Duration) {
        let clock = std::cell::Cell::new(Duration::ZERO);
        let result = wait_patiently(
            || connects.is_some_and(|at| clock.get() >= at),
            || page_patient(prep_ends.is_some_and(|end| clock.get() < end), clock.get()),
            || clock.get(),
            |dt| clock.set(clock.get() + dt),
        );
        (result, clock.get())
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// PREDICT: the page's 45 s are measured from the end of preparation: preparation ending at 30 s and the page
    /// connecting at 60 s (between the old deadline 45 s and the new 75 s) is a slow start, not a crashed window.
    #[test]
    fn the_page_gets_its_full_time_after_preparation_ends() {
        assert!(
            run_wait(Some(secs(30)), Some(secs(60))).0,
            "ends 30 s, page 60 s"
        );
        assert!(
            run_wait(Some(secs(44)), Some(secs(88))).0,
            "ends 44 s, page 88 s"
        );
        let (ok, at) = run_wait(Some(secs(30)), None);
        assert!(!ok, "a page silent 45 s after preparation is a real hang");
        assert!(
            at >= Duration::from_millis(74_500) && at < secs(76),
            "judged at {at:?} (within one 250 ms poll of the end)"
        );
    }

    /// PREDICT: preparation longer than the page limit is waited for (the page's time does not run meanwhile) and the
    /// 45 s starts at its end.
    #[test]
    fn a_preparation_longer_than_the_page_limit_is_waited_for() {
        assert!(run_wait(Some(secs(100)), Some(secs(130))).0);
        let (ok, at) = run_wait(Some(secs(100)), None);
        assert!(!ok);
        assert!(
            at >= Duration::from_millis(144_500) && at < secs(146),
            "judged at {at:?} (within one 250 ms poll of the end)"
        );
    }

    /// PREDICT: preparation that never ends (error or panic before the flag is cleared) is bounded: the wait stops
    /// being patient at `SETUP_LIMIT` and judges the page 45 s later (the preparation's own bound restarts the app).
    #[test]
    fn a_preparation_that_never_ends_is_bounded() {
        let (ok, at) = run_wait(Some(Duration::MAX), None);
        assert!(!ok);
        assert!(
            at + Duration::from_millis(500) >= SETUP_LIMIT + PAGE_LIMIT
                && at < SETUP_LIMIT + PAGE_LIMIT + secs(1),
            "{at:?}"
        );
    }

    /// PREDICT: with no preparation running a silent page is a real hang at 45 s, a page at 44 s is not.
    #[test]
    fn without_preparation_a_silent_page_is_judged_at_the_page_limit() {
        let (ok, at) = run_wait(None, None);
        assert!(!ok);
        assert!(at >= PAGE_LIMIT && at < PAGE_LIMIT + secs(1), "{at:?}");
        assert!(run_wait(None, Some(secs(44))).0);
    }

    /// PREDICT: the marker keeps the restart time and whether the person was told, so the notice shows once.
    #[test]
    fn the_restart_marker_tells_the_person_once() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_marker(dir.path()), None);
        write_marker(dir.path(), 1234, false);
        assert_eq!(read_marker(dir.path()), Some((1234, false)));
        write_marker(dir.path(), 1234, true);
        assert_eq!(read_marker(dir.path()), Some((1234, true)));
    }

    #[test]
    fn the_notice_has_a_heading_and_a_detail() {
        let (heading, detail) = super::RESTARTED.split_once("\n\n").unwrap();
        assert!(heading.starts_with("Vibe Work stopped answering"));
        assert!(detail.contains("chats"));
    }
}
