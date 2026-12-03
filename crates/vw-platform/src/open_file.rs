//! "Open with default app" and "Show in folder" for one file. Never runs a file: only kinds on a
//! positive list of documents, pictures, media and archives are handed to the OS opener; HTML and SVG are "active"
//! (the default browser runs their scripts with network access) and the caller must have asked the user first;
//! everything else, and any file whose first bytes are a program (ELF, PE, Mach-O, `#!` script) or that carries an
//! execute permission bit, is refused whatever its name says.
//!
//! Depends on: std only (`xdg-open`, `open`, `explorer` with a fixed program name and the canonical path as one
//! argument, never through a shell), `reveal` (the Windows local-drive rule). Called by: vw-core-api (`files open`,
//! `files reveal`) after it checked that the file lies inside an allowed folder.
//! Invariants:
//! - The class is decided again here on the CANONICAL path and the opened file's first bytes, right before the
//!   opener starts (the core's earlier check does not count).
//! - Windows: network and device paths are refused before any filesystem access (same rule as `reveal`).
//! - The child is detached and reaped on a helper thread (no zombie, no waiting).

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::reveal::windows_local_drive_path;

/// How a file may be handed to the OS opener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenClass {
    /// A document, picture, media file or archive: opened directly when the user asks.
    Passive,
    /// HTML or SVG: the default app (a browser) runs its scripts with network access; ask the user first.
    Active,
    /// Anything else, or a program: never opened.
    Refused,
}

/// Extensions opened directly. Legacy Office formats (`.doc`, `.xls`, `.ppt`) and macro-enabled ones are left
/// out: they can carry macros.
const PASSIVE: &[&str] = &[
    "pdf", "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "avif", "heic", "ico", "txt",
    "md", "markdown", "log", "csv", "tsv", "json", "yaml", "yml", "toml", "rtf", "docx", "xlsx",
    "pptx", "odt", "ods", "odp", "epub", "mp3", "wav", "ogg", "flac", "m4a", "aac", "opus", "mp4",
    "m4v", "mov", "webm", "mkv", "avi", "zip", "tar", "gz", "tgz", "7z",
];
/// Extensions opened only after the user confirmed (a browser runs them).
const ACTIVE: &[&str] = &["html", "htm", "xhtml", "svg"];

/// True when `head` (a file's first bytes) starts like a program.
#[must_use]
pub fn looks_like_program(head: &[u8]) -> bool {
    const MAGIC: &[&[u8]] = &[
        b"\x7fELF",
        b"MZ",
        b"#!",
        b"\xfe\xed\xfa\xce",
        b"\xfe\xed\xfa\xcf",
        b"\xce\xfa\xed\xfe",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        // Linux launcher (`.desktop`): `xdg-open` can choose the handler from the content, whatever the name says.
        b"[Desktop Entry]",
    ];
    MAGIC.iter().any(|m| head.starts_with(m))
}

/// The class of a file named `name` whose first bytes are `head` (pure: tested on every platform).
#[must_use]
pub fn open_class(name: &str, head: &[u8]) -> OpenClass {
    if looks_like_program(head) {
        return OpenClass::Refused;
    }
    let Some((_, ext)) = name.rsplit_once('.') else {
        return OpenClass::Refused;
    };
    let ext = ext.to_ascii_lowercase();
    if PASSIVE.contains(&ext.as_str()) {
        OpenClass::Passive
    } else if ACTIVE.contains(&ext.as_str()) {
        OpenClass::Active
    } else {
        OpenClass::Refused
    }
}

/// Why a file was not opened or shown.
#[derive(Debug, thiserror::Error)]
pub enum OpenFileError {
    /// Not an absolute path to an existing regular file (after resolving links).
    #[error("not an existing file: {0}")]
    NotAFile(String),
    /// A network or device path (Windows): never opened.
    #[error("not a file on a local drive: {0}")]
    NotLocal(String),
    /// The file could run a program, or its kind is not on the list of files Vibe Work opens.
    #[error(
        "Vibe Work does not open this kind of file with another app (it could run a program). Use Show in folder."
    )]
    NotOpenable,
    /// HTML or SVG without the user's confirmation.
    #[error("opening this file runs its scripts in your browser; it needs your confirmation")]
    NeedsConfirmation,
    /// The opener program could not be started.
    #[error("the default app could not be started: {0}")]
    Spawn(String),
}

/// The canonical regular file for `path` (absolute, local on Windows).
fn canonical_file(path: &Path) -> Result<PathBuf, OpenFileError> {
    let shown = || path.display().to_string();
    if !path.is_absolute() {
        return Err(OpenFileError::NotAFile(shown()));
    }
    if cfg!(windows) && windows_local_drive_path(&path.to_string_lossy()).is_none() {
        return Err(OpenFileError::NotLocal(shown()));
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| OpenFileError::NotAFile(shown()))?;
    let canonical = if cfg!(windows) {
        let text = canonical.to_string_lossy().into_owned();
        PathBuf::from(windows_local_drive_path(&text).ok_or(OpenFileError::NotLocal(text))?)
    } else {
        canonical
    };
    if !canonical.is_file() {
        return Err(OpenFileError::NotAFile(shown()));
    }
    Ok(canonical)
}

/// The class of the file at `path`, judged on its canonical path, its first 512 bytes and (Unix) its permission
/// bits: a file anyone may execute is [`OpenClass::Refused`].
///
/// # Errors
/// [`OpenFileError::NotAFile`] / [`OpenFileError::NotLocal`].
pub fn file_open_class(path: &Path) -> Result<(PathBuf, OpenClass), OpenFileError> {
    let canonical = canonical_file(path)?;
    let mut head = [0_u8; 512];
    let mut file = std::fs::File::open(&canonical)
        .map_err(|_| OpenFileError::NotAFile(path.display().to_string()))?;
    let read = file.read(&mut head).unwrap_or(0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Fail closed: unknown permissions count as executable.
        let mode = file.metadata().map_or(0o111, |m| m.permissions().mode());
        if mode & 0o111 != 0 {
            return Ok((canonical, OpenClass::Refused));
        }
    }
    let name = canonical
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let class = open_class(&name, head.get(..read).unwrap_or_default());
    Ok((canonical, class))
}

fn spawn_detached(program: &str, args: Vec<std::ffi::OsString>) -> Result<(), OpenFileError> {
    let mut command = crate::process_command::hidden(program);
    crate::child_env::remove_own_run_settings(&mut command);
    let mut child = command
        .args(args)
        .spawn()
        .map_err(|error| OpenFileError::Spawn(error.to_string()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Opens `path` with the user's default app. `confirmed`: the user agreed in a dialog (needed for
/// [`OpenClass::Active`] files).
///
/// # Errors
/// Every [`OpenFileError`] for the reasons named in the module docs.
pub fn open_file(path: &Path, confirmed: bool) -> Result<(), OpenFileError> {
    let (canonical, class) = file_open_class(path)?;
    match class {
        OpenClass::Refused => return Err(OpenFileError::NotOpenable),
        OpenClass::Active if !confirmed => return Err(OpenFileError::NeedsConfirmation),
        OpenClass::Active | OpenClass::Passive => {}
    }
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    spawn_detached(program, vec![canonical.into_os_string()])
}

/// Interprets a file-manager dispatch without treating a failed helper as success.
fn reveal_dispatch_result(
    windows: bool,
    status: Result<Option<bool>, String>,
) -> Result<(), OpenFileError> {
    match status {
        Err(error) => Err(OpenFileError::Spawn(error)),
        Ok(_) if windows => Ok(()),
        Ok(Some(true)) => Ok(()),
        Ok(Some(false) | None) => Err(OpenFileError::Spawn("the file manager did not open".into())),
    }
}

#[cfg(not(windows))]
fn run_file_manager(program: &str, args: Vec<std::ffi::OsString>) -> Result<Option<bool>, String> {
    let mut command = crate::process_command::hidden(program);
    crate::child_env::remove_own_run_settings(&mut command);
    command
        .args(args)
        .status()
        .map(|status| Some(status.success()))
        .map_err(|error| error.to_string())
}

/// A fixed logical entry held open through the file-manager handoff. No link or reparse point is accepted.
pub struct CheckedReveal {
    path: PathBuf,
    held: std::fs::File,
    identity: crate::final_path::FileIdentity,
    home: PathBuf,
    held_home: std::fs::File,
    home_identity: crate::final_path::FileIdentity,
}

fn ordinary_entry(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    ordinary_metadata(&meta)
}

fn ordinary_metadata(meta: &std::fs::Metadata) -> bool {
    ordinary_unlinked(meta) && meta.is_file()
}

fn ordinary_unlinked(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

fn ordinary_home(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| ordinary_unlinked(&meta) && meta.is_dir())
}

#[cfg(unix)]
fn open_logical(path: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags, open};
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    Ok(fd.into())
}

#[cfg(windows)]
fn open_logical(path: &Path) -> std::io::Result<std::fs::File> {
    crate::final_path::open_metadata_no_follow(path)
}

#[cfg(not(any(unix, windows)))]
fn open_logical(_path: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::ErrorKind::Unsupported.into())
}

impl CheckedReveal {
    /// Opens the entry without following links and holds it for the handoff.
    ///
    /// # Errors
    /// If the entry cannot be opened or is not an ordinary file.
    pub fn open(path: PathBuf) -> Result<Self, OpenFileError> {
        let bad = || OpenFileError::NotAFile(path.display().to_string());
        if !path.is_absolute()
            || (cfg!(windows) && windows_local_drive_path(&path.to_string_lossy()).is_none())
        {
            return Err(bad());
        }
        let home = path.parent().ok_or_else(bad)?.to_path_buf();
        if !ordinary_home(&home) || !ordinary_entry(&path) {
            return Err(bad());
        }
        let held_home = open_logical(&home).map_err(|_| bad())?;
        let home_identity = crate::final_path::identity(&held_home)
            .map_err(|_| bad())?
            .0;
        let held = open_logical(&path).map_err(|_| bad())?;
        let identity = crate::final_path::identity(&held).map_err(|_| bad())?.0;
        let checked = Self {
            path,
            held,
            identity,
            home,
            held_home,
            home_identity,
        };
        checked.recheck()?;
        Ok(checked)
    }

    /// Recheck the logical entry and held identity; fail closed if anything changed.
    ///
    /// # Errors
    /// If the logical entry is no longer the same ordinary local file.
    pub fn recheck(&self) -> Result<(), OpenFileError> {
        let bad = || OpenFileError::NotAFile(self.path.display().to_string());
        if !ordinary_home(&self.home) || !ordinary_entry(&self.path) {
            return Err(bad());
        }
        let home_meta = self.held_home.metadata().map_err(|_| bad())?;
        let current_home = open_logical(&self.home).map_err(|_| bad())?;
        let current_home_meta = current_home.metadata().map_err(|_| bad())?;
        let resolved_home = self.home.canonicalize().map_err(|_| bad())?;
        if !ordinary_unlinked(&home_meta)
            || !home_meta.is_dir()
            || !ordinary_unlinked(&current_home_meta)
            || !current_home_meta.is_dir()
            || crate::final_path::identity(&current_home)
                .map_err(|_| bad())?
                .0
                != self.home_identity
            || crate::final_path::final_path(&self.held_home).map_err(|_| bad())? != resolved_home
            || crate::final_path::final_path(&current_home).map_err(|_| bad())? != resolved_home
        {
            return Err(bad());
        }
        let current = open_logical(&self.path).map_err(|_| bad())?;
        let resolved_file = self.path.canonicalize().map_err(|_| bad())?;
        if !ordinary_metadata(&self.held.metadata().map_err(|_| bad())?)
            || !ordinary_metadata(&current.metadata().map_err(|_| bad())?)
            || crate::final_path::identity(&current).map_err(|_| bad())?.0 != self.identity
            || crate::final_path::final_path(&self.held).map_err(|_| bad())? != resolved_file
            || crate::final_path::final_path(&current).map_err(|_| bad())? != resolved_file
            || !ordinary_home(&self.home)
            || !ordinary_entry(&self.path)
        {
            return Err(bad());
        }
        let last_home = open_logical(&self.home).map_err(|_| bad())?;
        let last_meta = last_home.metadata().map_err(|_| bad())?;
        if !ordinary_unlinked(&last_meta)
            || !last_meta.is_dir()
            || crate::final_path::identity(&last_home)
                .map_err(|_| bad())?
                .0
                != self.home_identity
            || !ordinary_home(&self.home)
        {
            return Err(bad());
        }
        Ok(())
    }
}

fn dispatch_checked(
    checked: &CheckedReveal,
    dispatch: impl FnOnce(&Path) -> Result<(), OpenFileError>,
) -> Result<(), OpenFileError> {
    let target = if cfg!(any(windows, target_os = "macos")) {
        checked.path.as_path()
    } else {
        checked
            .path
            .parent()
            .ok_or_else(|| OpenFileError::NotAFile(checked.path.display().to_string()))?
    };
    checked.recheck()?;
    dispatch(target)
}

/// Shows a checked logical file in the file manager; never hands it to an application handler.
///
/// # Errors
/// When the file is no longer ordinary/local or the file manager could not be dispatched.
pub fn reveal_checked_file(checked: &CheckedReveal) -> Result<(), OpenFileError> {
    dispatch_checked(checked, dispatch_reveal)
}

#[cfg(any(windows, test))]
fn explorer_select_argument(logical: &Path) -> Result<std::ffi::OsString, OpenFileError> {
    let text = logical
        .as_os_str()
        .to_str()
        .ok_or_else(|| OpenFileError::NotAFile("the file name cannot be represented".into()))?;
    let drive = windows_local_drive_path(text)
        .filter(|path| !path.contains('"'))
        .ok_or_else(|| OpenFileError::NotLocal(text.to_owned()))?;
    let mut argument = std::ffi::OsString::from("/select,\"");
    argument.push(drive);
    argument.push("\"");
    Ok(argument)
}

fn dispatch_reveal(logical: &Path) -> Result<(), OpenFileError> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = crate::process_command::hidden("explorer");
        crate::child_env::remove_own_run_settings(&mut command);
        let result = command.raw_arg(explorer_select_argument(logical)?).spawn();
        let status = match result {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                Ok(None)
            }
            Err(error) => Err(error.to_string()),
        };
        reveal_dispatch_result(true, status)
    }
    #[cfg(not(windows))]
    {
        let (program, args) = if cfg!(target_os = "macos") {
            ("open", vec!["-R".into(), logical.as_os_str().to_owned()])
        } else {
            ("xdg-open", vec![logical.as_os_str().to_owned()])
        };
        reveal_dispatch_result(false, run_file_manager(program, args))
    }
}

/// Shows `path` in the file manager: selected (Windows, macOS) or its folder opened (Linux desktops).
///
/// # Errors
/// [`OpenFileError::NotAFile`] / [`OpenFileError::NotLocal`] / [`OpenFileError::Spawn`].
pub fn reveal_file(path: &Path) -> Result<(), OpenFileError> {
    let canonical = canonical_file(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer parses `/select,"<path>"` itself; Windows paths cannot contain `"`.
        let mut child = crate::process_command::hidden("explorer")
            .raw_arg(format!("/select,\"{}\"", canonical.display()))
            .spawn()
            .map_err(|error| OpenFileError::Spawn(error.to_string()))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if cfg!(target_os = "macos") {
            spawn_detached("open", vec!["-R".into(), canonical.into_os_string()])
        } else {
            let folder = canonical
                .parent()
                .map_or_else(|| canonical.clone(), Path::to_path_buf);
            spawn_detached("xdg-open", vec![folder.into_os_string()])
        }
    }
}

#[cfg(test)]
mod checked_reveal_tests {
    use super::*;
    use std::cell::Cell;

    fn regular() -> (tempfile::TempDir, PathBuf, CheckedReveal) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("config.toml");
        std::fs::write(&path, "config").unwrap();
        let checked = CheckedReveal::open(path.clone()).unwrap();
        (dir, path, checked)
    }

    #[test]
    fn fixed_logical_target_dispatches_and_replacement_after_core_recheck_does_not() {
        let (dir, path, checked) = regular();
        checked.recheck().unwrap(); // the core's earlier check
        let called = Cell::new(false);
        dispatch_checked(&checked, |target| {
            called.set(true);
            let expected = if cfg!(any(windows, target_os = "macos")) {
                path.as_path()
            } else {
                path.parent().unwrap()
            };
            assert_eq!(target, expected);
            Ok(())
        })
        .unwrap();
        assert!(called.replace(false));
        std::fs::rename(&path, dir.path().join("old.toml")).unwrap();
        std::fs::write(&path, "replacement").unwrap();
        assert!(
            dispatch_checked(&checked, |_| {
                called.set(true);
                Ok(())
            })
            .is_err()
        );
        assert!(!called.get());
    }

    #[cfg(unix)]
    #[test]
    fn initial_and_retargeted_in_home_symlinks_are_never_dispatched() {
        let (dir, path, checked) = regular();
        checked.recheck().unwrap();
        let inside = dir.path().join("real.toml");
        std::fs::rename(&path, &inside).unwrap();
        std::os::unix::fs::symlink(&inside, &path).unwrap();
        assert!(CheckedReveal::open(path.clone()).is_err());
        let called = Cell::new(false);
        assert!(
            dispatch_checked(&checked, |_| {
                called.set(true);
                Ok(())
            })
            .is_err()
        );
        assert!(!called.get());
    }

    #[cfg(unix)]
    #[test]
    fn a_retargeted_home_link_never_dispatches_the_old_destination() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join("config.toml"), "old").unwrap();
        let checked = CheckedReveal::open(home.join("config.toml")).unwrap();
        let old = root.path().join("old-home");
        std::fs::rename(&home, &old).unwrap();
        std::os::unix::fs::symlink(&old, &home).unwrap();
        let called = Cell::new(false);
        assert!(
            dispatch_checked(&checked, |_| {
                called.set(true);
                Ok(())
            })
            .is_err()
        );
        assert!(!called.get());
        let other = root.path().join("other-home");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("config.toml"), "new").unwrap();
        std::fs::remove_file(&home).unwrap();
        std::os::unix::fs::symlink(&other, &home).unwrap();
        assert!(old.join("config.toml").exists());
        assert!(
            dispatch_checked(&checked, |_| {
                called.set(true);
                Ok(())
            })
            .is_err()
        );
        assert!(!called.get());
    }

    #[cfg(unix)]
    #[test]
    fn nonzero_file_manager_exit_is_a_failure() {
        assert!(reveal_dispatch_result(false, run_file_manager("false", Vec::new())).is_err());
    }

    #[test]
    fn explorer_select_argument_strips_the_verbatim_drive_prefix() {
        let argument =
            explorer_select_argument(Path::new(r"\\?\C:\Users\Zoë\config.toml")).unwrap();
        assert_eq!(
            argument,
            std::ffi::OsString::from(r#"/select,"C:\Users\Zoë\config.toml""#)
        );
        assert!(explorer_select_argument(Path::new(r"\\server\share\config.toml")).is_err());
        assert!(explorer_select_argument(Path::new("C:\\bad\"name\\config.toml")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn explorer_select_argument_refuses_unpaired_utf16() {
        use std::os::windows::ffi::OsStringExt;
        let mut units: Vec<u16> = r"C:\Users\".encode_utf16().collect();
        units.push(0xd800);
        units.extend(r"\config.toml".encode_utf16());
        let path = PathBuf::from(std::ffi::OsString::from_wide(&units));
        assert!(explorer_select_argument(&path).is_err());
    }

    #[test]
    fn helper_exit_and_spawn_failures_are_reported() {
        assert!(reveal_dispatch_result(false, Ok(Some(true))).is_ok());
        assert!(reveal_dispatch_result(false, Ok(Some(false))).is_err());
        assert!(reveal_dispatch_result(false, Err("missing".into())).is_err());
        assert!(reveal_dispatch_result(true, Ok(None)).is_ok());
        assert!(reveal_dispatch_result(true, Ok(Some(false))).is_ok());
        assert!(reveal_dispatch_result(true, Err("missing".into())).is_err());
    }
}
