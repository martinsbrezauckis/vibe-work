//! Preflights symbolic-link restoration on Windows and creates verified link entries inside anchored folders.
//!
//! Depends on: `files`, `objects`, `paths`, `worktree`, `vw_platform::fs_no_replace`.
//! Called by: `files`, `files_mutate`, `review`.

use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::atomic::Ordering;

use cap_std::fs::Dir;

#[cfg(not(unix))]
use super::CheckedRoot;
#[cfg(windows)]
use super::NEXT_TEMP;
use crate::error::ChangesError;
#[cfg(windows)]
use crate::paths;

#[cfg(all(test, windows))]
thread_local! {
    pub(crate) static LINK_CLEANUP_FAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static LINK_PROBE_DENY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(windows)]
pub(crate) fn check_links(
    baseline: &crate::Baseline,
    root: &CheckedRoot,
    files: &[&crate::FileChange],
) -> Result<(), ChangesError> {
    let links: Vec<_> = files
        .iter()
        .filter(|file| {
            file.base_mode.as_deref() == Some("120000") || file.mode.as_deref() == Some("120000")
        })
        .collect();
    if links.is_empty() {
        return Ok(());
    }
    let unknown = || {
        ChangesError::Refused("Revert could not tell whether this symbolic link points to a file or a folder. No files were changed. Check the target, then try again.".into())
    };
    if links
        .iter()
        .any(|file| file.base_mode.as_deref() != Some("120000"))
    {
        let names = links
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ChangesError::Refused(format!(
            "{names}: symbolic links cannot be reverted on Windows yet. Nothing was changed; revert the other files one at a time."
        )));
    }
    let config = crate::git::Call::new(&baseline.repo().root, crate::git::Index::User)
        .args(["config", "--bool", "--get", "core.symlinks"])
        .output()?;
    if !(config.code == Some(1) || config.ok() && config.stdout.trim_ascii() == b"true") {
        return Err(link_precondition_refused());
    }
    let ids: Vec<_> = links
        .iter()
        .filter_map(|file| file.base_id.as_deref())
        .collect();
    if ids.len() != links.len() {
        return Err(link_precondition_refused());
    }
    let blobs = crate::objects::read_blobs_bounded(
        baseline.repo(),
        &baseline.dir().current_index(),
        &ids,
        crate::MAX_COMPARE_BYTES,
    )?;
    let mut probes = Vec::new();
    for file in links {
        let bytes = blobs
            .get(
                file.base_id
                    .as_deref()
                    .ok_or_else(link_precondition_refused)?,
            )
            .ok_or_else(link_precondition_refused)?;
        let path = paths::inside_bytes(
            &root.path,
            file.raw_old_path.as_deref().unwrap_or(&file.raw_path),
        )?;
        let (target, is_dir) = link_target(&path, bytes).map_err(|_| unknown())?;
        if !probes
            .iter()
            .any(|(absolute, dir, _): &(bool, bool, PathBuf)| {
                *absolute == target.is_absolute() && *dir == is_dir
            })
        {
            probes.push((target.is_absolute(), is_dir, target));
        }
    }
    for (_, is_dir, target) in probes {
        probe_link(root, &target, is_dir)?;
    }
    Ok(())
}

#[cfg(windows)]
fn link_precondition_refused() -> ChangesError {
    ChangesError::Refused("Revert could not restore these symbolic links. No files were changed. Check that Git supports symbolic links and that this account can create them, then try again.".into())
}

#[cfg(windows)]
fn probe_link(root: &CheckedRoot, target: &Path, is_dir: bool) -> Result<(), ChangesError> {
    use vw_platform::fs_no_replace::{stat_handle, unlink_verified};

    #[cfg(test)]
    if LINK_PROBE_DENY.with(std::cell::Cell::get) {
        return Err(link_precondition_refused());
    }
    for _ in 0..1000 {
        let name = format!(
            ".vw-revert-link-probe-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        );
        let name_os = std::ffi::OsStr::new(&name);
        match create_windows_link(&root.dir, name_os, target, is_dir) {
            Ok(link) => {
                return stat_handle(&link)
                    .and_then(|stat| unlink_verified(&root.dir, Some(&link), &stat, name_os))
                    .map_err(|_| link_probe_cleanup(&name, &root.path));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) if link_cleanup_failed(&error) => {
                return Err(link_probe_cleanup(&name, &root.path));
            }
            Err(_) => return Err(link_precondition_refused()),
        }
    }
    Err(link_precondition_refused())
}

#[cfg(windows)]
fn link_cleanup_failed(error: &std::io::Error) -> bool {
    use vw_platform::fs_no_replace::LinkCleanupFailure;

    error
        .get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<LinkCleanupFailure>)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn check_links(
    _baseline: &crate::Baseline,
    _root: &CheckedRoot,
    files: &[&crate::FileChange],
) -> Result<(), ChangesError> {
    if files.iter().any(|file| {
        file.base_mode.as_deref() == Some("120000") || file.mode.as_deref() == Some("120000")
    }) {
        return Err(ChangesError::Refused(
            "Symbolic links cannot be reverted here. Nothing was changed; revert the other files one at a time.".into(),
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn make_symlink(
    dir: &Dir,
    _full: &Path,
    target: &[u8],
    name: &str,
) -> std::io::Result<Option<std::fs::File>> {
    use std::os::unix::ffi::OsStrExt;
    dir.symlink_contents(std::ffi::OsStr::from_bytes(target), name)?;
    Ok(None)
}

#[cfg(windows)]
pub(super) fn make_symlink(
    dir: &Dir,
    full: &Path,
    target: &[u8],
    name: &str,
) -> std::io::Result<Option<std::fs::File>> {
    let (path, is_dir) = link_target(full, target)?;
    create_windows_link(dir, std::ffi::OsStr::new(name), &path, is_dir).map(Some)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn make_symlink(
    _dir: &Dir,
    _full: &Path,
    _target: &[u8],
    _name: &str,
) -> std::io::Result<Option<std::fs::File>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "symbolic links unavailable",
    ))
}

#[cfg(windows)]
fn create_windows_link(
    dir: &Dir,
    name: &std::ffi::OsStr,
    target: &Path,
    is_dir: bool,
) -> std::io::Result<std::fs::File> {
    let link = vw_platform::fs_no_replace::create_link(dir, name, target, is_dir)?;
    #[cfg(test)]
    if LINK_CLEANUP_FAIL.with(std::cell::Cell::get) {
        return Err(std::io::Error::other(
            vw_platform::fs_no_replace::LinkCleanupFailure,
        ));
    }
    Ok(link)
}

#[cfg(windows)]
fn link_target(full: &Path, bytes: &[u8]) -> std::io::Result<(PathBuf, bool)> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid link target"))?;
    let target = PathBuf::from(text);
    if !target.is_absolute()
        && (target.has_root()
            || matches!(
                target.components().next(),
                Some(std::path::Component::Prefix(_))
            ))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "ambiguous link target",
        ));
    }
    let resolved = if target.is_absolute() {
        target.clone()
    } else {
        full.parent().unwrap_or(full).join(&target)
    };
    let metadata = std::fs::metadata(resolved)?;
    if metadata.is_dir() {
        Ok((target, true))
    } else if metadata.is_file() {
        Ok((target, false))
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unknown link target type",
        ))
    }
}

#[cfg(windows)]
pub(super) fn link_write_cleanup(
    name: &str,
    folder: &Path,
    _error: std::io::Error,
) -> ChangesError {
    ChangesError::Refused(format!(
        "Revert stopped: Vibe Work could not remove its own temporary file {name} in {}. Some files may already have been changed. Delete that file, then open Changes again to see what remains.",
        folder.display()
    ))
}

#[cfg(windows)]
fn link_probe_cleanup(name: &str, folder: &Path) -> ChangesError {
    ChangesError::Refused(format!(
        "Revert did not start: Vibe Work could not remove its own temporary file {name} in {}. No other files were changed. Delete that file, then try Revert again.",
        folder.display()
    ))
}

#[cfg(windows)]
pub(super) fn link_create_error(tmp: &str, full: &Path, error: std::io::Error) -> ChangesError {
    if link_cleanup_failed(&error) {
        return link_write_cleanup(tmp, full.parent().unwrap_or(full), error);
    }
    ChangesError::io("create", full, error)
}

#[cfg(not(windows))]
pub(super) fn link_create_error(_tmp: &str, full: &Path, error: std::io::Error) -> ChangesError {
    ChangesError::io("create", full, error)
}

#[cfg(not(windows))]
pub(super) fn link_write_cleanup(
    _name: &str,
    folder: &Path,
    error: std::io::Error,
) -> ChangesError {
    ChangesError::io("clean up", folder, error)
}

pub(super) fn place_created_link(
    dir: &Dir,
    link: &std::fs::File,
    temporary: &str,
    leaf: &std::ffi::OsStr,
    full: &Path,
    relative: &[u8],
) -> Result<(), ChangesError> {
    use vw_platform::fs_no_replace::{place_verified, stat_handle, unlink_verified};

    let folder = full.parent().unwrap_or(full);
    let name = std::ffi::OsStr::new(temporary);
    let stat = stat_handle(link).map_err(|error| link_write_cleanup(temporary, folder, error))?;
    place_verified(dir, Some(link), &stat, name, leaf).map_err(|error| {
        if unlink_verified(dir, Some(link), &stat, name).is_err() {
            return link_write_cleanup(temporary, folder, error);
        }
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            ChangesError::Stale {
                path: crate::paths::display(relative),
            }
        } else {
            ChangesError::io("replace", full, error)
        }
    })
}

/// Returns `true` when the fixture link was created, or prints a visible `NOT RUN` skip on Windows
/// `ERROR_PRIVILEGE_NOT_HELD` (1314) unless `VW_REQUIRE_WINDOWS_SYMLINKS=1` enforces privilege.
#[cfg(all(test, windows))]
pub(crate) fn test_link_created(result: std::io::Result<()>, test: &str) -> bool {
    let mut stderr = std::io::stderr().lock();
    link_created_for_gate(
        result,
        test,
        std::env::var("VW_REQUIRE_WINDOWS_SYMLINKS").is_ok_and(|value| value == "1"),
        &mut stderr,
    )
}

/// Reports `true` when `error` is an `ERROR_PRIVILEGE_NOT_HELD` (1314) link-creation failure and emits
/// a visible `NOT RUN` skip (unless `VW_REQUIRE_WINDOWS_SYMLINKS=1`).
#[cfg(all(test, windows))]
pub(crate) fn link_privilege_missing(error: &ChangesError, test: &str) -> bool {
    if let ChangesError::Io { source, .. } = error
        && source.raw_os_error() == Some(1314)
    {
        return !test_link_created(Err(std::io::Error::from_raw_os_error(1314)), test);
    }
    false
}

#[cfg(test)]
fn link_created_for_gate(
    result: std::io::Result<()>,
    test: &str,
    required: bool,
    out: &mut dyn std::io::Write,
) -> bool {
    match result {
        Ok(()) => true,
        Err(error) if error.raw_os_error() == Some(1314) => {
            let line = format!(
                "NOT RUN: {test}: Windows link privilege is missing (ERROR_PRIVILEGE_NOT_HELD, 1314) (not a pass)\n"
            );
            out.write_all(line.as_bytes()).unwrap();
            assert!(
                !required,
                "{test}: Windows link privilege is required; enable Developer Mode or run with link privilege"
            );
            false
        }
        Err(error) => panic!("{test}: link fixture failed: {error}"),
    }
}

#[cfg(test)]
mod link_preflight_tests {
    use super::link_created_for_gate;

    #[test]
    fn missing_link_privilege_reports_not_run_and_fails_when_required() {
        let mut out = Vec::new();
        assert!(!link_created_for_gate(
            Err(std::io::Error::from_raw_os_error(1314)),
            "synthetic link case",
            false,
            &mut out,
        ));
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("NOT RUN: synthetic link case:") && text.contains("(not a pass)"),
            "{text}"
        );
        let required = std::panic::catch_unwind(|| {
            let mut out = Vec::new();
            link_created_for_gate(
                Err(std::io::Error::from_raw_os_error(1314)),
                "synthetic required case",
                true,
                &mut out,
            )
        });
        assert!(required.is_err());
    }

    #[test]
    #[should_panic(expected = "link fixture failed")]
    fn non_privilege_link_errors_fail() {
        let mut out = Vec::new();
        link_created_for_gate(
            Err(std::io::Error::from_raw_os_error(5)),
            "synthetic other error",
            false,
            &mut out,
        );
    }
}
