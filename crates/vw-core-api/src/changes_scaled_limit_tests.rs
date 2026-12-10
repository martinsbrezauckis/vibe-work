//! The before-work limit grows with the folder: up to the free size it is exactly the base limit; a bigger folder is
//! allowed more time once it is listed, never past the ceiling. Uses a core without Vibe, a real git folder and a hook
//! that holds the recording after its folder was listed (so the base limit passes while it is still reading files).
//!
//! PREDICT (red before the change): the base limit alone ended the recording of a big folder and its review was
//! unavailable; now it is recorded within the scaled limit, and a small folder still ends at the base limit.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;
use vw_platform::sync::LockRecover;

use serde_json::json;
use vw_gate::{Confirmation, ConfirmationRequest, Confirmer};

use super::{
    BASELINE_CEILING, BASELINE_FREE_FILES, BASELINE_LIMIT, BASELINE_PER_FILE, scaled_limit,
};

struct NoPrompt;
impl Confirmer for NoPrompt {
    fn confirm(
        &self,
        _: &ConfirmationRequest,
    ) -> impl std::future::Future<Output = Confirmation> + Send {
        std::future::poll_fn(|_| -> std::task::Poll<Confirmation> {
            panic!("preparing a review must not prompt")
        })
    }
}

/// Holds the recording after its folder was listed until the test releases it.
struct HoldAfterListing(Mutex<mpsc::Receiver<()>>, Arc<AtomicBool>);
impl crate::ChangesTestHooks for HoldAfterListing {
    fn after_listing(&self, _: &str) {
        self.1.store(true, Ordering::SeqCst);
        let _ = self
            .0
            .lock_or_recover()
            .recv_timeout(Duration::from_secs(10));
    }
}

#[test]
fn the_limit_is_the_base_up_to_the_free_size_then_grows_to_the_ceiling() {
    let base = Duration::from_secs(15);
    let (free, per_file, ceiling) = (2_000, Duration::from_millis(4), Duration::from_secs(180));
    // Up to the free size: exactly the base limit.
    assert_eq!(scaled_limit(base, 0, free, per_file, ceiling), base);
    assert_eq!(scaled_limit(base, 2_000, free, per_file, ceiling), base);
    // Past it: the base plus the allowance of every file beyond.
    assert_eq!(
        scaled_limit(base, 12_000, free, per_file, ceiling),
        Duration::from_secs(15 + 40)
    );
    // Never past the ceiling, and never below the base (a ceiling under the base does not shorten it).
    assert_eq!(
        scaled_limit(base, 1_000_000, free, per_file, ceiling),
        ceiling
    );
    assert_eq!(
        scaled_limit(base, 1_000_000, free, per_file, Duration::from_secs(1)),
        base
    );
    // A count that does not fit the multiplier saturates at the ceiling instead of wrapping.
    assert_eq!(
        scaled_limit(base, usize::MAX, free, per_file, ceiling),
        ceiling
    );
}

/// The defaults, against what was measured on Windows (first recording in a new process, real-time scanning on): a
/// project of 30,180 real files took 208.9 s (twice), 30,000 small files 11.3 s.
#[test]
fn the_default_limit_covers_the_measured_first_recording_of_a_30000_file_project() {
    let limit = |files| {
        scaled_limit(
            BASELINE_LIMIT,
            files,
            BASELINE_FREE_FILES,
            BASELINE_PER_FILE,
            BASELINE_CEILING,
        )
    };
    // Small projects keep exactly today's limit.
    assert_eq!(limit(0), Duration::from_secs(15));
    assert_eq!(limit(BASELINE_FREE_FILES), Duration::from_secs(15));
    // The measured cold recording of 30,180 files (208.9 s) fits with room; the warm one (32.5 s) did anyway.
    assert!(limit(30_180) > Duration::from_secs_f64(208.9 * 1.1));
    // A huge folder stops at the ceiling.
    assert_eq!(limit(10_000_000), BASELINE_CEILING);
    assert_eq!(BASELINE_CEILING, Duration::from_secs(300));
}

/// Whether the review of a folder of three files is unavailable after the base limit passed while the recording was
/// held after listing them; `free_files` decides whether three files already count as a big folder.
async fn unavailable_after_base_limit(name: &str, free_files: usize) -> bool {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/tmp/changes-scaled-{name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&base).unwrap();
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()
            .unwrap()
            .success()
    );
    for file in ["one.txt", "two.txt", "three.txt"] {
        std::fs::write(repo.join(file), "content\n").unwrap();
    }
    let (release, held) = mpsc::channel();
    let reached = Arc::new(AtomicBool::new(false));
    let core = Box::pin(crate::Core::start(
        vw_supervisor::SupervisorConfig::new(
            base.join("no-server"),
            base.join("home"),
            base.clone(),
        ),
        Arc::new(vw_supervisor::NoSecret),
        NoPrompt,
        crate::CoreConfig {
            start_vibe: false,
            changes_dir: Some(base.join("data")),
            changes_baseline_limit: Duration::from_millis(50),
            changes_baseline_free_files: free_files,
            changes_baseline_per_file: Duration::from_millis(100),
            changes_baseline_ceiling: Duration::from_secs(10),
            changes_test_hooks: Some(Arc::new(HoldAfterListing(
                Mutex::new(held),
                reached.clone(),
            ))),
            ..crate::CoreConfig::default()
        },
    ))
    .await
    .unwrap();
    let _ = core
        .shared
        .store
        .load(
            json!({"session":{"id":"scaled-session", "cwd":repo}, "entries":[], "turns":[]}),
            vw_session::LoadKind::New,
        )
        .unwrap();
    let params = json!({"sessionId":"scaled-session"});
    let mut work = Box::pin(core.changes_before_work(&params));
    // Virtual time stays still until the blocking worker has listed the folder and is held.
    while !reached.load(Ordering::SeqCst) {
        tokio::select! {
            () = &mut work => panic!("the review finished before reaching the hold"),
            () = tokio::task::yield_now() => {}
        }
    }
    // The base limit passes; give the deadline time to look at the folder's size, still holding the recording.
    tokio::time::advance(Duration::from_millis(51)).await;
    let mut done = false;
    for _ in 0..200 {
        tokio::select! {
            () = &mut work => { done = true; break; }
            () = tokio::task::yield_now() => {}
        }
    }
    release.send(()).unwrap();
    if !done {
        // Still waiting: virtual time stays still while the recording ends in real time.
        loop {
            tokio::select! {
                () = &mut work => break,
                () = tokio::task::yield_now() => {}
            }
        }
    }
    let unavailable = {
        let tracker = core.shared.changes.tracker("scaled-session").unwrap();
        let guard = tracker.lock_or_recover();
        matches!(&guard.review, Some(super::Review::Unavailable(_)))
    };
    core.shutdown().await;
    let _ = std::fs::remove_dir_all(&base);
    unavailable
}

#[tokio::test(start_paused = true)]
async fn a_folder_bigger_than_the_free_size_is_recorded_within_its_scaled_limit() {
    assert!(
        !Box::pin(unavailable_after_base_limit("big", 0)).await,
        "the base limit ended the recording of a folder that is allowed more time"
    );
}

#[tokio::test(start_paused = true)]
async fn a_small_folder_keeps_exactly_the_base_limit() {
    assert!(
        Box::pin(unavailable_after_base_limit("small", 1_000)).await,
        "a folder under the free size got more than the base limit"
    );
}
