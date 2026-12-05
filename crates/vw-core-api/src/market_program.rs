//! Finding the program of a Marketplace entry of kind `program` (an MCP server in an app the person installs
//! separately): look in the catalogued places, then in protected host PATH directories for ShellX Cut on Unix.
//!
//! Depends on: vw-market (the entry's places), `market_view` (the answer), `vw_platform::command_resolve` (the
//! host's variables and file facts). Called by: `market` (the Marketplace view).
//! Invariants:
//! - Only files are looked at: a place is a path built from the catalog's text and, on Windows, a folder the
//!   operating system names in an environment variable. Only ShellX Cut checks the Unix host's `PATH`, after the
//!   catalogued places, and only considers a link-free path protected from ordinary user writes. The finder starts
//!   no program or shell and asks no local port. It does not authenticate publishers.
//! - A missing file, a folder instead of a file, a file that may not run (macOS and Linux), a missing or relative
//!   base folder, or an unsupported system all mean "not found"; none of them is an error.
//! - A link to a file counts as the file. A found path is plain text for the person's window; it is never logged.

use std::collections::BTreeMap;
use std::path::{Component, Path};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use vw_market::{Catalog, Kind, PlaceBase, ProgramPlace, ProgramSpec};
use vw_platform::command_resolve::{EntryKind, HostProbe, Probe};

use crate::market_view::{ProgramFind, ProgramView};

/// What the finder may ask the computer: an environment variable and what a path is. Deliberately no way to run
/// a program, so a test double (and the host) cannot start anything from here.
pub(crate) trait Site {
    /// An environment variable (a Windows base folder).
    fn var(&self, name: &str) -> Option<String>;
    /// What `path` is (links followed), or `None` when it does not exist.
    fn kind(&self, path: &str) -> Option<EntryKind>;
    /// True when the file may be run (the execute bit on macOS and Linux).
    fn is_executable(&self, path: &str) -> bool;
    /// Whether the file and every directory controlling its path resist ordinary writes by the desktop user.
    fn protected_program(&self, path: &str) -> bool;
}

/// This computer. Reuses the command resolver's host facts; its login-shell probe is never reached from here.
pub(crate) struct HostSite;

impl Site for HostSite {
    fn var(&self, name: &str) -> Option<String> {
        HostProbe.var(name)
    }

    fn kind(&self, path: &str) -> Option<EntryKind> {
        HostProbe.kind(path)
    }

    fn is_executable(&self, path: &str) -> bool {
        HostProbe.is_executable(path)
    }

    fn protected_program(&self, path: &str) -> bool {
        #[cfg(unix)]
        {
            protected_unix_path(Path::new(path))
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            false
        }
    }
}

/// The view of every `program` entry of `catalog` for `target` (the platform key of this build).
pub(crate) fn views(
    catalog: &Catalog,
    target: Option<&str>,
    site: &dyn Site,
) -> BTreeMap<String, ProgramView> {
    catalog
        .entries
        .iter()
        .filter(|entry| entry.kind == Kind::Program)
        .filter_map(|entry| {
            let spec = entry.program.as_ref()?;
            let mut view = view(spec, target, site);
            if entry.id == "shellx-cut"
                && view.find == ProgramFind::Missing
                && target.is_some_and(|target| matches!(target, "darwin-arm64" | "linux-x64"))
                && let Some(path) = cut_on_path(site)
            {
                view.find = ProgramFind::Found;
                view.path = Some(path);
            }
            Some((entry.id.clone(), view))
        })
        .collect()
}

/// One entry's state on `target`: unsupported or without places -> `off`; else the first place with a program file.
pub(crate) fn view(spec: &ProgramSpec, target: Option<&str>, site: &dyn Site) -> ProgramView {
    let off = ProgramView {
        supported: false,
        find: ProgramFind::Off,
        path: None,
    };
    let Some(target) = target.filter(|t| spec.targets.iter().any(|x| x.as_str() == *t)) else {
        return off;
    };
    let places = spec.places.get(target).map_or(&[][..], Vec::as_slice);
    if places.is_empty() {
        return ProgramView {
            supported: true,
            ..off
        };
    }
    let windows = target.starts_with("win-");
    let found = places
        .iter()
        .filter_map(|place| full_path(place, windows, site))
        .find(|path| is_program(path, windows, site));
    ProgramView {
        supported: true,
        find: if found.is_some() {
            ProgramFind::Found
        } else {
            ProgramFind::Missing
        },
        path: found,
    }
}

/// Look at absolute host PATH entries only. Never accept the working directory or a relative component.
fn cut_on_path(site: &dyn Site) -> Option<String> {
    let path = site.var("PATH")?;
    path.split(':')
        .filter(|dir| {
            dir.starts_with('/')
                && !dir.chars().any(char::is_control)
                && Path::new(dir)
                    .components()
                    .all(|component| component != Component::ParentDir)
        })
        .map(|dir| format!("{}/cutd", dir.trim_end_matches('/')))
        .find(|path| is_program(path, false, site) && site.protected_program(path))
}

#[cfg(unix)]
fn protected_unix_path(path: &Path) -> bool {
    use rustix::fs::{Access, access};
    use rustix::io::Errno;

    path.ancestors().all(|part| {
        // Check each component so the selected path cannot depend on an intermediate symlink.
        // access() also checks ACLs that can grant the desktop user write access.
        std::fs::symlink_metadata(part).is_ok_and(|metadata| {
            !metadata.is_symlink()
                && metadata.uid() == 0
                && metadata.mode() & 0o022 == 0
                && matches!(
                    access(part, Access::WRITE_OK),
                    Err(Errno::ACCESS | Errno::ROFS)
                )
        })
    })
}

/// The full path of `place`, or `None` when its base folder is missing or not a full local path.
fn full_path(place: &ProgramPlace, windows: bool, site: &dyn Site) -> Option<String> {
    match place.base {
        PlaceBase::Absolute => (!windows).then(|| place.path.clone()),
        PlaceBase::LocalAppData | PlaceBase::ProgramFiles if windows => {
            let name = if place.base == PlaceBase::LocalAppData {
                "LOCALAPPDATA"
            } else {
                "PROGRAMFILES"
            };
            let base = site.var(name)?;
            let base = base.trim().trim_end_matches(['\\', '/']);
            windows_local(base).then(|| format!("{base}\\{}", place.path.replace('/', "\\")))
        }
        PlaceBase::LocalAppData | PlaceBase::ProgramFiles => None,
    }
}

/// A drive-letter path (`C:\Users\...`): not relative, not a network path.
fn windows_local(base: &str) -> bool {
    let bytes = base.as_bytes();
    bytes.len() > 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
        && !base.chars().any(char::is_control)
}

/// A file (links followed) that may be run; on Windows every file may.
fn is_program(path: &str, windows: bool, site: &dyn Site) -> bool {
    site.kind(path) == Some(EntryKind::File) && (windows || site.is_executable(path))
}

#[cfg(test)]
#[path = "market_program_tests.rs"]
mod tests;
