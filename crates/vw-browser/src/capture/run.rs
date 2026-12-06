//! Runs one capture: the checks (Stop and live page identity), the folder, each step, the
//! `capture.json` record, the action log entry, and the compact answer (Vibe Work's words first; page words under
//! `untrustedPageContent` with the prompt guard's verdict; within the answer budget).
//!
//! Depends on: the capture modules, `driver`, `sessions`, `guard`, `observe`. Called by: vw-core-api.
//! Invariant: every step is bounded; optional steps can be skipped while others run. The required manifest must
//! commit before a capture succeeds or its Before state is published or consumed.

use std::time::{Duration, SystemTime};

use serde_json::{Map, Value, json};

use super::design::safe_name;
use super::files::{Folder, slug, stamp};
use super::{Before, PageFormat, Request, Source, Target, What, shot};
use crate::driver::{ActError, Browser, STOPPED, failed, refused};
use crate::sessions::{Actor, Outcome};

#[path = "run_answer.rs"]
mod answer;
#[path = "run_failed_load.rs"]
mod failed_load;
pub(crate) use failed_load::read_reason;
#[path = "run_record.rs"]
mod record;
#[path = "run_steps.rs"]
mod steps;
use answer::answer;
use record::{before_record, pretty, save_record};

/// The answer's first key (`Outcome`): Vibe Work's own words.
pub const OUTCOME_KEY: &str = crate::driver::HEADLINE_KEY;
/// A whole capture's limit (under the agent tools' 50 s call limit).
const CAPTURE_LIMIT: Duration = Duration::from_secs(46);
/// Caps per file.
const TEXT_CAP: u64 = 16 * 1024 * 1024;
const HTML_CAP: u64 = 48 * 1024 * 1024;
const PNG_CAP: u64 = 40 * 1024 * 1024;
const SMALL_CAP: u64 = 4 * 1024 * 1024;
// Forty media filenames plus the fixed capture files need more room than a page-read receipt.
const ANSWER_BUDGET: usize = 8_000;

/// The smallest view (CSS px of the page's layout viewport) a layout-dependent capture runs in. A browser
/// that is not on screen is parked at the size it would have when shown (or 1280 x 800), so a background session
/// captures like a shown one; this check stays for an engine that cannot do that (a webview stuck at its smallest
/// size would describe a tiny page, not the site). See [`check_view`].
const MIN_VIEW: (u32, u32) = (200, 120);

/// Refuses a layout-dependent capture of a page whose view has no usable size. `view` is the layout viewport from the
/// engine's native frame and the zoom it was placed with (`PreviewService::layout_viewport`), never pixels: pixel
/// screenshots are kept to a preview the user sees, and a background session's page is parked at the size it would have
/// when shown, so a hidden page passes here like a shown one (a check that took a screenshot refused every page not
/// on screen). Not the page's own numbers either: a page can redefine `innerWidth` (the
/// capture fixture's /liar reports 1 x 1).
fn check_view(view: Option<(f64, f64)>, request: &Request) -> Result<(), ActError> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let (width, height) = view.map_or((0, 0), |(w, h)| {
        (w.max(0.0).floor() as u32, h.max(0.0).floor() as u32)
    });
    if width < MIN_VIEW.0 || height < MIN_VIEW.1 {
        return Err(refused(format!(
            "this chat's browser has no usable size ({width} x {height} px), so a {} capture would \
             measure a tiny page: ask the user to show this chat's Browser tab, then capture again (media \
             and the page's text formats work without it)",
            request.what.name()
        )));
    }
    Ok(())
}

/// True when the request's output includes a picture of the page (a PNG, the compare shots, the bundle's page.png).
fn takes_pixels(request: &Request) -> bool {
    match request.what {
        What::Before | What::After | What::Bundle => true,
        What::Page => request.formats.iter().any(|f| matches!(f, PageFormat::Png)),
        What::Design | What::Structure | What::Media => false,
    }
}

/// True when the request measures layout (sizes, boxes, pictures), so the page must have a real size.
fn needs_layout(request: &Request) -> bool {
    match request.what {
        What::Media => false,
        What::Page => request
            .formats
            .iter()
            .any(|f| matches!(f, PageFormat::Png | PageFormat::Pdf)),
        _ => true,
    }
}

fn folder_name_source(title: &str, url: &str, host: &str) -> String {
    // Filter before lowercasing/truncation can disguise a title key in the generated folder name.
    let mut filtered = json!({"title": title, "url": url});
    crate::output::filter_agent_output(&mut filtered);
    if filtered["title"] != title
        || vw_secrets::scrub(title.as_bytes()).is_some()
        || slug(title) == "page"
    {
        host.to_owned()
    } else {
        title.to_owned()
    }
}

/// Where an unfinished capture was writing, for the answer when Stop or the time limit cuts it off: the capture
/// folder (relative to the session folder), the page and the kind. Set once the folder exists.
struct Cut {
    relative: String,
    url: String,
    captured_at: String,
    what: &'static str,
}

/// The answer for a capture that Stop or the time limit cut off: `lead` (the reason), then what remains. Nothing is
/// deleted. The files found in the capture folder are listed in its `capture.json`, marked `"incomplete": true`
/// (for a capture that added to an earlier one, that manifest stays as it was). `lead` alone when no folder was made.
fn interrupted(target: &Target<'_>, cut: &std::sync::Mutex<Option<Cut>>, lead: &str) -> String {
    let guard = cut
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(cut) = guard.as_ref() else {
        return lead.to_owned();
    };
    let Ok(mut folder) = Folder::reopen(target.session_folder, &cut.relative) else {
        return format!("{lead} Files already saved stay in {}.", cut.relative);
    };
    let files = folder.scan();
    let count = files.len();
    let saved = if folder.read("capture.json", SMALL_CAP).is_ok() {
        false
    } else {
        let record = json!({
            "schema": "vibe-work/capture@1",
            "incomplete": true,
            "what": cut.what,
            "source": {"url": cut.url, "capturedAt": cut.captured_at},
            "note": "This capture was cut off before it finished. The files below were saved; nothing was deleted.",
            "files": files,
        });
        folder
            .write("capture.json", &pretty(&record), SMALL_CAP)
            .is_ok()
    };
    let how = match (count, saved) {
        (0, _) => "No file had been saved yet".to_owned(),
        (1, _) => "1 file already saved stays".to_owned(),
        (n, _) => format!("{n} files already saved stay"),
    };
    let end = if saved {
        "capture.json lists them and marks the capture incomplete."
    } else {
        "The capture is incomplete."
    };
    format!("{lead} {how} in {}. {end}", cut.relative)
}

impl Cut {
    /// Remembers the folder a capture is writing into, for [`interrupted`].
    fn note(
        cell: &std::sync::Mutex<Option<Self>>,
        folder: &Folder,
        url: &str,
        captured_at: &str,
        what: &'static str,
    ) {
        *cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Self {
            relative: folder.relative.clone(),
            url: url.to_owned(),
            captured_at: captured_at.to_owned(),
            what,
        });
    }
}

/// What one capture produced so far.
struct Run {
    folder: Folder,
    source: Source,
    summary: Map<String, Value>,
    skipped: Vec<Value>,
    /// Page words for the prompt guard and the untrusted block: (channel, text).
    page_words: Vec<(String, String)>,
    fonts: Vec<String>,
    /// Published only after its manifest commits.
    before: Option<Before>,
}

impl Run {
    fn skip(&mut self, step: &str, reason: &str) {
        self.skipped
            .push(json!({"step": step, "reason": reason.chars().take(300).collect::<String>()}));
    }

    fn publish(&mut self, captures: &super::Captures, session_id: &str, what: What) {
        if let Some(before) = self.before.take() {
            captures.set_before(session_id, before);
        } else if what == What::After {
            captures.forget(session_id);
        }
    }
}

impl Browser {
    /// `browser_capture` / the Capture menu: one capture by `by`, answered compactly. The action log records it.
    ///
    /// # Errors
    /// The refusal or failure (`ActError`): Stop, nothing open, no folder.
    pub async fn capture(
        &self,
        session_id: &str,
        request: Request,
        by: Actor,
        target: Target<'_>,
    ) -> Result<Value, ActError> {
        let _capture = self.captures().begin(session_id).map_err(refused)?;
        let what = request.what.name();
        if by == Actor::Agent && self.sessions().stopped(session_id) {
            let error = refused(STOPPED);
            self.log_capture(session_id, by, what, &Err(error.clone()));
            return Err(error);
        }

        let bound = self.bind_read(session_id, by).await.map_err(refused)?;
        let mount = bound
            .read_mount
            .as_ref()
            .ok_or_else(|| refused("this page is no longer shown"))?;
        target.fetch.bind_page(mount).map_err(refused)?;
        bound.check_read_mount().map_err(refused)?;
        let _flight = self.sessions().begin(session_id, by);
        let mut cancel = self.sessions().cancel_signal(session_id);
        cancel.borrow_and_update();
        let cut: std::sync::Mutex<Option<Cut>> = std::sync::Mutex::new(None);
        let work = async {
            tokio::time::timeout(
                CAPTURE_LIMIT,
                bound.capture_inner(session_id, &request, &target, &cut),
            )
            .await
            .unwrap_or_else(|_| {
                Err(failed(interrupted(
                    &target,
                    &cut,
                    "the capture took too long and was stopped.",
                )))
            })
        };
        let result = if by == Actor::Agent {
            tokio::select! {
                result = work => result,
                _ = cancel.changed() => Err(ActError { capture_block: None, protected_values_withheld: None, outcome: Outcome::Stopped, text: interrupted(&target, &cut, STOPPED) }),
            }
        } else {
            work.await
        };
        // A selected proxy failure may be recorded per asset by media or omitted by single_html.
        // It must still refuse the capture before the action log claims success.
        let result = match (result, target.fetch.capture_refusal()) {
            (Ok(_), Some(reason)) => Err(refused(reason)),
            (other, _) => other,
        };
        self.log_capture(session_id, by, what, &result);
        result
    }

    fn log_capture(
        &self,
        session_id: &str,
        by: Actor,
        what: &str,
        result: &Result<Value, ActError>,
    ) {
        let (outcome, detail) = match result {
            Ok(answer) => (
                Outcome::Done,
                answer["folder"].as_str().unwrap_or("captured").to_owned(),
            ),
            Err(e) => (e.outcome, e.text.clone()),
        };
        self.sessions()
            .end(session_id, by, "capture", what, outcome, &detail);
    }

    /// The checks before a capture writes anything: a request whose output is pixels is refused as a screenshot
    /// is, and a layout capture needs a usable view ([`check_view`]).
    async fn admit(&self, session_id: &str, request: &Request) -> Result<(), ActError> {
        if takes_pixels(request) {
            self.service()
                .pixels_admitted(session_id)
                .map_err(|error| match error {
                    vw_preview::PreviewError::ScreenshotHidden(ref block) => ActError {
                        capture_block: Some(block.kind),
                        protected_values_withheld: None,
                        outcome: Outcome::Refused,
                        text: error.to_string(),
                    },
                    other => failed(other.to_string()),
                })?;
        }
        if needs_layout(request) {
            let view = self
                .service()
                .layout_viewport(session_id)
                .await
                .map_err(|error| failed(error.to_string()))?;
            check_view(view, request)?;
        }
        Ok(())
    }

    async fn capture_read_error(
        &self,
        session_id: &str,
        error: crate::page::PageError,
        is_failure: bool,
    ) -> ActError {
        let kind = match error.kind {
            crate::page::PageErrorKind::MissingMain => Some(failed_load::Unreadable::MissingMain),
            crate::page::PageErrorKind::ErrorPage => Some(failed_load::Unreadable::ErrorPage),
            crate::page::PageErrorKind::Other => None,
        };
        let make_error = |text| {
            if is_failure {
                failed(text)
            } else {
                refused(text)
            }
        };
        if let Some(kind) = kind {
            if let Err(stale) = self.check_read_mount() {
                return refused(stale);
            }
            if let Some(failure) = self.service().load_failure(session_id) {
                return failed_load::guard_error(failure);
            }
            if let Some(message) = failed_load::message(self, session_id, kind).await {
                return make_error(message);
            }
        }
        make_error(error.text)
    }

    #[allow(clippy::too_many_lines)]
    async fn capture_inner(
        &self,
        session_id: &str,
        request: &Request,
        target: &Target<'_>,
        cut: &std::sync::Mutex<Option<Cut>>,
    ) -> Result<Value, ActError> {
        #[cfg(feature = "e2e-script")]
        self.before_image().await;
        let head = match shot::step_typed(self, session_id, "metrics", 0.0).await {
            Ok(head) => head,
            Err(error) => return Err(self.capture_read_error(session_id, error, false).await),
        };
        self.admit(session_id, request).await?;
        // The guard may answer with an error page that loads like any document. Its own record is matched to the
        // admitted address, not to a specific request, and never to page words. Withheld or protected captures above
        // keep their own answers.
        if let Some(failure) = self.service().load_failure(session_id) {
            return Err(failed_load::guard_error(failure));
        }
        let (folder_stamp, captured_at) = stamp(SystemTime::now());
        let host = url::Url::parse(&head.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();
        let name_source = folder_name_source(&head.title, &head.url, &host);
        let mut previous = None;
        let folder = match request.what {
            What::After => {
                let before = self.captures().before(session_id).ok_or_else(|| {
                    refused(
                        "there is no before shot in this chat: capture with what \"before\" first",
                    )
                })?;
                let folder =
                    Folder::reopen(target.session_folder, &before.relative).map_err(failed)?;
                previous = Some(before_record(&folder, &before.url)?);
                folder
            }
            What::Before => Folder::create(
                target.session_folder,
                &format!("{}-compare", slug(&name_source)),
                &folder_stamp,
            )
            .map_err(failed)?,
            _ => Folder::create(target.session_folder, &name_source, &folder_stamp)
                .map_err(failed)?,
        };
        Cut::note(cut, &folder, &head.url, &captured_at, request.what.name());
        let name = safe_name(&head.title, 80)
            .or_else(|| safe_name(&host, 80))
            .unwrap_or_else(|| "Captured page".to_owned());
        let mut run = Run {
            folder,
            source: Source {
                url: head.url.clone(),
                captured_at: captured_at.clone(),
                name,
            },
            summary: previous
                .as_ref()
                .and_then(|(_, record)| record["summary"].as_object().cloned())
                .unwrap_or_default(),
            skipped: previous
                .as_ref()
                .and_then(|(_, record)| record["skipped"].as_array().cloned())
                .unwrap_or_default(),
            page_words: vec![("title".to_owned(), head.title.clone())],
            fonts: Vec::new(),
            before: None,
        };
        let what = request.what;
        let one_file = what == What::Page
            && request
                .formats
                .iter()
                .any(|f| matches!(f, PageFormat::Pdf | PageFormat::SingleHtml));
        if one_file {
            return self
                .capture_one_file(session_id, request, target, run)
                .await;
        }
        self.capture_parts(session_id, &mut run, target, what).await;
        if matches!(what, What::Bundle | What::Page) {
            for format in &request.formats {
                if let Err(e) = self
                    .capture_page(session_id, &mut run, *format, request.method)
                    .await
                {
                    run.skip(&format!("page {format:?}").to_lowercase(), &e);
                }
            }
        }
        if matches!(what, What::Before | What::After)
            && let Err(error) = self
                .capture_compare(session_id, &mut run, what, request.method)
                .await
        {
            return Err(self.capture_read_error(session_id, error, true).await);
        }
        save_record(
            &mut run,
            previous.as_ref().map(|(bytes, _)| bytes.as_slice()),
            what,
            &head.title,
            &captured_at,
        )?;
        run.publish(self.captures(), session_id, what);
        Ok(answer(&run, what))
    }

    async fn capture_parts(
        &self,
        session_id: &str,
        run: &mut Run,
        target: &Target<'_>,
        what: What,
    ) {
        let all = what == What::Bundle;
        if (all || what == What::Design)
            && let Err(e) = self.capture_design(session_id, run).await
        {
            run.skip("design", &e);
        }
        if (all || what == What::Structure)
            && let Err(e) = self.capture_structure(session_id, run).await
        {
            run.skip("structure", &e);
        }
        if (all || what == What::Media)
            && let Err(e) = self.capture_media(session_id, run, target).await
        {
            run.skip("media", &e);
        }
    }
}

#[cfg(test)]
mod cut_tests {
    use super::*;
    use crate::capture::{Fetch, FetchFuture};

    struct NoFetch;
    impl Fetch for NoFetch {
        fn fetch<'a>(&'a self, _: &'a str, _: &'a str, _: u64) -> FetchFuture<'a> {
            Box::pin(async { Err("none".to_owned()) })
        }
    }

    #[test]
    fn the_time_limit_answer_names_the_folder_and_how_many_files_remain() {
        let root = std::env::temp_dir().join(format!("vw-capture-cut-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut folder = Folder::create(&root, "cut", "20261205-120000").unwrap();
        folder.write("DESIGN.md", b"design", 100).unwrap();
        folder.write("summary.md", b"structure", 100).unwrap();
        let cut = std::sync::Mutex::new(Some(Cut {
            relative: folder.relative.clone(),
            url: "https://example.test/".into(),
            captured_at: "test".into(),
            what: "bundle",
        }));
        let target = Target {
            session_folder: &root,
            fetch: &NoFetch,
        };
        let text = interrupted(&target, &cut, "the capture took too long and was stopped.");
        assert_eq!(
            text,
            format!(
                "the capture took too long and was stopped. 2 files already saved stay in {}. capture.json lists them and marks the capture incomplete.",
                folder.relative
            )
        );
        let manifest: Value =
            serde_json::from_slice(&folder.read("capture.json", SMALL_CAP).unwrap()).unwrap();
        assert_eq!(manifest["incomplete"], true);
        assert_eq!(manifest["files"].as_array().unwrap().len(), 2);
        // Asked again (a second interruption), the manifest is not rewritten and the count includes it.
        assert!(interrupted(&target, &cut, "x").contains("3 files already saved stay in"));
        // No folder made yet: the reason alone.
        let none = std::sync::Mutex::new(None);
        assert_eq!(interrupted(&target, &none, "x"), "x");
        drop(folder);
        std::fs::remove_dir_all(root).unwrap();
    }
}
