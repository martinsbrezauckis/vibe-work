//! A capture that Stop cuts off midway keeps its files, says how many and where, and writes `capture.json` marked
//! `"incomplete": true` with the file list. Nothing is deleted. A capture that finishes is unchanged (the other
//! capture tests).
//!
//! PREDICT (before the change): the Stop answer is only the fixed Stop sentence, no `capture.json` exists, and nothing
//! tells the agent or the person that files remain or where.
#![cfg(feature = "e2e-script")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;

use serde_json::{Value, json};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;
use support::{Rig, SESSION};
use vw_browser::capture::{Fetch, FetchFuture, Target, parse};
use vw_browser::{Actor, Outcome};

/// The media step's fetch tells the test it started and then never answers: the capture is midway.
struct Hold(Mutex<Option<mpsc::Sender<()>>>);
impl Fetch for Hold {
    fn fetch<'a>(&'a self, _: &'a str, _: &'a str, _: u64) -> FetchFuture<'a> {
        Box::pin(async move {
            if let Some(entered) = self.0.lock().unwrap().take() {
                entered.send(()).unwrap();
            }
            std::future::pending().await
        })
    }
}

#[tokio::test]
async fn stop_midway_keeps_the_files_names_the_folder_and_marks_the_manifest_incomplete() {
    let rig = Rig::new().await;
    rig.engine
        .eval("document.head.innerHTML += '<link rel=icon href=https://public.test/media.png>';")
        .await;
    let (entered_tx, entered_rx) = mpsc::channel();
    let fetch = Hold(Mutex::new(Some(entered_tx)));
    let browser = rig.browser.clone();
    let dir = rig.dir.clone();
    let work = tokio::spawn(async move {
        browser
            .capture(
                SESSION,
                parse(&json!({"what":"bundle"})).unwrap(),
                Actor::Agent,
                Target {
                    session_folder: &dir,
                    fetch: &fetch,
                },
            )
            .await
    });
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(30)).unwrap())
        .await
        .unwrap();
    rig.browser.sessions().stop(SESSION);
    let error = work
        .await
        .unwrap()
        .expect_err("a stopped capture is not a capture");
    assert_eq!(error.outcome, Outcome::Stopped);
    let folders: Vec<_> = std::fs::read_dir(rig.dir.join("capture"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .collect();
    assert_eq!(folders.len(), 1, "the folder stays, nothing is deleted");
    let leaf = folders[0].file_name().to_string_lossy().into_owned();
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(folders[0].path().join("capture.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["incomplete"], true, "{manifest}");
    let files = manifest["files"].as_array().unwrap();
    assert!(
        !files.is_empty(),
        "the design and structure files were saved before the media step"
    );
    for file in files {
        assert!(
            folders[0]
                .path()
                .join(file["name"].as_str().unwrap())
                .is_file()
        );
    }
    assert!(
        error.text.contains(&format!("capture/{leaf}")),
        "{}",
        error.text
    );
    assert!(
        error
            .text
            .contains(&format!("{} files already saved stay in", files.len())),
        "{}",
        error.text
    );
    assert!(
        error.text.contains("marks the capture incomplete"),
        "{}",
        error.text
    );
}
