//! "Send to Vibe Work": the files, folders and text another program gives the app, from the launch arguments
//! to the window. A system menu entry starts `vibe-work --attach <paths>` (text: `--attach-text -`, read from
//! standard input); a running app receives the same hand-over through its single-instance channel
//! ([`crate::instance`]), a starting app takes it from its own arguments; the inbox holds it until the window takes
//! it and places chips in the composer.
//!
//! Depends on: serde. Called by: `instance` (the wire form), `app` (arguments, the inbox, the take command),
//! [`crate::Host::take_hand_overs`].
//! Invariants:
//! - A hand-over only adds chips the user sees: there is no field that sends, types into the box or picks a chat
//!   (unknown fields are refused), and nothing here reaches Vibe.
//! - Text never travels in the arguments: only `--attach-text -` (standard input) is accepted.
//! - Paths are absolute and exist when admitted; the running app checks again ([`HandOver::admit`]), so a
//!   hand-over from any local program names only real files and folders. A path that does not exist is refused
//!   with its name, and the window shows that.
//! - What waits for the window is remembered by name only (never contents) in the app's data folder, so a
//!   hand-over the window never took is named at the next start instead of vanishing ([`HandOverInbox::persisted`]).
//! - Sizes are bounded: [`MAX_ITEMS`] paths and [`MAX_TEXT_BYTES`] of text per hand-over, [`MAX_PENDING`]
//!   waiting hand-overs, [`MAX_WIRE_BYTES`] on the channel.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use vw_platform::sync::LockRecover;

pub use crate::hand_over_batch::{MAX_BATCH, SALVAGED_BATCH};
use crate::hand_over_refused::RefusedSet;

use serde::{Deserialize, Serialize};

/// Most paths one hand-over adds; the rest are refused with one line.
pub const MAX_ITEMS: usize = 100;
/// Most bytes of text one hand-over carries (1 MiB).
pub const MAX_TEXT_BYTES: usize = 1 << 20;
/// Most hand-overs waiting for the window; later ones are kept by name only and told to it as not received.
pub const MAX_PENDING: usize = 32;
/// Largest hand-over the single-instance channel reads.
pub const MAX_WIRE_BYTES: usize = 4 << 20;

/// What another program handed over.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HandOver {
    /// Absolute paths of files and folders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<PathBuf>,
    /// Text (a selection), when one was handed over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<HandOverText>,
    /// What was named but not admitted, with the reason; the window shows these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<HandOverRefusal>,
}

/// Handed-over text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HandOverText {
    /// The text itself.
    pub text: String,
    /// The program it was selected in, when known (the macOS text service names it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// Something named in a hand-over that was not admitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HandOverRefusal {
    /// The path or "the text", as the user would recognise it.
    pub name: String,
    /// Why, in plain words.
    pub reason: String,
}

impl HandOver {
    /// Whether there is nothing to show (a plain launch).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.text.is_none() && self.refused.is_empty()
    }

    /// Reads a hand-over from launch arguments (the program name included or not); `None` for a launch
    /// without `--attach` / `--attach-text`. Relative paths are resolved against `cwd` (a file manager script
    /// runs in the folder it shows). Exact `--attach` makes every remaining argument a literal path;
    /// file launchers put paths last. `stdin` is read only for the separate `--attach-text -` invocation.
    pub fn from_args<I>(args: I, cwd: &Path, stdin: impl Read) -> Option<Self>
    where
        I: IntoIterator<Item = OsString>,
    {
        let mut named = false;
        let mut capture = false;
        let mut paths = Vec::new();
        let mut refused = Vec::new();
        let mut text_from_stdin = false;
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let value = arg.to_string_lossy();
            if value == "--attach" {
                named = true;
                paths.extend(args.filter(|arg| !arg.is_empty()).map(PathBuf::from));
                break;
            }
            if let Some(path) = value.strip_prefix("--attach=") {
                named = true;
                capture = true;
                if !path.is_empty() {
                    paths.push(PathBuf::from(path));
                }
                continue;
            }
            if value == "--attach-text" {
                named = true;
                capture = false;
                match args.next() {
                    Some(source) if source == "-" => text_from_stdin = true,
                    _ => refused.push(HandOverRefusal {
                        name: "the text".to_owned(),
                        reason: "text is read from standard input only (--attach-text -)"
                            .to_owned(),
                    }),
                }
                continue;
            }
            if value.starts_with("--") {
                capture = false;
                continue;
            }
            if capture && !value.is_empty() {
                paths.push(PathBuf::from(arg));
            }
        }
        if !named {
            return None;
        }
        let mut hand_over = Self {
            paths: paths.into_iter().map(|path| cwd.join(path)).collect(),
            text: None,
            refused,
        };
        if text_from_stdin {
            hand_over.read_text(stdin);
        }
        Some(hand_over.admit())
    }

    fn read_text(&mut self, stdin: impl Read) {
        let mut bytes = Vec::new();
        let read = stdin
            .take(MAX_TEXT_BYTES as u64 + 1)
            .read_to_end(&mut bytes);
        match read {
            Err(error) => self.refuse_text(&format!("it could not be read ({error})")),
            Ok(_) if bytes.len() > MAX_TEXT_BYTES => self.refuse_text(TEXT_TOO_LONG),
            Ok(_) => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                if !text.trim().is_empty() {
                    self.text = Some(HandOverText { text, from: None });
                }
            }
        }
    }

    fn refuse_text(&mut self, reason: &str) {
        self.refused.push(HandOverRefusal {
            name: "the text".to_owned(),
            reason: reason.to_owned(),
        });
    }

    /// The checks the running app applies to every hand-over, wherever it came from: absolute paths that
    /// exist, no duplicates, at most [`MAX_ITEMS`]; text within [`MAX_TEXT_BYTES`] and not blank.
    #[must_use]
    pub fn admit(mut self) -> Self {
        let mut seen = HashSet::new();
        let mut kept = Vec::new();
        let mut over = 0_usize;
        for path in std::mem::take(&mut self.paths) {
            let name = path.display().to_string();
            if !path.is_absolute() {
                self.refused.push(refusal(name, "it is not a full path"));
                continue;
            }
            let path = std::path::absolute(&path).unwrap_or(path);
            if std::fs::metadata(&path).is_err() {
                self.refused.push(refusal(name, "it does not exist"));
                continue;
            }
            if !seen.insert(path.clone()) {
                continue;
            }
            if kept.len() == MAX_ITEMS {
                over += 1;
                continue;
            }
            kept.push(path);
        }
        if over > 0 {
            self.refused.push(refusal(
                format!("{over} more"),
                &format!("at most {MAX_ITEMS} files and folders are added at a time"),
            ));
        }
        self.paths = kept;
        if let Some(text) = self.text.take() {
            if text.text.len() > MAX_TEXT_BYTES {
                self.refuse_text(TEXT_TOO_LONG);
            } else if !text.text.trim().is_empty() {
                self.text = Some(HandOverText {
                    text: text.text,
                    from: text
                        .from
                        .map(|from| from.chars().take(80).collect::<String>())
                        .filter(|from| !from.trim().is_empty()),
                });
            }
        }
        self.refused.truncate(MAX_ITEMS + 2);
        // Sender-controlled strings are bounded where they enter, so no later copy or note can grow with them.
        for refused in &mut self.refused {
            refused.name = cut(&refused.name, MAX_NAME_CHARS);
            refused.reason = cut(&refused.reason, MAX_NAME_CHARS);
        }
        self
    }

    /// The wire form for the single-instance channel.
    ///
    /// # Errors
    /// Serialization errors (none for these types in practice).
    pub fn encode(&self) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec(self)
    }

    /// Reads the wire form; refuses unknown fields and anything larger than [`MAX_WIRE_BYTES`].
    ///
    /// # Errors
    /// The parse error, or a size error.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_WIRE_BYTES {
            return Err("hand-over too large".to_owned());
        }
        serde_json::from_slice(bytes).map_err(|error| error.to_string())
    }

    /// Splits the admitted paths into files and folders (as they are now on disk).
    #[must_use]
    pub fn split_paths(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        self.paths.iter().cloned().partition(|path| !path.is_dir())
    }
}

/// What the window receives for one hand-over: files and folders apart (as they are on disk now), the text, and
/// what was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HandOverView {
    /// The take this hand-over came with: the window acknowledges the batch when the person dealt with its note
    /// (`hand_over_take` with `shown`); acknowledging one batch never forgets another.
    pub batch: u64,
    /// Files admitted by the same core reader as the native picker.
    pub files: Vec<HandOverFile>,
    /// Absolute paths of folders.
    pub folders: Vec<String>,
    /// The handed-over text, if any.
    pub text: Option<HandOverText>,
    /// What was not admitted, with the reason.
    pub refused: Vec<HandOverRefusal>,
}

/// One OS-selected file and its document-store entry; the path is only used to avoid duplicate chips.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HandOverFile {
    /// Original absolute path selected outside the app.
    pub path: String,
    /// Document id and facts; the window uses its usual attachment controller to save and read it.
    pub document: vw_core_api::DocumentView,
}

impl HandOverView {
    /// Admits OS-selected files through the native picker's checks, without sending a turn.
    pub async fn read(hand_over: HandOver, core: &vw_core_api::Core) -> Self {
        let (files, folders) = hand_over.split_paths();
        let mut view = Self {
            batch: 0,
            files: Vec::new(),
            folders: folders
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            text: hand_over.text,
            refused: hand_over.refused,
        };
        for path in files {
            // Composer origin returns facts to this caller; its event does not also place a drop chip.
            let (added, refused) = core
                .add_documents(vec![path.clone()], vw_core_api::DocumentSource::Composer)
                .await;
            view.files
                .extend(added.into_iter().map(|document| HandOverFile {
                    path: path.to_string_lossy().into_owned(),
                    document,
                }));
            view.refused
                .extend(refused.into_iter().map(|r| HandOverRefusal {
                    name: r.name,
                    reason: r.reason,
                }));
        }
        view
    }
}

/// Why a remembered hand-over is named in the window after a restart.
pub const NOT_RECEIVED: &str = "Vibe Work could not receive it. Send it again.";

/// The same sentence about `what` ("it", or a name): the window's reason, and what a refused launch prints.
#[must_use]
pub fn not_received_sentence(what: &str) -> String {
    format!("Vibe Work could not receive {what}. Send it again.")
}

/// What a launch that found an owner and was not served says, and how it exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRefusal {
    /// The sentence shown (dialog or standard error).
    pub text: String,
    /// 1 when a hand-over was not received (the sender must not look successful), else 0.
    pub exit_code: i32,
}

/// The refusal for a launch: when it carried a hand-over, that the hand-over was not received (its first name, and
/// "and <n> more"; exit 1); otherwise `already_running` (exit 0, as before).
#[must_use]
pub fn launch_refusal(hand_over: Option<&HandOver>, already_running: &str) -> LaunchRefusal {
    let plain = || LaunchRefusal {
        text: already_running.to_owned(),
        exit_code: 0,
    };
    let Some(hand_over) = hand_over.filter(|hand_over| !hand_over.is_empty()) else {
        return plain();
    };
    let names = names_of(hand_over);
    let Some(first) = names.first() else {
        return plain();
    };
    let first = cut(first, MAX_NAME_CHARS);
    let what = match names.len() - 1 {
        0 => first,
        more => format!("{first} and {more} more"),
    };
    LaunchRefusal {
        text: not_received_sentence(&what),
        exit_code: 1,
    }
}

const PENDING_FILE: &str = "hand-overs-pending.json";
const TEXT_NAME: &str = "the selected text";
/// Most names remembered across a restart.
const MAX_REMEMBERED: usize = 200;
/// Longest remembered name, in characters (a sender chooses these; the file stays small).
pub(crate) const MAX_NAME_CHARS: usize = 512;
/// Most names the failed-save sentence lists.
const MAX_UNSAVED_SHOWN: usize = 20;
/// Largest remembered-names file read at start; a larger or unreadable one is named as one unknown item.
const MAX_STORE_BYTES: u64 = 1 << 20;
/// Named at the next start when the remembered names themselves cannot be read.
pub const UNREADABLE_NAME: &str = "something sent to Vibe Work earlier";

const TEXT_TOO_LONG: &str = "it is longer than 1 MB";

fn refusal(name: String, reason: &str) -> HandOverRefusal {
    HandOverRefusal {
        name,
        reason: reason.to_owned(),
    }
}

type Notify = Box<dyn Fn() -> bool + Send>;

/// Hand-overs waiting for the window. The single-instance listener and the starting app put them here; the
/// window is told (its subscription) and takes them all at once.
#[derive(Default)]
pub struct HandOverInbox {
    state: Mutex<InboxState>,
}

#[derive(Default)]
struct InboxState {
    pending: Vec<HandOver>,
    /// Taken by the window but not yet shown to the person ([`HandOverInbox::shown`]): still remembered.
    unshown: Vec<(u64, HandOver)>,
    /// The batch the next non-empty take gets (monotonic, persisted with the remembered names; 0 is "no batch").
    next_batch: u64,
    /// Names of hand-overs that arrived while [`MAX_PENDING`] already waited: told to the window as not received.
    overflow: Vec<String>,
    /// Refusals to tell the window ([`HandOverInbox::refuse`]), not yet taken: bounded names and one count.
    refused_fresh: RefusedSet,
    /// Taken by the window with the refusals above, not yet shown: still remembered in the reserved section.
    refused_kept: Vec<(u64, RefusedSet)>,
    /// The last write of the remembered names failed: a restart would not name what waits.
    unsaved: bool,
    notify: Option<Notify>,
    /// Where the waiting names are remembered, when this inbox is persisted.
    store: Option<PathBuf>,
}

impl InboxState {
    /// Writes the names of what waits (or removes the file when nothing does); failure is logged and remembered in
    /// `unsaved`, never fatal.
    fn remember(&mut self) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let mut names: Vec<String> = self.queued_names();
        for name in &mut names {
            *name = cut(name, MAX_NAME_CHARS);
        }
        let mut seen = HashSet::new();
        names.retain(|name| seen.insert(name.clone()));
        if names.len() > MAX_REMEMBERED {
            names.truncate(MAX_REMEMBERED);
            names.push("more that were sent".to_owned());
        }
        // The refusals have their own small section, so the cap above can never cut them.
        let mut seen = HashSet::new();
        let refused: Vec<String> = self
            .refused_list()
            .into_iter()
            .map(|name| cut(&name, MAX_NAME_CHARS))
            .filter(|name| seen.insert(name.clone()))
            .collect();
        // The high-water mark of issued batch ids outlives the names: with none left the file stays (names empty)
        // once any id was issued, so a restart never reuses an id.
        let result = if names.is_empty() && refused.is_empty() && self.next_batch <= 1 {
            match std::fs::remove_file(&store) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        } else {
            serde_json::to_vec(&Remembered {
                names,
                refused,
                next_batch: self.next_batch,
            })
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_private(&store, &bytes))
        };
        self.unsaved = result.is_err();
        if let Err(error) = result {
            tracing::warn!("waiting hand-overs could not be remembered: {error}");
        }
    }

    /// Names of the queue, the taken-but-unshown and the overflow (capped when written).
    fn queued_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for hand_over in self.unshown.iter().map(|(_, h)| h).chain(&self.pending) {
            names.extend(names_of(hand_over));
        }
        names.extend(self.overflow.iter().cloned());
        names
    }

    /// The refusals told to the window and not yet shown, bounded once: at most [`crate::hand_over_refused::MAX_SHOWN_REFUSED`] names and one
    /// "and <n> more".
    fn refused_list(&self) -> Vec<String> {
        let mut all = RefusedSet::default();
        for (_, kept) in &self.refused_kept {
            all = all.merged(kept);
        }
        all.merged(&self.refused_fresh).entries()
    }

    /// Names of everything not yet shown to the person, refusals first (the failed-save sentence lists the first few).
    fn waiting_names(&self) -> Vec<String> {
        let mut names = self.refused_list();
        names.extend(self.queued_names());
        names
    }
}

/// The read-failed reason with what would be lost when the app closes (names that could not be written down);
/// the reason alone when there are none.
#[must_use]
pub fn with_unsaved_names(reason: &str, names: &[String]) -> String {
    if names.is_empty() {
        return reason.to_owned();
    }
    let shown: Vec<String> = names
        .iter()
        .take(MAX_UNSAVED_SHOWN)
        .map(|name| cut(name, MAX_NAME_CHARS))
        .collect();
    let more = names.len().saturating_sub(MAX_UNSAVED_SHOWN);
    let tail = if more > 0 {
        format!(", and {more} more")
    } else {
        String::new()
    };
    format!(
        "{}. If Vibe Work closes, send these again: {}{tail}",
        reason.trim_end_matches('.'),
        shown.join(", ")
    )
}

/// `text` cut to at most `max` characters.
pub(crate) fn cut(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        text.chars().take(max).collect()
    } else {
        text.to_owned()
    }
}

/// What a hand-over is called to the person: its paths, what it names as refused, and "the selected text".
fn names_of(hand_over: &HandOver) -> Vec<String> {
    let mut names: Vec<String> = hand_over
        .paths
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    names.extend(hand_over.refused.iter().map(|r| r.name.clone()));
    if hand_over.text.is_some() {
        names.push(TEXT_NAME.to_owned());
    }
    names
}

/// The names kept on disk for the next start.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Remembered {
    names: Vec<String>,
    /// Refusals told to the window: a reserved section the cap on `names` never truncates.
    #[serde(default)]
    refused: Vec<String>,
    /// The next batch id: a high-water mark that is never lowered, also across restarts and with no names left.
    /// A value that is missing counts as 1; one that is invalid, or beyond [`MAX_BATCH`], counts as exhausted.
    #[serde(
        default = "crate::hand_over_batch::first_batch",
        deserialize_with = "crate::hand_over_batch::lenient_batch"
    )]
    next_batch: u64,
}

/// Writes `bytes` through a fresh sibling file (never following a link left at its path), then renames it over
/// `store`; the file is owner-only on Unix.
fn write_private(store: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let part = store.with_extension("json.part");
    match std::fs::remove_file(&part) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&part)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&part, store)
}

/// The names an earlier run left; `Err(())` when the file exists but cannot be trusted (a link, too large, damaged).
fn read_remembered(store: &Path) -> Result<(Vec<String>, Vec<String>, u64), ()> {
    use std::io::Read;
    let meta = match std::fs::symlink_metadata(store) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new(), 1));
        }
        Err(_) => return Err(()),
    };
    if !meta.is_file() || meta.len() > MAX_STORE_BYTES {
        tracing::warn!("remembered hand-overs were not read: not a plain file of a sane size");
        return Err(());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(store)
        .and_then(|file| file.take(MAX_STORE_BYTES).read_to_end(&mut bytes))
        .map_err(|_| ())?;
    match serde_json::from_slice::<Remembered>(&bytes) {
        Ok(kept) => Ok((
            kept.names.into_iter().take(MAX_REMEMBERED + 1).collect(),
            // Any length: the restore bounds and counts them, so none is dropped uncounted.
            kept.refused,
            // 0 stays 0: a counter that was stored as 0 is repaired below from what was loaded.
            kept.next_batch.min(MAX_BATCH + 1),
        )),
        Err(error) => {
            tracing::warn!("remembered hand-overs were unreadable: {error}");
            Err(())
        }
    }
}

impl HandOverInbox {
    /// An inbox that remembers, in `dir`, the NAMES of what waits for the window (file and folder paths as the sender
    /// passed them, and "the selected text" for text; never contents), so an app that quits before the window took
    /// them can say at its next start which were not received. What an earlier run left is waiting here as one
    /// refusal-only hand-over per name list ([`NOT_RECEIVED`]) and stays remembered until the window has shown it ([`Self::shown`]).
    #[must_use]
    pub fn persisted(dir: &Path) -> Self {
        let store = dir.join(PENDING_FILE);
        let (names, refused_now, next_batch) = read_remembered(&store)
            .unwrap_or_else(|()| (vec![UNREADABLE_NAME.to_owned()], Vec::new(), 0));
        // The names file stores no per-entry ids, so a counter that is missing (0) while entries were loaded cannot be
        // derived from them: start far above anything a run can have issued (never at 1, never near the top).
        let next_batch = match (next_batch, names.is_empty() && refused_now.is_empty()) {
            (0, true) => 1,
            (0, false) => SALVAGED_BATCH,
            (stored, _) => stored,
        };
        let mut refused_fresh = RefusedSet::default();
        for entry in refused_now {
            refused_fresh.add_entry(&entry);
        }
        let pending = if names.is_empty() {
            Vec::new()
        } else {
            vec![HandOver {
                refused: names
                    .into_iter()
                    .map(|name| refusal(name, NOT_RECEIVED))
                    .collect(),
                ..HandOver::default()
            }]
        };
        Self {
            state: Mutex::new(InboxState {
                pending,
                unshown: Vec::new(),
                next_batch,
                overflow: Vec::new(),
                refused_fresh,
                refused_kept: Vec::new(),
                unsaved: false,
                notify: None,
                store: Some(store),
            }),
        }
    }

    /// Keeps `hand_over` for the window and tells its subscriber. Empty hand-overs are ignored. Past
    /// [`MAX_PENDING`] waiting ones the new one is kept by name only (told to the window as not received).
    /// Returns false, keeping nothing, only when even those names no longer fit: the sender must then be told
    /// it was refused, so no send is lost without a word.
    pub fn push(&self, hand_over: HandOver) -> bool {
        if hand_over.is_empty() {
            return true;
        }
        let mut state = self.state.lock_or_recover();
        if state.pending.len() >= MAX_PENDING {
            let names: Vec<String> = names_of(&hand_over)
                .into_iter()
                .map(|name| cut(&name, MAX_NAME_CHARS))
                .collect();
            if state.overflow.len() + names.len() > MAX_REMEMBERED {
                tracing::warn!("a hand-over was refused: too many are waiting for the window");
                return false;
            }
            tracing::warn!(
                "too many hand-overs wait for the window: the next is named as not received"
            );
            state.overflow.extend(names);
        } else {
            state.pending.push(hand_over);
        }
        state.remember();
        if state.notify.as_ref().is_some_and(|notify| !notify()) {
            state.notify = None;
        }
        true
    }

    /// Tells the window now that `hand_over` was not received (the sender cannot be told, as with the macOS services):
    /// its names go into a small separate buffer, not the full queue, and are shown as "Not added" with
    /// [`NOT_RECEIVED`]. Past [`crate::hand_over_refused::MAX_SHOWN_REFUSED`] names only a count is kept, so something is always shown.
    pub fn refuse(&self, hand_over: &HandOver) {
        let mut state = self.state.lock_or_recover();
        for name in names_of(hand_over) {
            state.refused_fresh.add(&name);
        }
        // Remembered like every other waiting name, until the window has shown it.
        state.remember();
        if state.notify.as_ref().is_some_and(|notify| !notify()) {
            state.notify = None;
        }
    }

    /// Sets the window's subscriber (replacing an earlier one, as a reload does); it is called at once when
    /// hand-overs are already waiting (a launch with `--attach` before the window was ready). The subscriber
    /// returns false when it is gone.
    pub fn subscribe(&self, notify: impl Fn() -> bool + Send + 'static) {
        let mut state = self.state.lock_or_recover();
        let waiting = !(state.pending.is_empty()
            && state.refused_fresh.is_empty()
            && state.overflow.is_empty());
        let live = !waiting || notify();
        state.notify = live.then(|| Box::new(notify) as Notify);
    }

    /// Takes every waiting hand-over, oldest first, as one batch. Their names stay remembered until the window
    /// acknowledges THIS batch ([`Self::shown`]); a take whose result never reached the person is therefore named at
    /// the next start. Returns the batch id (0 when nothing was waiting: nothing to acknowledge) and the hand-overs.
    pub fn take_batch(&self) -> (u64, Vec<HandOver>) {
        let mut state = self.state.lock_or_recover();
        let mut taken = std::mem::take(&mut state.pending);
        if !state.overflow.is_empty() {
            let names = std::mem::take(&mut state.overflow);
            taken.push(HandOver {
                refused: names
                    .into_iter()
                    .map(|name| refusal(name, NOT_RECEIVED))
                    .collect(),
                ..HandOver::default()
            });
        }
        let batch = if taken.is_empty() && state.refused_fresh.is_empty() {
            0
        } else {
            let id = state.next_batch.max(1);
            if id > MAX_BATCH {
                // Exhausted: no id is issued (0 never acknowledges anything), so the names stay remembered.
                0
            } else {
                state.next_batch = id + 1;
                id
            }
        };
        state
            .unshown
            .extend(taken.iter().cloned().map(|hand_over| (batch, hand_over)));
        // Refusals told to the window have their own reserved section: they never share the pending/overflow cap.
        if !state.refused_fresh.is_empty() {
            let fresh = std::mem::take(&mut state.refused_fresh);
            taken.push(HandOver {
                refused: fresh
                    .entries()
                    .into_iter()
                    .map(|name| refusal(name, NOT_RECEIVED))
                    .collect(),
                ..HandOver::default()
            });
            state.refused_kept.push((batch, fresh));
        }
        state.remember();
        (batch, taken)
    }

    /// [`Self::take_batch`] without the id, for callers that never acknowledge.
    pub fn take(&self) -> Vec<HandOver> {
        self.take_batch().1
    }

    /// Names of what waits while the remembered-names file could not be written (empty when it is kept): the
    /// window's read-failed note adds them, since a restart would not.
    pub fn unsaved_names(&self) -> Vec<String> {
        let state = self.state.lock_or_recover();
        if state.unsaved {
            let mut seen = HashSet::new();
            let mut names = state.waiting_names();
            names.retain(|name| seen.insert(name.clone()));
            names
        } else {
            Vec::new()
        }
    }

    /// The person dealt with the notes of these batches: forget THEIR names only. Another batch, taken before or
    /// after, is untouched; an unknown id is ignored.
    pub fn shown(&self, batches: &[u64]) {
        let mut state = self.state.lock_or_recover();
        // Batch 0 means "no id was issued": it never forgets anything.
        let batches: Vec<u64> = batches
            .iter()
            .copied()
            .filter(|batch| *batch != 0)
            .collect();
        state.unshown.retain(|(batch, _)| !batches.contains(batch));
        state
            .refused_kept
            .retain(|(batch, _)| !batches.contains(batch));
        state.remember();
    }
}
