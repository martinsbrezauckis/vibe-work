//! The ignored paths present when a review starts. Missing or damaged records never authorize deletion.
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::git::{Call, Index};
use crate::parse::fnv_hex;
use crate::repo::Repo;
use crate::store::SessionDir;

const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_PATHS: usize = 200_000;
const MAX_HASHES: usize = 1_000;
const MAX_HASH_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct IgnoredStart {
    paths: Vec<Vec<u8>>,
    blobs: Vec<String>,
    /// Ignored folders, and files too big or too many to hash, recorded by stat alone.
    #[serde(default)]
    seen: Vec<crate::origin::Seen>,
    #[serde(skip)]
    folded: Vec<Vec<u8>>,
}

// Seam for tests: runs after git listed the ignored paths and before each is looked at (a busy folder).
#[cfg(test)]
type Hook = std::cell::RefCell<Option<Box<dyn Fn(&Path)>>>;
#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_LISTING: Hook = const { std::cell::RefCell::new(None) };
}

pub(crate) enum Record {
    Present(IgnoredStart),
    Older,
    Unavailable,
}

impl IgnoredStart {
    fn capture(repo: &Repo, index: &Path) -> Option<Self> {
        let output = Call::new(&repo.root, Index::Ours(index))
            .args([
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "-z",
                "--",
            ])
            .args([repo.scope_pathspec()])
            .max_output(MAX_BYTES + 1)
            .output()
            .ok()?;
        if !output.ok() || !output.stderr.is_empty() || output.stdout.len() > MAX_BYTES {
            return None;
        }
        let mut paths: Vec<Vec<u8>> = output
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect();
        if paths.len() > MAX_PATHS {
            return None;
        }
        #[cfg(test)]
        AFTER_LISTING.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook(&repo.root);
            }
        });
        let mut blobs = Vec::new();
        let mut seen = Vec::new();
        let mut hashed = 0;
        let mut vanished = 0_usize;
        for path in &paths {
            let full =
                crate::paths::inside_bytes(&repo.root, path.strip_suffix(b"/").unwrap_or(path))
                    .ok()?;
            if crate::paths::has_symlinked_parent(&repo.root, &full) {
                return None;
            }
            // Gone between the listing and now (a busy build folder): nothing to record for it.
            let Some(probe) = crate::origin::probe(&full) else {
                if crate::origin::is_missing(&full) {
                    vanished += 1;
                    continue;
                }
                return None;
            };
            if probe.dir || hashed >= MAX_HASHES || probe.size > MAX_HASH_BYTES {
                seen.push(crate::origin::Seen::of(path.clone(), probe));
                continue;
            }
            if std::fs::symlink_metadata(&full).ok()?.is_file() {
                hashed += 1;
                #[cfg(test)]
                crate::read_fixed::after_check(&full);
                let bytes = crate::read_fixed::variable(&full, Some(MAX_HASH_BYTES)).ok()?;
                let id = Call::new(&repo.root, Index::Ours(index))
                    .args(["hash-object", "--no-filters", "--stdin"])
                    .stdin(&bytes)
                    .run()
                    .ok()?;
                blobs.push(String::from_utf8(id).ok()?.trim().to_owned());
            }
        }
        if vanished > 0 {
            tracing::info!(
                vanished,
                "changes: ignored paths vanished while the start was recorded"
            );
        }
        paths.sort();
        Some(Self {
            paths,
            blobs,
            seen,
            folded: Vec::new(),
        })
    }

    pub(crate) fn contains(&self, path: &[u8], insensitive: bool) -> bool {
        let folded;
        let (paths, path) = if insensitive {
            folded = String::from_utf8_lossy(path).to_lowercase().into_bytes();
            (&self.folded, folded.as_slice())
        } else {
            (&self.paths, path)
        };
        let has = |key: &[u8]| {
            paths
                .binary_search_by(|entry| entry.as_slice().cmp(key))
                .is_ok()
        };
        has(path)
            || path
                .iter()
                .enumerate()
                .any(|(i, b)| *b == b'/' && has(&path[..=i]))
    }

    /// What was here before the chat, by stat, whose old path no longer exists.
    pub(crate) fn moved(&self, root: &Path, moved: &mut crate::origin::Moved) {
        for entry in &self.seen {
            moved.add(root, entry, true);
        }
    }

    pub(crate) fn blob_matches(&self, blob: Option<&str>) -> bool {
        blob.is_some_and(|id| self.blobs.iter().any(|known| known == id))
    }
}

/// Git's current rules and real index, checked before every review or action.
pub(crate) fn ignored_now(
    repo: &Repo,
    paths: &[&[u8]],
) -> Result<std::collections::HashSet<Vec<u8>>, crate::ChangesError> {
    if paths.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path);
        input.push(0);
    }
    let out = Call::new(&repo.root, Index::User)
        .args(["check-ignore", "--stdin", "-z"])
        .stdin(&input)
        .output()?;
    if out.code.is_none_or(|code| code > 1) || !out.stderr.is_empty() {
        return Err(crate::ChangesError::Git {
            command: "check-ignore".into(),
            message: out.stderr,
        });
    }
    Ok(out
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

/// Paths currently tracked by the person's index, which Revert never changes.
pub(crate) fn tracked_now(
    repo: &Repo,
) -> Result<std::collections::HashSet<Vec<u8>>, crate::ChangesError> {
    let out = Call::new(&repo.root, Index::User)
        .args(["ls-files", "--cached", "-z", "--"])
        .args([repo.scope_pathspec()])
        .output()?;
    if !out.ok() || !out.stderr.is_empty() {
        return Err(crate::ChangesError::Git {
            command: "ls-files".into(),
            message: out.stderr,
        });
    }
    Ok(out
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

pub(crate) fn take(repo: &Repo, dir: &SessionDir, index: &Path) -> Result<(), crate::ChangesError> {
    let path = dir.path().join("ignored-at-start.z");
    let bytes = match IgnoredStart::capture(repo, index).and_then(|v| serde_json::to_vec(&v).ok()) {
        Some(payload) => {
            let mut out = fnv_hex(&[&payload]).into_bytes();
            out.push(b'\n');
            out.extend(payload);
            out
        }
        None => b"unavailable\n".to_vec(),
    };
    std::fs::write(&path, bytes).map_err(|e| crate::ChangesError::io("write", &path, e))
}

pub(crate) fn load(dir: &SessionDir) -> Record {
    let path = dir.path().join("ignored-at-start.z");
    let metadata = match std::fs::metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Record::Older,
        Err(_) => return Record::Unavailable,
    };
    if metadata.len() > 64 * 1024 * 1024 {
        return Record::Unavailable;
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Record::Older,
        Err(_) => return Record::Unavailable,
    };
    if bytes.len() > 64 * 1024 * 1024 {
        return Record::Unavailable;
    }
    let Some(split) = bytes.iter().position(|b| *b == b'\n') else {
        return Record::Unavailable;
    };
    let (checksum, payload) = (&bytes[..split], &bytes[split + 1..]);
    if checksum != fnv_hex(&[payload]).as_bytes() {
        return Record::Unavailable;
    }
    match serde_json::from_slice::<IgnoredStart>(payload) {
        Ok(mut record)
            if record.paths.len() <= MAX_PATHS
                && record.paths.iter().map(|p| p.len() + 1).sum::<usize>() <= MAX_BYTES =>
        {
            record.paths.sort();
            record.folded = record
                .paths
                .iter()
                .map(|p| String::from_utf8_lossy(p).to_lowercase().into_bytes())
                .collect();
            record.folded.sort();
            Record::Present(record)
        }
        _ => Record::Unavailable,
    }
}

#[cfg(test)]
mod vanished_tests {
    use super::{AFTER_LISTING, Record};
    use crate::{Baseline, SessionDir};

    #[test]
    fn a_path_that_vanishes_while_the_start_is_recorded_is_skipped() {
        let root = std::env::temp_dir().join(format!("vw-vanish-{}", std::process::id()));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q"][..],
            &["config", "user.name", "Example"],
            &["config", "user.email", "example@example.test"],
        ] {
            assert!(
                vw_platform::process_command::hidden("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        std::fs::write(repo.join("a.log"), "a").unwrap();
        std::fs::write(repo.join("b.log"), "b").unwrap();
        for args in [&["add", ".gitignore"][..], &["commit", "-qm", "Start"]] {
            assert!(
                vw_platform::process_command::hidden("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let data = root.join("data");
        crate::prepare_root(&data).unwrap();
        AFTER_LISTING.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|root| {
                let _ = std::fs::remove_file(root.join("a.log"));
            }));
        });
        let dir = SessionDir::open(&data, "s").unwrap();
        let baseline = Baseline::take(crate::discover(&repo).unwrap().unwrap(), dir).unwrap();
        AFTER_LISTING.with(|hook| *hook.borrow_mut() = None);
        let record = super::load(baseline.dir());
        let present = matches!(&record, Record::Present(start) if start.contains(b"b.log", false));
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            present,
            "one vanished path must not make the record unavailable"
        );
    }
}
