//! The ignore rules as they were when the review started (integrity check): the agent being
//! reviewed can write `.gitignore` files, `.git/info/exclude` and `.git/config` (`core.excludesFile`), so the
//! rules git applies *now* must not decide which new files the review lists. We keep a copy of the
//! baseline's rules in a private shadow repository and ask `git check-ignore` there.
//!
//! Depends on: `git`, `objects`, `paths`, `store`, `repo`, `error`. Called by: `baseline` (take, load),
//! `worktree` (new files hidden by later rules), vw-core-api (the watcher's ignore list).
//! Invariants:
//! - The shadow (`<session>/ignore/`) holds only ignore files: every baseline `.gitignore` at its path, the
//!   repository's `info/exclude` and the effective `core.excludesFile` as they were at baseline. It is our
//!   own repository in our data folder; nothing is written into the user's.
//! - `check-ignore` there reads patterns only (no index, no file content).

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::ChangesError;
use crate::git::{Call, Index};
use crate::objects::{Entries, read_blobs};
use crate::paths;
use crate::repo::Repo;
use crate::store::SessionDir;

/// The baseline's ignore rules for one session.
#[derive(Debug, Clone)]
pub(crate) struct IgnoreSnapshot {
    root: PathBuf,
    global: PathBuf,
    manifest: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct RuleManifest {
    ignores: Vec<(Vec<u8>, String)>,
    info: Option<String>,
    config: Option<String>,
    global: Option<String>,
}

const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RULE_BYTES: u64 = crate::diff::MAX_COMPARE_BYTES as u64;

fn read_private(session: &SessionDir, path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let root = session.path();
    let relative = path
        .strip_prefix(root)
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    vw_platform::private_read::bounded(root, relative, max)
}

fn write_private(path: &Path, bytes: &[u8], max: u64) -> Result<(), ChangesError> {
    if bytes.len() as u64 > max {
        return Err(ChangesError::io(
            "write",
            path,
            io::ErrorKind::FileTooLarge.into(),
        ));
    }
    std::fs::write(path, bytes).map_err(|e| ChangesError::io("write", path, e))
}

fn digest(session: &SessionDir, path: &Path) -> io::Result<Option<String>> {
    match read_private(session, path, MAX_RULE_BYTES) {
        Ok(bytes) => Ok(Some(hex::encode(Sha256::digest(bytes)))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn is_gitignore(path: &[u8]) -> bool {
    path == b".gitignore" || path.ends_with(b"/.gitignore")
}

impl IgnoreSnapshot {
    fn at(session: &SessionDir) -> Self {
        Self {
            root: session.path().join("ignore"),
            global: session.path().join("ignore-global"),
            manifest: session.path().join("ignore-manifest.json"),
        }
    }

    /// The stored snapshot, when there is one.
    pub(crate) fn load(session: &SessionDir) -> Option<Self> {
        let snapshot = Self::at(session);
        if !snapshot.root.join(".git").is_dir() || !snapshot.global.is_file() {
            return None;
        }
        let manifest: RuleManifest = serde_json::from_slice(
            &read_private(session, &snapshot.manifest, MAX_MANIFEST_BYTES).ok()?,
        )
        .ok()?;
        if digest(session, &snapshot.root.join(".git/info/exclude")).ok()? != manifest.info
            || digest(session, &snapshot.root.join(".git/config")).ok()? != manifest.config
            || digest(session, &snapshot.global).ok()? != manifest.global
        {
            return None;
        }
        for (path, expected) in manifest.ignores {
            let full = paths::inside_bytes(&snapshot.root, &path).ok()?;
            if digest(session, &full).ok()?.as_deref() != Some(expected.as_str()) {
                return None;
            }
        }
        Some(snapshot)
    }

    /// Records the rules of `base` (the baseline entries) and the repository's current exclude files.
    pub(crate) fn take(
        repo: &Repo,
        session: &SessionDir,
        base: &Entries,
    ) -> Result<Self, ChangesError> {
        let snapshot = Self::at(session);
        if snapshot.root.exists() {
            std::fs::remove_dir_all(&snapshot.root)
                .map_err(|e| ChangesError::io("remove", &snapshot.root, e))?;
        }
        std::fs::create_dir_all(&snapshot.root)
            .map_err(|e| ChangesError::io("create", &snapshot.root, e))?;
        let scratch = session.scratch_index();
        Call::new(&snapshot.root, Index::Ours(&scratch))
            .args(["init", "-q"])
            .run()?;
        let ignores: Vec<(&Vec<u8>, &str)> = base
            .iter()
            .filter(|(p, e)| is_gitignore(p) && e.mode.starts_with("100"))
            .map(|(p, e)| (p, e.id.as_str()))
            .collect();
        let ids: Vec<&str> = ignores.iter().map(|(_, id)| *id).collect();
        let blobs = read_blobs(repo, &session.current_index(), &ids)?;
        let mut recorded = Vec::new();
        for (path, id) in ignores {
            let bytes = blobs.get(id).ok_or_else(|| {
                ChangesError::BaselineLost(format!("ignore blob {id} is missing"))
            })?;
            let target = paths::inside_bytes(&snapshot.root, path)?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| ChangesError::io("create", parent, e))?;
            }
            write_private(&target, bytes, MAX_RULE_BYTES)?;
            recorded.push((path.clone(), hex::encode(Sha256::digest(bytes))));
        }
        if let Some(exclude) = read_exclude(repo)? {
            let info = snapshot.root.join(".git/info");
            std::fs::create_dir_all(&info).map_err(|e| ChangesError::io("create", &info, e))?;
            let path = info.join("exclude");
            write_private(&path, &exclude, MAX_RULE_BYTES)?;
        }
        let global = read_global(repo).unwrap_or_default();
        write_private(&snapshot.global, &global, MAX_RULE_BYTES)?;
        let checksum =
            |path: &Path| digest(session, path).map_err(|e| ChangesError::io("read", path, e));
        let manifest = RuleManifest {
            ignores: recorded,
            info: checksum(&snapshot.root.join(".git/info/exclude"))?,
            config: checksum(&snapshot.root.join(".git/config"))?,
            global: checksum(&snapshot.global)?,
        };
        let bytes = serde_json::to_vec(&manifest)
            .map_err(|e| ChangesError::Parse(format!("ignore manifest: {e}")))?;
        write_private(&snapshot.manifest, &bytes, MAX_MANIFEST_BYTES)?;
        Ok(snapshot)
    }

    /// Which of the folders `dirs` (repository-relative bytes, no trailing slash) the baseline's rules
    /// ignore as a whole. The folder is created (empty) in the shadow first, so git sees a directory exactly
    /// as its own walker does: asking about `dir/` as text would match `dir/*` against the folder itself,
    /// which git's walker never does (it then walks in and finds `!dir/keep.txt`).
    pub(crate) fn ignored_dirs(&self, dirs: &[Vec<u8>]) -> Result<HashSet<Vec<u8>>, ChangesError> {
        for dir in dirs {
            let full = paths::inside_bytes(&self.root, dir)?;
            std::fs::create_dir_all(&full).map_err(|e| ChangesError::io("create", &full, e))?;
        }
        self.ignored(dirs)
    }

    /// Which of the files `paths` (repository-relative bytes) the baseline's rules ignore.
    pub(crate) fn ignored(&self, paths: &[Vec<u8>]) -> Result<HashSet<Vec<u8>>, ChangesError> {
        if paths.is_empty() {
            return Ok(HashSet::new());
        }
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path);
            input.push(0);
        }
        let mut global = std::ffi::OsString::from("core.excludesFile=");
        global.push(&self.global);
        let scratch = self.root.join(".git/vw-scratch.idx");
        let out = Call::new(&self.root, Index::Ours(&scratch))
            .args([std::ffi::OsString::from("-c"), global])
            .args(["check-ignore", "--no-index", "--stdin", "-z"])
            .stdin(&input)
            .output()?;
        // Exit 1 = nothing ignored; anything above is an error.
        if out.code.is_none_or(|c| c > 1) {
            return Err(ChangesError::Git {
                command: "check-ignore".into(),
                message: crate::error::clip(&out.stderr, 400),
            });
        }
        Ok(out
            .stdout
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    }
}

/// The repository's `info/exclude` (shared by linked worktrees), when it exists.
fn read_exclude(repo: &Repo) -> Result<Option<Vec<u8>>, ChangesError> {
    let out = Call::new(&repo.root, Index::User)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .run()?;
    let text = String::from_utf8_lossy(&out).trim().to_owned();
    let path = Path::new(&text);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo.root.join(path)
    };
    Ok(crate::read_fixed::regular(&path).ok())
}

/// The effective `core.excludesFile` (repository and user config, or git's default location).
fn read_global(repo: &Repo) -> Option<Vec<u8>> {
    let configured = Call::new(&repo.root, Index::User)
        .args(["config", "--path", "--get", "core.excludesFile"])
        .run()
        .ok()
        .map(|v| String::from_utf8_lossy(&v).trim().to_owned())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let path = configured.or_else(|| {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(|x| PathBuf::from(x).join("git/ignore"))
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/git/ignore"))
            })
    })?;
    crate::read_fixed::regular(&path).ok()
}

#[cfg(all(test, unix))]
#[path = "ignoresnap_fifo_tests.rs"]
mod fifo_tests;

#[cfg(test)]
mod private_snapshot_read_tests {
    use super::*;
    use std::fs;

    struct Fixture {
        root: PathBuf,
        session: SessionDir,
        snapshot: IgnoreSnapshot,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("vw-ignore-snapshot-{name}-{}", std::process::id()));
            crate::prepare_root(&root).unwrap();
            let session = SessionDir::open(&root, "chat").unwrap();
            let snapshot = IgnoreSnapshot::at(&session);
            fs::create_dir_all(snapshot.root.join(".git/info")).unwrap();
            fs::write(&snapshot.global, b"*.tmp\n").unwrap();
            let manifest = RuleManifest {
                ignores: Vec::new(),
                info: None,
                config: None,
                global: Some(hex::encode(Sha256::digest(b"*.tmp\n"))),
            };
            fs::write(&snapshot.manifest, serde_json::to_vec(&manifest).unwrap()).unwrap();
            assert!(IgnoreSnapshot::load(&session).is_some());
            Self {
                root,
                session,
                snapshot,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn oversized_private_snapshot_manifest_is_unavailable() {
        let fixture = Fixture::new("big-manifest");
        let mut contents = fs::read(&fixture.snapshot.manifest).unwrap();
        contents.extend(std::iter::repeat_n(b' ', 16 * 1024 * 1024));
        fs::write(&fixture.snapshot.manifest, contents).unwrap();

        assert!(IgnoreSnapshot::load(&fixture.session).is_none());
    }

    #[test]
    fn oversized_private_snapshot_rule_is_unavailable_even_with_the_right_digest() {
        let fixture = Fixture::new("big-rule");
        let contents = vec![b' '; 32 * 1024 * 1024 + 1];
        fs::write(&fixture.snapshot.global, &contents).unwrap();
        let mut manifest: RuleManifest =
            serde_json::from_slice(&fs::read(&fixture.snapshot.manifest).unwrap()).unwrap();
        manifest.global = Some(hex::encode(Sha256::digest(&contents)));
        fs::write(
            &fixture.snapshot.manifest,
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();

        assert!(IgnoreSnapshot::load(&fixture.session).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn private_snapshot_refuses_linked_manifest_and_digest_sources() {
        use std::os::unix::fs::symlink;

        let fixture = Fixture::new("links");
        for (n, original) in [
            &fixture.snapshot.manifest,
            &fixture.snapshot.global,
            &fixture.snapshot.root,
        ]
        .into_iter()
        .enumerate()
        {
            let moved = fixture.root.join(format!("moved-{n}"));
            fs::rename(original, &moved).unwrap();
            symlink(&moved, original).unwrap();
            let refused = IgnoreSnapshot::load(&fixture.session).is_none();
            fs::remove_file(original).unwrap();
            fs::rename(moved, original).unwrap();
            assert!(refused, "linked snapshot entry: {}", original.display());
        }
    }
}
