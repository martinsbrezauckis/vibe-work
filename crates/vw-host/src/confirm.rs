//! The confirmer the app hands to the core: a boxed function, so the Tauri crate can supply a
//! native-dialog implementation without `vw-host` depending on Tauri.
//!
//! Depends on: vw-gate (`Confirmer` and its request/answer types). Called by: [`crate::Host::start`]
//! (passes it to the core), `app` (builds the dialog one), tests (scripted ones).
//! Invariants:
//! - The default ([`SharedConfirmer::decline`]) fails closed: every request is declined.
//! - A confirmer is asked once per request and its answer is returned unchanged.
//! - Nothing in this module can be reached from the webview or the Debug API: they can only ask the
//!   core to request a confirmation; the answer comes from this function (a native dialog), so a
//!   remote client cannot approve its own request.
//! - A request is shown in full or not at all ([`dialog_text`]): callers supply complete plain sentences,
//!   including executable input. Methods and wire parameters never appear in the dialog. Clipping the text would let a
//!   client put a harmless start in view and the real command past the cut. The same dialog
//!   guards `session/shellCommand`.
//! - A request too long for one dialog (any requester: the agent's git and kill holds, a window action such as
//!   removing a copy with many files, a Debug API vault request) is never declined without a dialog (that told the
//!   caller "the user declined" while the user saw nothing, and made ordinary long requests fail silently). It is
//!   shown SHORTENED, never silently clipped: a first line says it is shortened and by how much, the start and the
//!   end of the text are shown with a marker in between naming the characters left out. It can be allowed only after
//!   the user paged through ALL of it in the same dialog ([`ShortStep`]: overview -> part 1..n -> Allow on the last
//!   part; Return never approves unseen text; "always" is never offered on it); one too long to page
//!   ([`MAX_PAGES`]) can only be refused, with a dialog that says so.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use vw_core_api::ProtectedFileDialog;
use vw_gate::{Confirmation, ConfirmationRequest, Confirmer, Requester};

/// Requests foreground attention before showing a browser's pairing approval.
/// The native presenter supplies the app's existing reveal helper; this never answers the dialog.
pub fn foreground_confirmation(request: &ConfirmationRequest, reveal: impl FnOnce()) {
    if request.method == vw_core_api::BROWSER_PAIRING_DIALOG_METHOD {
        reveal();
    }
}

/// Longest caller text a confirmation dialog shows. Longer requests are declined or paged, never clipped.
pub const DIALOG_PARAMS_MAX_CHARS: usize = 1200;

/// The first line of a dialog the window did not ask for (from the request's
/// structured `requester`, never from the wording of its summary).
pub const DEBUG_API_LINE: &str =
    "An external client (the Debug API), not a click in this window, asks for this.";
/// The first line of a dialog the agent of a chat asked for.
pub const AGENT_LINE: &str = "The agent of a chat, not a click in this window, asks for this.";

/// Caller text with hidden characters written as visible escapes. Paragraph breaks are supplied by
/// the caller; values embedded in prose must be quoted/escaped there rather than becoming instructions.
fn visible(text: &str) -> String {
    text.chars()
        .map(|c| {
            if (c.is_control() || vw_gate::is_hidden_char(c)) && !matches!(c, '\n' | ' ') {
                format!("\\u{{{:04x}}}", u32::from(c))
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Who asks (when it is not the window), followed only by the caller's full plain explanation.
/// Wire methods and JSON stay private. Hidden characters are escaped, and paragraph breaks remain.
/// `None` for missing text, malformed browser-save metadata, or text longer than
/// [`DIALOG_PARAMS_MAX_CHARS`]. The caller must decline or use the agent's full-text pagination.
#[must_use]
pub fn dialog_text(request: &ConfirmationRequest) -> Option<String> {
    let text = request_text(request)?;
    if text.chars().count() > DIALOG_PARAMS_MAX_CHARS {
        return None;
    }
    Some(format!("{}{text}", lead(request)))
}

fn request_text(request: &ConfirmationRequest) -> Option<String> {
    if request.method == "vibe-work/captureSecret" {
        // Preserve the reviewed save schema: an unknown field cannot quietly disappear from consent.
        return capture_save_text(&request.params);
    }
    (!request.summary.trim().is_empty()).then(|| visible(&request.summary))
}

/// The capture payload contains only metadata, never the selected value. Show every field without JSON or
/// method names; the same conservative admission above still applies. Unknown fields fail closed so
/// a future payload change cannot silently omit something the user should approve. The one exception is the
/// text `askId` the core adds to every shown request so its window can be found again: it is not request data
/// and never shown.
fn capture_save_text(params: &serde_json::Value) -> Option<String> {
    let fields = [
        "session",
        "page",
        "element",
        "storeAs",
        "valueLength",
        "replaces",
    ];
    let object = params.as_object()?;
    let ask_id = match object.get("askId") {
        None => 0,
        Some(serde_json::Value::String(_)) => 1,
        Some(_) => return None,
    };
    if object.len() != fields.len() + ask_id
        || object
            .keys()
            .any(|key| key != "askId" && !fields.contains(&key.as_str()))
    {
        return None;
    }
    // Quoted text is escaped before insertion: line breaks and hidden direction marks cannot turn
    // metadata into instructions. Unlike the old summary, no name or site is truncated.
    let quote = |key: &str| -> Option<String> {
        let text = params.get(key)?.as_str()?;
        Some(visible(&serde_json::to_string(text).ok()?))
    };
    let session = quote("session")?;
    let page = quote("page")?;
    let element = quote("element")?;
    let name = quote("storeAs")?;
    let length = params.get("valueLength")?.as_u64()?;
    let replacement = if params.get("replaces")?.as_bool()? {
        " This replaces the value already saved under that name."
    } else {
        ""
    };
    Some(format!(
        "Save the {length}-character value you selected in {element} on {page} to your vault as {name}?\n\n\
         This is for the chat {session}.{replacement} The agent never sees the value; it can later ask to use it \
         in a command."
    ))
}

/// The forward button of a shortened request's overview: pages through its full text.
pub const SHOW_FULL: &str = "Show the full request";
/// The forward button of a page of the full text that is not the last.
pub const NEXT_PART: &str = "Next part";
/// The only button of a request too long to page through here.
pub const CLOSE: &str = "Close";
/// Characters of the caller text a shortened overview shows from the start.
pub const SHORT_HEAD: usize = 700;
/// Characters of the caller text a shortened overview shows from the end.
pub const SHORT_TAIL: usize = 300;
/// Characters of the full text per page (a page always fits a dialog).
pub const PAGE_CHARS: usize = 1000;
/// Most pages offered; a longer request can only be refused here.
pub const MAX_PAGES: usize = 12;

/// Where a shortened request's dialog is: the overview, or page `n` (1-based) of the full text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortStep {
    /// The shortened overview (start, marker, end).
    Overview,
    /// One page of the full caller text.
    Page(usize),
}

/// What a pressed button of a shortened request leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortOutcome {
    /// Show this step next.
    Ask(ShortStep),
    /// The answer.
    Done(Confirmation),
}

/// The caller text of a request too long for one dialog, as characters (`None`: it fits, or it has no text).
fn long_text(request: &ConfirmationRequest) -> Option<Vec<char>> {
    let text = request_text(request)?;
    (text.chars().count() > DIALOG_PARAMS_MAX_CHARS).then(|| text.chars().collect())
}

/// The first line naming who asks, from the request's structured `requester` (empty for a click in this window).
fn lead(request: &ConfirmationRequest) -> String {
    match request.requester {
        // Core's person-only requests (such as browser pairing) also use fixed native text without an agent label.
        Requester::Window | Requester::Core => String::new(),
        Requester::DebugApi => format!("{DEBUG_API_LINE}\n\n"),
        Requester::Agent => format!("{AGENT_LINE}\n\n"),
    }
}

/// How many pages the full caller text takes (`None` when the request is not a shortened one).
#[must_use]
pub fn full_pages(request: &ConfirmationRequest) -> Option<usize> {
    if request.method == "vibe-work/secretRun" {
        return None;
    }
    long_text(request).map(|text| text.len().div_ceil(PAGE_CHARS).max(1))
}

/// The text of `step` for a request too long to show in full; `None` for a request that fits (shown whole by
/// [`dialog_text`]) or a page out of range.
///
/// The overview: the requester line (none for a click in this window), a first line saying the request is shortened (total and hidden character counts)
/// and that it can be allowed only after reading it whole, the first [`SHORT_HEAD`] characters of the caller text,
/// a marker naming how many are left out, the last [`SHORT_TAIL`]. A page: "part k of n" and [`PAGE_CHARS`]
/// characters of that text, every character in exactly one page. Neither view exposes wire parameters.
#[must_use]
pub fn shortened_dialog_text(request: &ConfirmationRequest, step: ShortStep) -> Option<String> {
    let params = long_text(request)?;
    let lead = lead(request);
    let total = params.len();
    let pages = total.div_ceil(PAGE_CHARS).max(1);
    match step {
        ShortStep::Overview => {
            let hidden = total.saturating_sub(SHORT_HEAD + SHORT_TAIL);
            let head: String = params.iter().take(SHORT_HEAD).collect();
            let tail: String = params.iter().skip(total - SHORT_TAIL.min(total)).collect();
            let how = if pages <= MAX_PAGES {
                format!(
                    "To allow it, read it whole first: \"{SHOW_FULL}\" shows all of it in {pages} parts, and the last part \
                     offers Allow."
                )
            } else {
                format!(
                    "It is too long to read here ({pages} parts of {PAGE_CHARS} characters), so it can only be refused. \
                     Put long command arguments in a file and request a shorter command."
                )
            };
            Some(format!(
                "{lead}SHORTENED: this request is {total} characters long, more than this window shows; \
                 {hidden} characters in the middle are not shown here. {how}\n\n\
                 {head}\n\n[... {hidden} characters not shown here ...]\n\n{tail}"
            ))
        }
        ShortStep::Page(n) if (1..=pages).contains(&n) => {
            let chunk: String = params
                .iter()
                .skip((n - 1) * PAGE_CHARS)
                .take(PAGE_CHARS)
                .collect();
            let next = if n < pages {
                format!("\"{NEXT_PART}\" shows part {} of {pages}.", n + 1)
            } else {
                "This is the end of the request.".to_owned()
            };
            Some(format!(
                "{lead}The full request, part {n} of {pages}. {next}\n\n{chunk}"
            ))
        }
        ShortStep::Page(_) => None,
    }
}

/// The buttons of `step`, first to last; the last declines and is the default (Return) on every OS
/// ([`dialog_buttons`]), so Return never approves and never pages on. The overview offers only [`SHOW_FULL`] and
/// Cancel (or only [`CLOSE`] when too long to page), a page that is not the last offers [`NEXT_PART`] and Cancel, and
/// only the last page offers the plain approval and never "always".
#[must_use]
pub fn shortened_buttons(request: &ConfirmationRequest, step: ShortStep) -> Vec<String> {
    let pages = full_pages(request).unwrap_or(0);
    let (allow, refuse) = if let Some(label) = destructive_file_label(request) {
        (label, "Cancel")
    } else if request.always.is_some() {
        (once_label(request), DONT_ALLOW)
    } else {
        (CONTINUE, "Cancel")
    };
    match step {
        ShortStep::Overview if pages > MAX_PAGES => vec![CLOSE.to_owned()],
        ShortStep::Overview => vec![SHOW_FULL.to_owned(), refuse.to_owned()],
        ShortStep::Page(n) if n < pages => vec![NEXT_PART.to_owned(), refuse.to_owned()],
        ShortStep::Page(_) => vec![allow.to_owned(), refuse.to_owned()],
    }
}

/// Where a pressed button of `step` leads. Fails closed: anything but the step's forward label declines; the
/// approval counts only on the last page of a request short enough to page through.
#[must_use]
pub fn shortened_answer(
    request: &ConfirmationRequest,
    step: ShortStep,
    pressed: Option<&str>,
) -> ShortOutcome {
    let pages = full_pages(request).unwrap_or(0);
    let allow = if let Some(label) = destructive_file_label(request) {
        label
    } else if request.always.is_some() {
        once_label(request)
    } else {
        CONTINUE
    };
    let declined = ShortOutcome::Done(Confirmation::Declined);
    match (step, pressed) {
        (ShortStep::Overview, Some(SHOW_FULL)) if (1..=MAX_PAGES).contains(&pages) => {
            ShortOutcome::Ask(ShortStep::Page(1))
        }
        (ShortStep::Page(n), Some(NEXT_PART)) if n < pages => {
            ShortOutcome::Ask(ShortStep::Page(n + 1))
        }
        (ShortStep::Page(n), Some(label)) if n == pages && pages <= MAX_PAGES && label == allow => {
            ShortOutcome::Done(Confirmation::Approved)
        }
        _ => declined,
    }
}

/// The plain approval of a three-button consent, its first button.
pub const ALLOW_ONCE: &str = "Allow once";
/// The plain approval when it lasts until Vibe Work closes (an MCP server's key, whose connection needs it
/// on every request). The second button: "always" comes first there.
pub const ALLOW_UNTIL_CLOSE: &str = "Allow until Vibe Work closes";

/// The plain approval's label of a three-button consent for `request`.
fn once_label(request: &ConfirmationRequest) -> &'static str {
    if request.method == vw_core_api::MCP_KEY_DIALOG_METHOD {
        ALLOW_UNTIL_CLOSE
    } else {
        ALLOW_ONCE
    }
}
/// The last button of a three-button consent.
pub const DONT_ALLOW: &str = "Don't allow";
/// The approving button of a two-button confirmation.
pub const CONTINUE: &str = "Continue";
/// The approving answer for deleting one local skill after its exact folder was disclosed.
pub const DELETE_SKILL: &str = "Delete skill";

fn destructive_file_label(request: &ConfirmationRequest) -> Option<&'static str> {
    if request.method == "skills/local/delete" {
        return Some(DELETE_SKILL);
    }
    Some(match ProtectedFileDialog::from_method(&request.method)? {
        ProtectedFileDialog::Overwrite => "Overwrite",
        ProtectedFileDialog::Remove => "Remove",
        ProtectedFileDialog::OverwriteAndRemove => "Overwrite and remove",
    })
}

/// The buttons of the built-in browser's Local Network Access question (Block declines and is the default).
pub const LOCAL_NETWORK_ALLOW: &str = "Allow";
/// See [`LOCAL_NETWORK_ALLOW`].
pub const LOCAL_NETWORK_BLOCK: &str = "Block";

/// The labels of the dialog's buttons for `request`, first to last. The LAST one always declines: the app makes it
/// the default (Return) on every OS, so a stray Enter (from the composer, say) never approves, and Escape or a closed
/// window decline too ([`system_dialog_order`] for Windows and macOS, the GTK window sets its default response).
/// - A request that offers "always": `Allow once` / the request's `always` label / `Don't allow`.
/// - An MCP server's key ("always" is the recommended choice): the
///   `always` label / `Allow until Vibe Work closes` / `Don't allow`.
/// - Local-skill deletion: `Delete skill` / `Cancel`.
/// - Protected-file changes: `Overwrite`, `Remove` or `Overwrite and remove`, followed by `Cancel`.
/// - Otherwise `Continue` / `Cancel`.
///
/// The pressed label decides the answer ([`dialog_answer`]), so the order never changes what a label means.
#[must_use]
pub fn dialog_buttons(request: &ConfirmationRequest) -> Vec<String> {
    if let Some(label) = destructive_file_label(request) {
        return vec![label.to_owned(), "Cancel".to_owned()];
    }
    if request.method == vw_core_api::BROWSER_PAIRING_DIALOG_METHOD {
        return vec![
            vw_vocabulary::texts::CONNECTOR_CONNECT.to_owned(),
            "Not now".to_owned(),
        ];
    }
    if request.method == vw_core_api::NEW_CHAT_RESTORE_DIALOG_METHOD {
        return vec!["Keep".to_owned(), "Pick again".to_owned()];
    }
    if request.method == vw_core_api::LOCAL_NETWORK_DIALOG_METHOD {
        return vec![
            LOCAL_NETWORK_ALLOW.to_owned(),
            LOCAL_NETWORK_BLOCK.to_owned(),
        ];
    }

    if let Some(always) = &request.always
        && request.method == "vibe-work/secretRun"
    {
        return vec![ALLOW_ONCE.to_owned(), always.clone(), "Deny".to_owned()];
    }
    match &request.always {
        Some(always) if request.method == vw_core_api::MCP_KEY_DIALOG_METHOD => vec![
            always.clone(),
            ALLOW_UNTIL_CLOSE.to_owned(),
            DONT_ALLOW.to_owned(),
        ],
        Some(always) => vec![
            once_label(request).to_owned(),
            always.clone(),
            DONT_ALLOW.to_owned(),
        ],
        None => vec![CONTINUE.to_owned(), "Cancel".to_owned()],
    }
}

/// `labels` (last = declining, [`dialog_buttons`]) in the order the Windows task dialog and macOS' `NSAlert` take them.
/// Both make the FIRST button the default (Windows `nDefaultButton` 0: "the first button in the dialog"; macOS: the
/// first added button has Return), so the declining label moves to the front and the others keep their order.
#[must_use]
pub fn system_dialog_order(labels: &[String]) -> Vec<String> {
    match labels.split_last() {
        Some((declining, others)) => std::iter::once(declining).chain(others).cloned().collect(),
        None => Vec::new(),
    }
}

/// The window's generic line, used as the heading when the question is too long for one.
pub const DIALOG_TITLE: &str = "Vibe Work asks for your confirmation";
/// Longest first paragraph used as a dialog's heading.
const HEADING_MAX_CHARS: usize = 300;

/// A dialog `text` ([`dialog_text`], [`shortened_dialog_text`]) split into a heading and the rest, for windows that show
/// a bold first line (GTK: screen readers read it first, after the window title). The heading is the caller's first
/// paragraph (the question); the "who asks" line, when there is one, moves to the top of the rest. A first paragraph
/// longer than 300 characters leaves [`DIALOG_TITLE`] as the heading and the whole text below. Nothing is dropped.
#[must_use]
pub fn dialog_heading(text: &str) -> (String, String) {
    let (lead, body) = [DEBUG_API_LINE, AGENT_LINE]
        .iter()
        .find_map(|line| {
            text.strip_prefix(line)
                .and_then(|rest| rest.strip_prefix("\n\n"))
                .map(|rest| (Some(*line), rest))
        })
        .unwrap_or((None, text));
    let (first, after) = body.split_once("\n\n").unwrap_or((body, ""));
    if first.trim().is_empty() || first.chars().count() > HEADING_MAX_CHARS {
        return (DIALOG_TITLE.to_owned(), text.to_owned());
    }
    let rest = match (lead, after.is_empty()) {
        (Some(line), false) => format!("{line}\n\n{after}"),
        (Some(line), true) => line.to_owned(),
        (None, _) => after.to_owned(),
    };
    (first.to_owned(), rest)
}

/// The decision a pressed button stands for (`pressed`: its label; `None`: closed, failed or no dialog). Fails
/// closed: anything that is not exactly an approving label of this request declines.
#[must_use]
pub fn dialog_answer(request: &ConfirmationRequest, pressed: Option<&str>) -> Confirmation {
    if let Some(label) = destructive_file_label(request) {
        return if pressed == Some(label) {
            Confirmation::Approved
        } else {
            Confirmation::Declined
        };
    }
    if request.method == vw_core_api::BROWSER_PAIRING_DIALOG_METHOD {
        return if pressed == Some(vw_vocabulary::texts::CONNECTOR_CONNECT) {
            Confirmation::Approved
        } else {
            Confirmation::Declined
        };
    }
    if request.method == vw_core_api::LOCAL_NETWORK_DIALOG_METHOD {
        return if pressed == Some(LOCAL_NETWORK_ALLOW) {
            Confirmation::Approved
        } else {
            Confirmation::Declined
        };
    }
    if matches!(
        request.method.as_str(),
        vw_core_api::NEW_CHAT_RESTORE_DIALOG_METHOD
    ) {
        return if pressed == Some("Keep") {
            Confirmation::Approved
        } else {
            Confirmation::Declined
        };
    }
    match (pressed, request.always.as_deref()) {
        (Some(label), Some(always)) if label == always => Confirmation::ApprovedAlways,
        (Some(label), Some(_)) if label == once_label(request) => Confirmation::Approved,
        (Some(CONTINUE), None) => Confirmation::Approved,
        _ => Confirmation::Declined,
    }
}

type Answer = Pin<Box<dyn Future<Output = Confirmation> + Send>>;

/// A cloneable, type-erased confirmer.
#[derive(Clone)]
pub struct SharedConfirmer(Arc<dyn Fn(ConfirmationRequest) -> Answer + Send + Sync>);

impl SharedConfirmer {
    /// Wraps `ask`, which shows the request to the user and resolves to their decision.
    pub fn new<F, Fut>(ask: F) -> Self
    where
        F: Fn(ConfirmationRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Confirmation> + Send + 'static,
    {
        Self(Arc::new(move |request| Box::pin(ask(request))))
    }

    /// Declines every request (used when no dialog can be shown).
    #[must_use]
    pub fn decline() -> Self {
        Self::new(|_| std::future::ready(Confirmation::Declined))
    }
}

impl Confirmer for SharedConfirmer {
    fn confirm(&self, request: &ConfirmationRequest) -> impl Future<Output = Confirmation> + Send {
        (self.0)(request.clone())
    }
}

#[cfg(test)]
mod own_skills_tests {
    use super::{
        ShortOutcome, ShortStep, dialog_answer, dialog_buttons, full_pages, shortened_answer,
        shortened_buttons, system_dialog_order,
    };
    use vw_gate::{Confirmation, ConfirmationRequest, Requester};

    fn protected_file_action(method: &str, affirmative: &str) {
        let request = ConfirmationRequest {
            method: method.to_owned(),
            summary: "Confirm the proposed change?".to_owned(),
            params: serde_json::Value::Null,
            requester: Requester::Window,
            always: None,
        };
        let buttons = dialog_buttons(&request);
        assert_eq!(buttons, [affirmative, "Cancel"]);
        assert_eq!(system_dialog_order(&buttons), ["Cancel", affirmative]);
        assert_eq!(
            dialog_answer(&request, Some(affirmative)),
            Confirmation::Approved
        );
        for pressed in [Some("Delete skill"), Some("Continue"), Some("Cancel"), None] {
            assert_eq!(dialog_answer(&request, pressed), Confirmation::Declined);
        }
    }

    #[test]
    fn protected_file_overwrite_uses_overwrite() {
        protected_file_action("vibe-work/protectedFileOverwrite", "Overwrite");
    }

    #[test]
    fn protected_file_remove_uses_remove() {
        protected_file_action("vibe-work/protectedFileRemove", "Remove");
    }

    #[test]
    fn protected_file_overwrite_and_remove_uses_both_actions() {
        protected_file_action(
            "vibe-work/protectedFileOverwriteAndRemove",
            "Overwrite and remove",
        );
    }

    #[test]
    fn local_skill_delete_uses_specific_native_approval_and_cancel_default() {
        let request = ConfirmationRequest {
            method: "skills/local/delete".to_owned(),
            summary: "Delete the skill “wire-personal”?".to_owned(),
            params: serde_json::json!({"name":"wire-personal","projectRoot":null}),
            requester: Requester::Window,
            always: None,
        };
        let buttons = dialog_buttons(&request);
        assert_eq!(buttons, ["Delete skill", "Cancel"]);
        assert_eq!(buttons.last().map(String::as_str), Some("Cancel"));
        assert_eq!(system_dialog_order(&buttons), ["Cancel", "Delete skill"]);
        assert_eq!(
            dialog_answer(&request, Some("Delete skill")),
            Confirmation::Approved
        );
        for pressed in [
            Some("Continue"),
            Some("Cancel"),
            Some("Delete"),
            Some(""),
            None,
        ] {
            assert_eq!(
                dialog_answer(&request, pressed),
                Confirmation::Declined,
                "unexpected approval for {pressed:?}"
            );
        }
    }

    #[test]
    fn local_skill_delete_never_offers_an_always_answer() {
        let request = ConfirmationRequest {
            method: "skills/local/delete".to_owned(),
            summary: "Delete the skill “wire-personal”?".to_owned(),
            params: serde_json::json!({"name":"wire-personal"}),
            requester: Requester::DebugApi,
            always: Some("Always delete".to_owned()),
        };
        assert_eq!(dialog_buttons(&request), ["Delete skill", "Cancel"]);
        assert_eq!(
            dialog_answer(&request, Some("Always delete")),
            Confirmation::Declined
        );
    }

    #[test]
    fn long_local_skill_delete_approves_only_after_all_pages_with_specific_label() {
        let request = ConfirmationRequest {
            method: "skills/local/delete".to_owned(),
            summary: format!("Delete the skill “wire-personal”?\n\n{}", "a".repeat(1300)),
            params: serde_json::json!({"name":"wire-personal"}),
            requester: Requester::Window,
            always: None,
        };
        let last = ShortStep::Page(full_pages(&request).expect("long request"));
        assert_eq!(
            shortened_buttons(&request, last),
            ["Delete skill", "Cancel"]
        );
        assert_eq!(
            shortened_answer(&request, last, Some("Delete skill")),
            ShortOutcome::Done(Confirmation::Approved)
        );
        assert_eq!(
            shortened_answer(&request, last, Some("Continue")),
            ShortOutcome::Done(Confirmation::Declined)
        );
        assert_eq!(
            shortened_answer(&request, ShortStep::Overview, Some("Delete skill")),
            ShortOutcome::Done(Confirmation::Declined)
        );
    }
}
