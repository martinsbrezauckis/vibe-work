//! The everyday spelling of a path: on Windows `std::fs::canonicalize` answers the verbatim form
//! `\\?\C:\x`, which no user types, the File tab showed as is (Windows 11, `vw_files_core`) and the chat's path rules
//! refuse as a device path when an agent repeats it. Every path a person or an agent reads goes through
//! [`plain_path`] (or [`canonical_plain`]); containment checks keep comparing their own normalized keys and are not
//! affected. (Measured on Windows 11: a verbatim working folder given to `Command::current_dir` is NOT a problem, Windows
//! hands the child the plain form; so this is about what is shown.)
//!
//! Depends on: `dunce` (pure string rules, no I/O; already in the lockfile through Tauri). Called by:
//! vw-core-api (`files` display, the agent tools' working folders), tests.
//! Invariants:
//! - The prefix is dropped only when the plain form names the same file (`dunce`'s rules: a drive path, under
//!   the legacy length limit, no reserved device name such as `CON` or `COM1`, no name ending in a dot or space);
//!   otherwise the path comes back unchanged, verbatim prefix included.
//! - Network forms (`\\?\UNC\server\share`) stay as they are.
//! - Elsewhere than Windows both functions are the identity / `std::fs::canonicalize`.

use std::path::{Path, PathBuf};

#[cfg(any(windows, test))]
fn windows_separator_units(units: &[u16]) -> Vec<u16> {
    units
        .iter()
        .map(|unit| {
            if *unit == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                *unit
            }
        })
        .collect()
}

/// Treat forward slashes as Windows separators before parsing a path. This keeps the original
/// case, verbatim prefix, and non-UTF-8 code units intact. On other systems it is the identity.
#[must_use]
pub fn path_with_windows_separators(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        PathBuf::from(std::ffi::OsString::from_wide(&windows_separator_units(
            &units,
        )))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[cfg(test)]
mod separator_tests {
    use super::windows_separator_units;

    #[test]
    fn windows_separator_units_keep_verbatim_unc_case_and_utf16() {
        for (input, expected) in [
            (r"\\?\C:/Work/Mixed/Path", r"\\?\C:\Work\Mixed\Path"),
            (
                r"\\?\UNC/Server/Share/Folder",
                r"\\?\UNC\Server\Share\Folder",
            ),
            (r"C:/Work\Mixed/Path", r"C:\Work\Mixed\Path"),
        ] {
            let actual = windows_separator_units(&input.encode_utf16().collect::<Vec<_>>());
            assert_eq!(String::from_utf16(&actual).unwrap(), expected);
        }
        let units = [u16::from(b'C'), u16::from(b':'), u16::from(b'/'), 0xD800];
        assert_eq!(
            windows_separator_units(&units),
            [u16::from(b'C'), u16::from(b':'), u16::from(b'\\'), 0xD800]
        );
    }

    #[cfg(windows)]
    #[test]
    fn path_with_windows_separators_keeps_verbatim_path_identity() {
        use std::path::Path;

        assert_eq!(
            super::path_with_windows_separators(Path::new(r"\\?\C:/Work/Mixed/Path")),
            Path::new(r"\\?\C:\Work\Mixed\Path")
        );
    }
}

/// `path` without the Windows verbatim prefix when that names the same file; otherwise `path` unchanged.
/// No filesystem access.
#[must_use]
pub fn plain_path(path: &Path) -> PathBuf {
    dunce::simplified(path).to_path_buf()
}

/// `std::fs::canonicalize`, then [`plain_path`].
///
/// # Errors
/// The filesystem error of `canonicalize` (missing path, no access).
pub fn canonical_plain(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize().map(|p| plain_path(&p))
}

/// How folder names compare on a file system family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderFold {
    /// Windows: case-insensitive names, `/` and `\` both separators, `\\?\` verbatim prefixes.
    Windows,
    /// macOS: case-insensitive by default (APFS, HFS+); `\` is an ordinary name character there.
    Mac,
    /// Linux and other Unix: byte-exact.
    Exact,
}

impl FolderFold {
    /// The rule of the platform this was built for.
    #[must_use]
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Exact
        }
    }
}

/// Windows path text in one spelling: `/` as `\`, the verbatim prefix dropped (`\\?\C:\x` -> `c:\x`,
/// `\\?\UNC\s\x` -> `\\s\x`), lower case. Pure string logic, so it is tested on every platform. The one Windows
/// path-key rule of the repository (used by Changes and project folders).
#[must_use]
pub fn windows_key(text: &str) -> String {
    let text = text.replace('/', "\\").to_lowercase();
    if let Some(rest) = text.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text
    }
}

/// The form in which two spellings of one folder compare equal under `fold` (`C:\Dev\app`,
/// `c:/dev/app/` and `\\?\C:\Dev\app` are one folder on Windows; `/Users/me/App` and `/Users/me/app` on a default
/// macOS volume). Trailing separators are dropped (a root such as `/` or `C:\` keeps its own). Only for comparing:
/// what is shown keeps the spelling it came with. A case-sensitive macOS volume (rare, opt-in) would see two
/// folders that differ only in case as one; the cost is that they share one project group.
#[must_use]
pub fn folder_key_for(text: &str, fold: FolderFold) -> String {
    let trimmed = |t: &str, seps: &[char]| -> String {
        let cut = t.trim_end_matches(seps);
        if cut.is_empty() || cut.ends_with(':') {
            t.to_owned()
        } else {
            cut.to_owned()
        }
    };
    match fold {
        FolderFold::Windows => trimmed(&windows_key(text), &['\\']),
        FolderFold::Mac => trimmed(text, &['/']).to_lowercase(),
        FolderFold::Exact => trimmed(text, &['/']),
    }
}

/// [`folder_key_for`] with this platform's rule.
#[must_use]
pub fn folder_key(text: &str) -> String {
    folder_key_for(text, FolderFold::current())
}

#[cfg(test)]
mod key_tests {
    use super::{FolderFold, folder_key_for, windows_key};

    #[test]
    fn windows_key_folds_verbatim_unc_marker_case() {
        let ordinary = r"\\server\share\folder";
        for spelling in [
            ordinary,
            r"\\?\UNC\Server\Share\Folder",
            r"\\?\unc\SERVER\SHARE\FOLDER",
            r"//?/uNc/Server/Share/Folder",
        ] {
            assert_eq!(windows_key(spelling), ordinary, "{spelling}");
        }
    }

    #[test]
    fn folder_keys_keep_drive_roots_and_platform_specific_folding() {
        for spelling in [
            r"C:\Work\Folder",
            r"\\?\c:\Work\Folder",
            "//?/C:/Work/Folder/",
        ] {
            assert_eq!(
                folder_key_for(spelling, FolderFold::Windows),
                r"c:\work\folder"
            );
        }
        assert_eq!(folder_key_for("//?/C:/", FolderFold::Windows), "c:\\");
        assert_eq!(folder_key_for("", FolderFold::Windows), "");
        assert_eq!(
            folder_key_for("/Users/Me/App/", FolderFold::Mac),
            "/users/me/app"
        );
        assert_eq!(
            folder_key_for("/Users/Me/App/", FolderFold::Exact),
            "/Users/Me/App"
        );
    }
}
