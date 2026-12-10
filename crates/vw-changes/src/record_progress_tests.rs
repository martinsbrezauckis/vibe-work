//! A scan announces how many files it listed to the sink set for its thread, and to no other.
//! Uses a throwaway repository with tracked and untracked files.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{RecordProgress, with_record_progress};
use crate::{Baseline, SessionDir};

#[derive(Default)]
struct Count {
    last: AtomicUsize,
    calls: AtomicUsize,
}

impl RecordProgress for Count {
    fn listed(&self, files: usize) {
        self.last.store(files, Ordering::SeqCst);
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
}

fn git(repo: &std::path::Path, args: &[&str]) {
    let status = vw_platform::process_command::hidden("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status();
    assert!(status.is_ok_and(|s| s.success()), "git {args:?} failed");
}

#[test]
fn a_recording_announces_the_files_it_listed_and_only_to_its_own_thread() {
    let base = std::env::temp_dir().join(format!("vw-record-progress-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let repo = base.join("repo");
    let data = base.join("data");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Example"]);
    git(&repo, &["config", "user.email", "example@example.test"]);
    for n in 0..5 {
        std::fs::write(repo.join(format!("tracked-{n}.txt")), format!("{n}\n")).unwrap();
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "Start"]);
    for n in 0..2 {
        std::fs::write(repo.join(format!("untracked-{n}.txt")), "x\n").unwrap();
    }
    assert!(crate::prepare_root(&data).is_ok());
    let sink = Arc::new(Count::default());
    let first = with_record_progress(sink.clone(), || {
        let found = crate::discover(&repo).unwrap().unwrap();
        Baseline::take(found, SessionDir::open(&data, "one").unwrap())
    });
    assert!(first.is_ok());
    assert_eq!(
        sink.last.load(Ordering::SeqCst),
        7,
        "five tracked and two untracked files"
    );
    assert_eq!(sink.calls.load(Ordering::SeqCst), 1, "once per scan");
    // Outside the closure nothing is announced.
    let found = crate::discover(&repo).unwrap().unwrap();
    assert!(Baseline::take(found, SessionDir::open(&data, "two").unwrap()).is_ok());
    assert_eq!(sink.calls.load(Ordering::SeqCst), 1);
    // Another thread has no sink.
    let other = sink.clone();
    let announced = std::thread::spawn(move || {
        super::listed(99);
        other.calls.load(Ordering::SeqCst)
    })
    .join()
    .unwrap();
    assert_eq!(announced, 1);
    std::fs::remove_dir_all(&base).unwrap();
}
