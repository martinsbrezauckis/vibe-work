//! Finding the program of a Marketplace entry of kind `program` (an MCP server in an app the person installs
//! separately): a look at the few fixed places the catalog lists for this system, and nothing else.
//!
//! Depends on: vw-market (the entry's places), `market_view` (the answer), `vw_platform::command_resolve` (the
//! host's variables and file facts). Called by: `market` (the Marketplace view).
//! Invariants:
//! - Only files are looked at: a place is a path built from the catalog's text and, on Windows, a folder the
//!   operating system names in an environment variable. The program is never run, not even for its version. Nothing
//!   searches `PATH`, nothing starts a shell, nothing asks a local port. [`Site`] has no way to run anything.
//! - A missing file, a folder instead of a file, a file that may not run (macOS and Linux), a missing or relative
//!   base folder, or an unsupported system all mean "not found"; none of them is an error.
//! - A link to a file counts as the file. A found path is plain text for the person's window; it is never logged.

use std::collections::BTreeMap;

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
            Some((
                entry.id.clone(),
                view(entry.program.as_ref()?, target, site),
            ))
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
