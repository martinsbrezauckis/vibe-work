//! Who a path really is, without reading it: a file's id, size and modification time. A pre-chat file or
//! folder the baseline holds no bytes for (ignored, or untracked and large) is recognised by these after the
//! chat moves it, so Revert keeps the moved copy instead of deleting the person's only one.
use std::path::Path;

/// What one stat tells about a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Probe {
    /// Volume and object numbers.
    pub(crate) id: (u64, u64),
    pub(crate) size: u64,
    pub(crate) modified_ms: u64,
    pub(crate) dir: bool,
}

fn millis(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Stats `path` itself (never what a link points to). `None` when it is missing or cannot be identified.
pub(crate) fn probe(path: &Path) -> Option<Probe> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt as _;
        (meta.dev(), meta.ino())
    };
    #[cfg(windows)]
    let id = {
        let file = vw_platform::final_path::open_metadata_no_follow(path).ok()?;
        vw_platform::final_path::identity(&file)
            .ok()?
            .0
            .components()
    };
    #[cfg(not(any(unix, windows)))]
    let id = (0, 0);
    Some(Probe {
        id,
        size: meta.len(),
        modified_ms: millis(&meta),
        dir: meta.is_dir(),
    })
}

/// True when nothing exists at `path` any more (a stat that fails any other way counts as "not missing").
pub(crate) fn is_missing(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// A pre-chat entry recorded by stat alone.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Seen {
    /// Repository-relative bytes (a folder ends in `/`).
    pub(crate) path: Vec<u8>,
    pub(crate) id: (u64, u64),
    pub(crate) size: u64,
    pub(crate) modified_ms: u64,
    pub(crate) dir: bool,
}

impl Seen {
    pub(crate) fn of(path: Vec<u8>, probe: Probe) -> Self {
        Self {
            path,
            id: probe.id,
            size: probe.size,
            modified_ms: probe.modified_ms,
            dir: probe.dir,
        }
    }
}

/// Everything recorded before the chat whose old path is gone now: what a new-looking path is compared with.
#[derive(Default)]
pub(crate) struct Moved {
    dirs: std::collections::HashSet<(u64, u64)>,
    files: std::collections::HashSet<(u64, u64)>,
    timed: std::collections::HashSet<(u64, u64)>,
    cache: std::cell::RefCell<std::collections::HashMap<Vec<u8>, bool>>,
}

impl Moved {
    /// Adds a recorded entry. An id is exact, so it is added whatever its old name holds now (a re-created
    /// `node_modules` or a hard link leaves the original alive, and the moved copy is still the old data).
    /// The weaker (size, modified time) key is added only when the old name is gone.
    pub(crate) fn add(&mut self, root: &Path, entry: &Seen, has_id: bool) {
        let Ok(full) =
            crate::paths::inside_bytes(root, entry.path.strip_suffix(b"/").unwrap_or(&entry.path))
        else {
            return;
        };
        if entry.dir {
            if has_id {
                self.dirs.insert(entry.id);
            }
            return;
        }
        if has_id {
            self.files.insert(entry.id);
        }
        if is_missing(&full) {
            self.timed.insert((entry.size, entry.modified_ms));
        }
    }

    fn matches(&self, probe: &Probe) -> bool {
        if probe.dir {
            self.dirs.contains(&probe.id)
        } else {
            self.files.contains(&probe.id) || self.timed.contains(&(probe.size, probe.modified_ms))
        }
    }

    /// True when the file at `raw`, or a folder above it, is a recorded pre-chat entry under a new name.
    pub(crate) fn holds(&self, root: &Path, raw: &[u8]) -> bool {
        if self.dirs.is_empty() && self.files.is_empty() && self.timed.is_empty() {
            return false;
        }
        let one = |key: &[u8]| -> bool {
            if let Some(known) = self.cache.borrow().get(key) {
                return *known;
            }
            let trimmed = key.strip_suffix(b"/").unwrap_or(key);
            let found = crate::paths::inside_bytes(root, trimmed)
                .ok()
                .and_then(|full| probe(&full))
                .is_some_and(|p| self.matches(&p));
            self.cache.borrow_mut().insert(key.to_vec(), found);
            found
        };
        one(raw)
            || raw
                .iter()
                .enumerate()
                .any(|(i, b)| *b == b'/' && one(&raw[..=i]))
    }
}

/// True when the file at `raw` was last modified before `limit_ms` (epoch milliseconds).
pub(crate) fn written_before(root: &Path, raw: &[u8], limit_ms: u64) -> bool {
    crate::paths::inside_bytes(root, raw)
        .ok()
        .and_then(|full| probe(&full))
        .is_some_and(|p| !p.dir && p.modified_ms < limit_ms)
}
