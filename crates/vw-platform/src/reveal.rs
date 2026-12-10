//! Show a folder in the operating system's file manager.
//!
//! Depends on: std only (`explorer`, `open -R`, `xdg-open` with a fixed program name and the path as
//! one argument, never through a shell). Called by: vw-host (`Host::reveal_folder`) after the host
//! has checked that a session or saved project's main folder uses that path.
//! Invariants:
//! - Only an existing directory is opened, judged on its CANONICAL path (symlinks and junctions
//!   resolved), and the canonical path is what the opener gets: a link to a file or to a program
//!   cannot be passed off as a folder.
//! - macOS uses `open -R` (reveal in Finder, the item selected): a `.app` bundle is a directory, and
//!   plain `open` would launch it.
//! - Windows refuses every path that is not on a local drive (`\\server\share`, `//server/share`,
//!   `\\?\UNC\...`, `\\.\...` device paths, `\\?\GLOBALROOT\...`): opening a network path makes
//!   Windows authenticate to that server with the user's credentials. The check runs on the given
//!   text before any filesystem access, and again on the canonical path (a local junction can point
//!   to a share). Residual: resolving such a junction already touches the share; refusing it
//!   afterwards still keeps Explorer from opening it.
//! - The child is detached and reaped on a helper thread (no zombie). `xdg-open` is watched for [`WATCH`]: it hands
//!   the folder to the desktop and exits at once, and one that exits with an error in that time (no desktop
//!   session, no file manager) is a failure the person is told about. A longer-running opener counts as started.
//! - Explorer reports exit code 1 even on success, so the exit status of Explorer and Finder is not inspected.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::paths::plain_path;

/// How long `xdg-open` is watched for an early failing exit (see the module invariants).
const WATCH: Duration = Duration::from_millis(1500);

/// Why a folder could not be shown.
#[derive(Debug, thiserror::Error)]
pub enum RevealError {
    /// Not an absolute path to an existing directory (after resolving links).
    #[error("not an existing folder: {0}")]
    NotAFolder(String),
    /// A network or device path (Windows): never opened.
    #[error("not a folder on a local drive: {0}")]
    NotLocal(String),
    /// The file manager could not be started.
    #[error("the file manager could not be started: {0}")]
    Spawn(String),
}

/// The file manager opener of one operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opener {
    /// Windows Explorer.
    Explorer,
    /// macOS Finder through `open -R`.
    Finder,
    /// Linux and other Unix desktops (`xdg-open`).
    XdgOpen,
}

impl Opener {
    /// The opener of the platform this binary was built for.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Explorer
        } else if cfg!(target_os = "macos") {
            Self::Finder
        } else {
            Self::XdgOpen
        }
    }

    /// Program and arguments that show `path` (already checked by [`reveal_target`]).
    #[must_use]
    pub fn command(self, path: &Path) -> (&'static str, Vec<OsString>) {
        match self {
            Self::Explorer => ("explorer", vec![path.as_os_str().to_owned()]),
            Self::Finder => ("open", vec!["-R".into(), path.as_os_str().to_owned()]),
            Self::XdgOpen => ("xdg-open", vec![path.as_os_str().to_owned()]),
        }
    }
}

/// Windows: `text` as Explorer should get it when it names a local drive (`C:\x`, or the verbatim
/// `\\?\C:\x` that `canonicalize` returns, prefix dropped); `None` for every other form (see the
/// module invariants). Pure string logic, so it is tested on every platform.
#[must_use]
pub fn windows_local_drive_path(text: &str) -> Option<String> {
    let drive = |s: &str| {
        let b = s.as_bytes();
        b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/')
    };
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return drive(rest).then(|| rest.to_owned());
    }
    drive(text).then(|| text.to_owned())
}

/// The path to hand to the opener: absolute, local (Windows), existing, a directory, canonical.
///
/// # Errors
/// [`RevealError::NotAFolder`] for a relative, missing or non-directory path (also when a link
/// resolves to a file); [`RevealError::NotLocal`] for a network or device path on Windows.
pub fn reveal_target(path: &Path) -> Result<PathBuf, RevealError> {
    let shown = || path.display().to_string();
    if !path.is_absolute() {
        return Err(RevealError::NotAFolder(shown()));
    }
    // Before any filesystem access: even a metadata read of a UNC path contacts the server.
    if cfg!(windows) && windows_local_drive_path(&path.to_string_lossy()).is_none() {
        return Err(RevealError::NotLocal(shown()));
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| RevealError::NotAFolder(shown()))?;
    let canonical = if cfg!(windows) {
        let text = canonical.to_string_lossy().into_owned();
        PathBuf::from(windows_local_drive_path(&text).ok_or(RevealError::NotLocal(text))?)
    } else {
        canonical
    };
    if !canonical.is_dir() {
        return Err(RevealError::NotAFolder(shown()));
    }
    Ok(canonical)
}

impl RevealError {
    /// The sentence to show a person when `folder` could not be opened: what happened and where the folder is, so the
    /// person can open it by hand. It never carries the system's raw error text.
    #[must_use]
    pub fn plain(&self, folder: &Path) -> String {
        let place = plain_path(folder);
        match self {
            Self::Spawn(_) => format!(
                "The folder could not be opened because no file manager could be started. It is at {}.",
                place.display()
            ),
            Self::NotAFolder(_) | Self::NotLocal(_) => {
                format!(
                    "The folder could not be opened. It is at {}.",
                    place.display()
                )
            }
        }
    }
}

/// Opens `path` in the file manager (see [`reveal_target`] for what is accepted).
///
/// # Errors
/// [`RevealError::NotAFolder`] / [`RevealError::NotLocal`] from [`reveal_target`];
/// [`RevealError::Spawn`] when the opener program cannot start, or `xdg-open` exits with an error at once.
pub fn reveal_folder(path: &Path) -> Result<(), RevealError> {
    let target = reveal_target(path)?;
    let opener = Opener::current();
    let (program, args) = opener.command(&target);
    let mut command = crate::process_command::hidden(program);
    crate::child_env::remove_own_run_settings(&mut command);
    command.args(args);
    launch(command, matches!(opener, Opener::XdgOpen).then_some(WATCH))
}

/// Starts `command` detached. With `watch`, waits up to that long and reports an opener that already exited with an
/// error; one still running after it counts as started. Every child is reaped.
fn launch(mut command: Command, watch: Option<Duration>) -> Result<(), RevealError> {
    let mut child = command
        .spawn()
        .map_err(|error| RevealError::Spawn(error.to_string()))?;
    if let Some(limit) = watch {
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => {
                    return Err(RevealError::Spawn(format!(
                        "the opener stopped with {status}"
                    )));
                }
                Ok(None) if started.elapsed() < limit => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break,
            }
        }
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
#[path = "reveal_tests.rs"]
mod tests;
