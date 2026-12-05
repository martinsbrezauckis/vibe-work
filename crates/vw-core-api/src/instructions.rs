//! Instructions in the core: reads and writes the `AGENTS.md` files Vibe puts in the
//! system prompt. The personal one lives in Vibe Work's own `VIBE_HOME` (the app has its
//! own home, so the command-line tool's `~/.vibe/AGENTS.md` does not apply here).
//!
//! Depends on: `instructions_view` (request and answer types), `core::Shared` (session folders, the
//! home paths), `error`. Called by: `dispatch` (`Command::Instructions`).
//! Invariants:
//! - The personal file is `<own VIBE_HOME>/AGENTS.md`; Projects owns project instruction files.
//! - The user's command-line home is only ever READ (one file, on `readCli`, plus a size-free
//!   existence check for the "can copy" hint). No code path here writes, renames or deletes in it.
//! - A write replaces the file with exactly the given text, through a temporary file in the same
//!   folder and a rename. It is refused when the file is a link (a repository can plant a link, and
//!   a write through it would reach any file the user can write), when the file no longer holds what
//!   the user saw (`expected`), or when the text is too large or holds a NUL.
//! - Every origin reads and writes directly (the Debug API acts as the user; the dialog is
//!   gone). Text and paths are never logged (only lengths).
//! - The personal file may start with Vibe Work's own note (`working_note`): a read never shows it and a
//!   write keeps it in front of the user's text, so the user only sees and edits their own instructions.
//! - Every save gets the next number inside the closure that changes the file (`channels_instructions`), also when the
//!   caller is cancelled right after. Apply takes a number of its own and switches only the OPEN chats that are not on
//!   the newest one; a chat that is closed keeps its number and is compared before its next work
//!   (`instructions_refresh`). Nothing here keeps a list of chats or reads a lock file.

use std::fs;
use std::path::{Path, PathBuf};

use crate::command::{CommandResult, Origin};
use crate::core::Core;
use crate::error::{CoreError, ErrorCode};
use crate::instructions_view::{
    InstructionsDoc, InstructionsRequest, InstructionsResult, InstructionsScope,
};

/// File name Vibe reads in every folder and in its home.
const FILE_NAME: &str = "AGENTS.md";
/// Largest file the app will show or replace.
const MAX_READ_BYTES: u64 = 1024 * 1024;
/// Largest text one write accepts.
const MAX_WRITE_BYTES: usize = 256 * 1024;

/// Where the instruction files live, fixed when the core starts.
#[derive(Debug, Clone, Default)]
pub(crate) struct InstructionsPaths {
    /// Vibe Work's own `VIBE_HOME` (the supervisor's).
    pub(crate) own_home: PathBuf,
    /// The user's Vibe command-line home, when this run may look at it.
    pub(crate) cli_home: Option<PathBuf>,
    /// Explicit launcher authorization for the Project settings hook display.
    pub(crate) managed_hooks: crate::project_hooks::ManagedHookAuthority,
}

/// Tuning of the instructions part of a core.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct InstructionsConfig {
    /// The user's Vibe command-line home (`~/.vibe`, or the folder `VIBE_HOME` names) for the
    /// "copy my CLI instructions" offer. `None` (the default; tests and runs that must not touch the
    /// user's home): the offer is not available. The app sets it; development runs point it at
    /// their own scratch home.
    pub cli_home: Option<PathBuf>,
}

fn invalid(message: impl Into<String>) -> CoreError {
    CoreError::new(ErrorCode::InvalidParams, message)
}

/// A refusal with a stable reason word in `server_code`.
fn refuse(reason: &str, message: impl Into<String>) -> CoreError {
    let mut error = CoreError::new(ErrorCode::Denied, message);
    error.server_code = Some(reason.to_owned());
    error
}

/// Reads the file at `path` as a document (never follows a link).
fn read_doc(path: &Path, folder: Option<String>) -> InstructionsDoc {
    let mut doc = InstructionsDoc {
        path: path.to_string_lossy().into_owned(),
        folder,
        exists: false,
        text: String::new(),
        editable: true,
        note: None,
        cli_available: None,
    };
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return doc,
        Err(error) => {
            doc.editable = false;
            doc.note = Some(format!("The file cannot be read: {}.", error.kind()));
            return doc;
        }
    };
    doc.exists = true;
    if meta.file_type().is_symlink() {
        doc.editable = false;
        doc.note = Some(
            "This file is a link to another file. Vibe Work does not write through links: edit the file it points to.".to_owned(),
        );
    } else if !meta.is_file() {
        doc.editable = false;
        doc.note = Some("AGENTS.md here is a folder, not a file.".to_owned());
    } else if meta.len() > MAX_READ_BYTES {
        doc.editable = false;
        doc.note = Some("The file is over 1 MB. Edit it in your own editor.".to_owned());
    } else {
        match fs::read(path).map(String::from_utf8) {
            Ok(Ok(text)) => {
                // Vibe Work's own note is not the user's text: a file holding only the note reads as no file.
                doc.text = crate::working_note::strip(&text);
                doc.exists = !doc.text.is_empty() || !crate::working_note::is_ours(&text);
            }
            Ok(Err(_)) => {
                doc.editable = false;
                doc.note = Some("The file is not plain UTF-8 text, so it is not shown.".to_owned());
            }
            Err(error) => {
                doc.editable = false;
                doc.note = Some(format!("The file cannot be read: {}.", error.kind()));
            }
        }
    }
    doc
}

/// Adds the "a CLI file can be copied" hint to a personal document.
fn with_cli(mut doc: InstructionsDoc, cli_home: Option<&Path>) -> InstructionsDoc {
    doc.cli_available =
        Some(cli_home.is_some_and(|home| cli_text(&home.join(FILE_NAME)).is_some()));
    doc
}

/// True when `path` is a regular, non-empty, readable text file (the CLI copy offer).
fn cli_text(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    // A link is followed here on purpose: the user's own CLI file may be one (dotfile managers),
    // and this is a read of a file the user already owns. Size is bounded.
    let target = if meta.file_type().is_symlink() {
        fs::metadata(path).ok()?
    } else {
        meta
    };
    if !target.is_file() || target.len() > MAX_READ_BYTES {
        return None;
    }
    let text = String::from_utf8(fs::read(path).ok()?).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

/// Writes `text` into `path` through a temporary file next to it.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent folder"))?;
    fs::create_dir_all(dir)?;
    vw_platform::atomic_file::replace_file(
        path,
        text.as_bytes(),
        vw_platform::atomic_file::MetadataPolicy::PreservePermissions,
    )
}

/// The comparable form of "what the user saw": a missing file and an empty one are the same.
fn normalized(text: Option<&str>) -> &str {
    text.unwrap_or("")
}

/// The pure part of a write, run off the async threads: checks the file, then replaces it.
fn write_checked(
    path: &Path,
    folder: Option<String>,
    text: &str,
    expected: Option<&str>,
    cli: Option<&Path>,
    saved: impl FnOnce(),
) -> Result<InstructionsDoc, CoreError> {
    let current = read_doc(path, folder.clone());
    if current.exists && !current.editable {
        return Err(refuse(
            "notEditable",
            current
                .note
                .unwrap_or_else(|| "this file cannot be edited here".to_owned()),
        ));
    }
    // The personal file is compared as it is on disk: it must be exactly what the user was shown, or our exact
    // note followed by it (`working_note::shows_as`), so no text the user did not see can slip through a save.
    let raw = if current.exists {
        Some(fs::read_to_string(path).unwrap_or_default())
    } else {
        None
    };
    let stale = match &raw {
        Some(raw) => !crate::working_note::shows_as(raw, normalized(expected)),
        None => normalized(Some(&current.text)) != normalized(expected),
    };
    if stale {
        return Err(refuse(
            "changedOnDisk",
            "AGENTS.md changed after it was loaded. Load it again, then save your change.",
        ));
    }
    if !current.exists && text.is_empty() {
        return Ok(with_cli(current, cli));
    }
    // The personal file keeps Vibe Work's note in front of the user's text when it had one.
    let existing = raw.unwrap_or_else(|| fs::read_to_string(path).unwrap_or_default());
    let composed = crate::working_note::keep(&existing, text);
    write_atomic(path, &composed).map_err(|error| {
        CoreError::new(
            ErrorCode::Internal,
            format!("AGENTS.md could not be written: {}", error.kind()),
        )
    })?;
    // The file changed: this save gets its number now, inside the blocking closure, so a caller that is cancelled
    // right after the write cannot leave the change without one.
    saved();
    Ok(with_cli(read_doc(path, folder), cli))
}

impl Core {
    /// Executes one instructions request for `origin`.
    pub(crate) async fn instructions(
        &self,
        origin: Origin,
        request: InstructionsRequest,
    ) -> Result<CommandResult, CoreError> {
        let result = match request {
            InstructionsRequest::Read { .. } => {
                let (path, folder) = self.target()?;
                let cli = self.shared.instructions.cli_home.clone();
                let doc =
                    blocking(move || with_cli(read_doc(&path, folder), cli.as_deref())).await?;
                InstructionsResult::Doc { doc }
            }
            InstructionsRequest::ReadCli {} => self.read_cli().await?,
            InstructionsRequest::Write {
                scope,
                text,
                expected,
            } => {
                let doc = self.write(origin, scope, text, expected).await?;
                InstructionsResult::Doc { doc }
            }
            InstructionsRequest::Apply { .. } => {
                self.apply_instruction_folder(origin, None).await?
            }
        };
        Ok(CommandResult::Instructions { result })
    }

    /// `readCli`: reads the CLI home's personal file with the user's rights.
    async fn read_cli(&self) -> Result<InstructionsResult, CoreError> {
        let home = self.shared.instructions.cli_home.clone().ok_or_else(|| {
            refuse(
                "notConfigured",
                "this run does not look at the command-line home",
            )
        })?;
        let text = blocking(move || cli_text(&home.join(FILE_NAME))).await?;
        Ok(InstructionsResult::Cli {
            available: text.is_some(),
            text: text.unwrap_or_default(),
        })
    }

    /// `write`: validates the text and replaces the file with the user's rights.
    async fn write(
        &self,
        origin: Origin,
        scope: InstructionsScope,
        text: String,
        expected: Option<String>,
    ) -> Result<InstructionsDoc, CoreError> {
        if text.len() > MAX_WRITE_BYTES {
            return Err(invalid(format!(
                "the text is {} bytes; at most {MAX_WRITE_BYTES} are accepted",
                text.len()
            )));
        }
        if text.contains('\0') {
            return Err(invalid("the text holds a NUL character"));
        }
        let (path, folder) = self.target()?;
        let cli = self.shared.instructions.cli_home.clone();
        let shared = self.shared.clone();
        let doc = blocking(move || {
            write_checked(
                &path,
                folder,
                &text,
                expected.as_deref(),
                cli.as_deref(),
                || {
                    shared.channels.instruction_saved(None);
                },
            )
        })
        .await??;
        tracing::info!(
            origin = origin.as_str(),
            scope = ?scope,
            characters = doc.text.chars().count(),
            "core: instructions written"
        );
        Ok(doc)
    }

    /// Switches the open chats that may hold the text of a changed project file.
    pub(crate) async fn apply_project_instruction_folder(
        &self,
        origin: Origin,
        folder: &str,
    ) -> Result<InstructionsResult, CoreError> {
        self.apply_instruction_folder(origin, Some(folder.to_owned()))
            .await
    }

    /// Apply: gives the saved text to every open chat it applies to that is not on it yet. A chat that is closed keeps
    /// its number and is switched before its next work (`instructions_refresh`). Apply also takes a number itself,
    /// so it keeps working after a change made outside the app.
    async fn apply_instruction_folder(
        &self,
        origin: Origin,
        folder: Option<String>,
    ) -> Result<InstructionsResult, CoreError> {
        let shared = &self.shared;
        shared
            .channels
            .instruction_saved(folder.as_deref().map(Path::new));
        let open: Vec<String> = shared
            .channels
            .open_channels()
            .into_iter()
            .map(|channel| channel.session_id)
            .collect();
        let (mut reopened, mut first_error) = (0_u32, None);
        for id in &open {
            if !crate::instructions_refresh::stale(shared, id) {
                continue;
            }
            match self.apply_instruction_session(origin, id, None).await {
                Ok(crate::instructions_refresh::Switched::Fresh) => reopened += 1,
                Ok(_) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        // Only the chats Apply left stale after a successful call: the notice promises that they switch.
        let waiting = open
            .iter()
            .filter(|id| {
                shared.channels.has_channel(id) && crate::instructions_refresh::stale(shared, id)
            })
            .count();
        let waiting = u32::try_from(waiting).unwrap_or(u32::MAX);
        let scope = if folder.is_some() {
            vw_vocabulary::label("workNames", "projectTab")
        } else {
            "Personal"
        };
        if let Some(error) = first_error {
            tracing::warn!(%scope, reopened, waiting, "core: instructions refresh incomplete");
            return Err(error);
        }
        tracing::info!(%scope, reopened, waiting, "core: instructions applied");
        Ok(InstructionsResult::Applied { reopened, waiting })
    }

    /// The personal file in Vibe Work's own home.
    fn target(&self) -> Result<(PathBuf, Option<String>), CoreError> {
        let home = &self.shared.instructions.own_home;
        if home.as_os_str().is_empty() {
            return Err(refuse("notConfigured", "this run has no Vibe Work home"));
        }
        Ok((home.join(FILE_NAME), None))
    }
}

/// Runs blocking file work off the async threads.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| CoreError::new(ErrorCode::Internal, "file work was cancelled"))
}

// The stand-in server is a script with an executable bit, as in `restore_cancel_tests.rs`.
#[cfg(all(test, unix))]
#[path = "instruction_number_tests/mod.rs"]
mod number_tests;
#[cfg(test)]
#[path = "instructions_write_tests.rs"]
mod write_tests;
