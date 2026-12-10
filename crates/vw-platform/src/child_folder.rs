//! Whether a path names a plain folder that sits directly inside a known root, reached without a link.
//!
//! A path read back from a file (a wipe list, a record) is only a claim: before anything is removed it must be shown
//! to be the kind of folder the app itself made there. The check is the shared part of that proof: the name is
//! acceptable to the caller, the folder's parent is the root exactly as the root is spelled (so no `..`, no other
//! spelling and no link folder stands between them), the folder itself is not a link (a symbolic link, or on Windows any
//! reparse point), and it really resolves to a child of the root. What the name looks like is the caller's rule.
//!
//! Depends on: `link_entry`. Called by: the preview wipe list and the empty-folder cleanup of deleted chat copies
//! (vw-core-api). Invariants: nothing is changed; an entry that cannot be judged is never accepted. A definite
//! refusal (a link, a reparse point, a path outside the root, a wrong name) is [`Child::Refused`]: the caller may drop
//! the record. A lookup that failed (permissions, a busy disk) says nothing about the entry: [`Child::Unreadable`], so
//! a caller that keeps a record for a later retry keeps it.

use std::path::Path;

use crate::link_entry::is_link;

/// What a path from a record is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Child {
    /// Nothing is there any more.
    Gone,
    /// A plain folder directly inside the root, with an acceptable name.
    Plain,
    /// Definitely not such a folder (a link, a reparse point, a path outside the root, a wrong name, a file), and why.
    Refused(&'static str),
    /// A lookup failed for a reason other than the path being absent (access denied, a busy disk), and why: the entry
    /// was not judged and is not refused. It is never accepted either, so nothing is removed on this call.
    Unreadable(&'static str),
}

/// Judges `entry` against `root`; `name_ok` says which names the caller accepts for the folder.
///
/// Every component of the root path must be a plain folder: a junction (a reparse point; on Windows not always a
/// symbolic link) at any ancestor would send an in-root path somewhere else while both sides of the comparison below
/// resolve through it, so every entry is refused then.
///
/// What the words of the path alone settle (no usable name, a name the caller does not accept, not directly inside
/// `root`) is a refusal before any lookup: a failing lookup ([`Child::Unreadable`]) is only reported for an entry that
/// could be one.
#[must_use]
pub fn judge(root: &Path, entry: &Path, name_ok: impl Fn(&str) -> bool) -> Child {
    judge_with(root, entry, name_ok, |path: &Path| {
        std::fs::symlink_metadata(path)
    })
}

/// [`judge`] with the metadata lookup it makes on the root, its ancestors and the entry replaceable: a seam for tests
/// that need a lookup to fail for a reason other than the path being absent.
#[must_use]
pub fn judge_with(
    root: &Path,
    entry: &Path,
    name_ok: impl Fn(&str) -> bool,
    inspect: impl Fn(&Path) -> std::io::Result<std::fs::Metadata>,
) -> Child {
    let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
        return Child::Refused("has no usable name");
    };
    if !name_ok(name) {
        return Child::Refused("is not named like a folder the app makes there");
    }
    if !entry.parent().is_some_and(|parent| same_path(parent, root)) {
        return Child::Refused("is not directly inside the expected folder");
    }
    for folder in root.ancestors() {
        if folder.as_os_str().is_empty() {
            continue;
        }
        match inspect(folder) {
            Ok(meta) if is_link(&meta) => {
                return Child::Refused(
                    "the folder it should be in, or the folder holding that, is a link",
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Child::Gone,
            Err(_) => return Child::Unreadable("the folder it should be in cannot be inspected"),
        }
    }
    let meta = match inspect(entry) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Child::Gone,
        Err(_) => return Child::Unreadable("cannot be inspected"),
    };
    if is_link(&meta) {
        return Child::Refused("is a link");
    }
    if !meta.is_dir() {
        return Child::Refused("is not a folder");
    }
    let (real_root, real) = match (root.canonicalize(), entry.canonicalize()) {
        (Ok(real_root), Ok(real)) => (real_root, real),
        (Err(error), _) | (_, Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Child::Gone;
        }
        _ => return Child::Unreadable("cannot be resolved"),
    };
    if real.parent() != Some(real_root.as_path()) {
        return Child::Refused("does not resolve to a folder directly inside the expected folder");
    }
    Child::Plain
}

/// The same path spelling, component by component (without regard to case on Windows).
fn same_path(a: &Path, b: &Path) -> bool {
    let mut left = a.components();
    let mut right = b.components();
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                let same = if cfg!(windows) {
                    x.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&y.as_os_str().to_string_lossy())
                } else {
                    x == y
                };
                if !same {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

#[cfg(test)]
#[path = "child_folder_tests.rs"]
mod tests;
