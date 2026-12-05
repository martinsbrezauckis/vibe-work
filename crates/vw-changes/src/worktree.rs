//! Reading the working tree into index entries without letting git read it: we
//! list paths with `git ls-files` (names and `.gitignore` only), read files in Rust (a symlink's target, never
//! through it), and store their bytes with `git hash-object --no-filters`. No repository filter,
//! fsmonitor or hook runs.
//!
//! Depends on: `objects`, `statcache`, `git`, `paths`, `repo`, `error`. Called by: `baseline`, `diff`.
//! Invariants:
//! - Untracked files over [`LARGE_UNTRACKED`] are not stored (reported instead); more than
//!   [`MAX_UNTRACKED`] untracked files switch the review to tracked files only, with a note; the
//!   repository's `status.showUntrackedFiles=no` means tracked files only.
//! - Paths are git's bytes throughout (`-z` lists, byte-keyed entries); a name that cannot be read here is
//!   reported in the notes, never silently left out (integrity check). Paths under a symlinked
//!   folder are not read (git does not track through them either; the symlink itself is listed).
//! - On a case-insensitive file system a name must exist exactly as listed (`ExactNames`), so a case-only
//!   rename shows as a rename.
//! - Submodules (gitlinks) keep their baseline entry: they are reviewed in their own repository.
//! - A refresh ([`Compare::AsGit`]) counts a file unchanged when git would (line endings it converts,
//!   `eol`); the cache then holds the baseline's id for it until the file changes.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::ChangesError;
use crate::git::{Call, Index};
use crate::ignoresnap::IgnoreSnapshot;
use crate::objects::{Entries, Entry, hash_bytes, hash_files};
use crate::paths;
use crate::repo::Repo;
use crate::statcache::{Stat, StatCache};

/// Untracked files bigger than this are not stored in the repository (bytes).
pub const LARGE_UNTRACKED: u64 = 20 * 1024 * 1024;
/// More untracked files than this and the review covers tracked files only.
pub const MAX_UNTRACKED: usize = 20_000;

/// An untracked file left out for its size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LargeFile {
    /// Repository-relative path.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Modification time (ms since the epoch, 0 when unknown).
    pub modified_ms: u64,
    /// The name as git's bytes (`path` is its shown form).
    #[serde(default)]
    pub raw: Vec<u8>,
    /// Volume and object numbers when the file was recorded (absent in older records).
    #[serde(default)]
    pub id: Option<(u64, u64)>,
}

/// The working tree as index entries.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    /// Set while taking the baseline when there were too many untracked files to review them.
    pub(crate) tracked_only: bool,
    pub(crate) entries: Entries,
    /// Working-tree SHA-256 digests keyed by raw repository-relative path.
    pub(crate) digests: std::collections::HashMap<Vec<u8>, String>,
    pub(crate) large: Vec<LargeFile>,
    pub(crate) notes: Vec<String>,
    /// The saved ignore rules could not be checked, so new-looking paths are not safe to delete.
    pub(crate) unsafe_new: bool,
}

fn in_scope(repo: &Repo, path: &[u8]) -> bool {
    let scope = repo.scope.as_bytes();
    scope.is_empty()
        || path == scope
        || path
            .strip_prefix(scope)
            .is_some_and(|rest| rest.first() == Some(&b'/'))
}

fn nul_list(out: &[u8]) -> Vec<Vec<u8>> {
    out.split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

/// Untracked, not ignored files in the scope, as git's bytes (names only: `ls-files` reads no file
/// content). Folders git reports (`sub/`, a nested repository) are left out.
fn untracked(repo: &Repo, index: &Path) -> Result<Vec<Vec<u8>>, ChangesError> {
    let out = Call::new(&repo.root, Index::Ours(index))
        .args(["ls-files", "--others", "--exclude-standard", "-z", "--"])
        .args([repo.scope_pathspec()])
        .run()?;
    Ok(nul_list(&out)
        .into_iter()
        .filter(|p| p.last() != Some(&b'/'))
        .collect())
}

/// Ignored paths in the scope, folders collapsed (`dist/`), by today's rules. The watcher uses
/// [`watch_ignored`], which also needs the baseline's rules to agree.
///
/// # Errors
/// git failures.
pub fn ignored(repo: &Repo, index: &Path) -> Result<Vec<String>, ChangesError> {
    let out = Call::new(&repo.root, Index::Ours(index))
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
        .run()?;
    Ok(nul_list(&out)
        .into_iter()
        .map(|p| String::from_utf8_lossy(&p).into_owned())
        .collect())
}

#[cfg(unix)]
pub(crate) fn link_bytes(target: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    target.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
pub(crate) fn link_bytes(target: &Path) -> Vec<u8> {
    target.to_string_lossy().replace('\\', "/").into_bytes()
}

#[cfg(unix)]
fn file_mode(meta: &std::fs::Metadata, _base: Option<&Entry>) -> &'static str {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 {
        "100755"
    } else {
        "100644"
    }
}

/// Windows has no executable bit: keep what the baseline says (git's `core.fileMode=false`).
#[cfg(not(unix))]
fn file_mode(_meta: &std::fs::Metadata, base: Option<&Entry>) -> &'static str {
    if base.is_some_and(|b| b.mode == "100755") {
        "100755"
    } else {
        "100644"
    }
}

/// On a case-insensitive file system (macOS APFS by default, Windows NTFS), `lstat("readme.txt")` also finds
/// `README.txt`, and git (`core.ignoreCase`, set by `git init` there) does not list `README.txt` as new either:
/// a case-only rename would look like no change. This checks every component of a name as its folder lists it
/// (one listing per folder, cached) and finds the spelling the file system has now ([`ExactNames::case_twin`]),
/// so the scan sees the old name gone and the new one present: a rename. Folder renames (`Docs/` -> `docs/`)
/// are covered the same way. Case only: names that differ by Unicode normalization (APFS also ignores it) are
/// not matched.
pub(crate) struct ExactNames {
    root: PathBuf,
    listings: std::collections::HashMap<PathBuf, std::collections::HashSet<std::ffi::OsString>>,
}

impl ExactNames {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            listings: std::collections::HashMap::new(),
        }
    }

    /// The names in `dir` as the file system spells them (empty when it cannot be listed).
    fn listing(&mut self, dir: &Path) -> &std::collections::HashSet<std::ffi::OsString> {
        self.listings.entry(dir.to_path_buf()).or_insert_with(|| {
            std::fs::read_dir(dir)
                .map(|entries| entries.flatten().map(|e| e.file_name()).collect())
                .unwrap_or_default()
        })
    }

    /// The components of `full` below the root (empty when `full` is not under it).
    fn parts(&self, full: &Path) -> Vec<std::ffi::OsString> {
        full.strip_prefix(&self.root)
            .map(|rel| rel.iter().map(std::ffi::OsStr::to_os_string).collect())
            .unwrap_or_default()
    }

    /// True when every component below the root is listed exactly as written.
    fn exists_exactly(&mut self, full: &Path) -> bool {
        let mut dir = self.root.clone();
        for part in self.parts(full) {
            if !self.listing(&dir).contains(&part) {
                return false;
            }
            dir.push(part);
        }
        true
    }

    /// `full`'s repository-relative path as the file system spells it now, when that differs from how it is
    /// written only by case; the original spelling must actually resolve on this filesystem.
    fn case_twin(&mut self, full: &Path) -> Option<Vec<u8>> {
        std::fs::symlink_metadata(full).ok()?;
        let mut dir = self.root.clone();
        let mut spelled: Vec<Vec<u8>> = Vec::new();
        let mut differs = false;
        for part in self.parts(full) {
            let listing = self.listing(&dir);
            let actual = if listing.contains(&part) {
                part
            } else {
                let wanted = part.to_string_lossy().to_lowercase();
                differs = true;
                listing
                    .iter()
                    .find(|name| name.to_string_lossy().to_lowercase() == wanted)?
                    .clone()
            };
            spelled.push(paths::os_bytes(&actual));
            dir.push(actual);
        }
        (differs && !spelled.is_empty()).then(|| spelled.join(&b'/'))
    }

    /// The original spelling resolves to the same entry under the spelling listed by its parents.
    pub(crate) fn aliases(&mut self, old: &[u8], new: &[u8]) -> bool {
        let Ok(full) = paths::inside_bytes(&self.root, old) else {
            return false;
        };
        !paths::has_symlinked_parent(&self.root, &full)
            && !self.exists_exactly(&full)
            && self.case_twin(&full).as_deref() == Some(new)
    }
}

/// The scan's starting point: entries kept as they are (outside the scope, submodules) and the paths to
/// read (tracked in the scope + untracked, not ignored).
fn gather(
    repo: &Repo,
    base: &Entries,
    list_index: &Path,
    rules: Option<&IgnoreSnapshot>,
    start: Option<&crate::ignored_start::IgnoredStart>,
) -> Result<(Scan, Vec<Vec<u8>>), ChangesError> {
    let mut scan = Scan::default();
    let mut candidates: Vec<Vec<u8>> = Vec::new();
    for (path, entry) in base {
        if !in_scope(repo, path) || entry.mode == "160000" {
            scan.entries.insert(path.clone(), entry.clone());
        } else {
            candidates.push(path.clone());
        }
    }
    if repo.tracked_only {
        scan.notes.push("New files are not shown: this repository hides untracked files (status.showUntrackedFiles=no).".into());
        return Ok((scan, candidates));
    }
    let mut found = untracked(repo, list_index)?;
    let Some(rules) = rules else {
        // Taking the baseline: today's rules are the baseline's rules. Too many untracked files switch this
        // session to tracked files only (decided here, once; `scan.tracked_only`).
        if found.len() > MAX_UNTRACKED {
            scan.notes.push(format!(
                "{} untracked files: new files are not shown (add them to .gitignore or commit them to review them).",
                found.len()
            ));
            scan.tracked_only = true;
        } else {
            candidates.extend(found);
        }
        return Ok((scan, candidates));
    };
    // After the baseline: new files the rules *now* ignore but the baseline's rules did not (the agent
    // wrote a `.gitignore` line, `.git/info/exclude`, or `core.excludesFile`) are listed all the same. No cap here: a
    // flood of new files makes the review slow, never blind.
    let (mut revived, note) = revived(repo, list_index, rules)?;
    if let Some(start) = start {
        let insensitive = case_insensitive_or_unknown(&repo.root);
        revived.retain(|path| !start.contains(path, insensitive));
    }
    found.extend(revived);
    scan.unsafe_new = note.is_some();
    scan.notes.extend(note);
    candidates.extend(found);
    Ok((scan, candidates))
}

/// Files ignored now (by today's rules) that the baseline's rules do not ignore.
/// Fail closed: when git cannot answer for the baseline's rules, nothing counts as ignored (every such file
/// is listed) and the returned note says so.
fn revived(
    repo: &Repo,
    index: &Path,
    rules: &IgnoreSnapshot,
) -> Result<(Vec<Vec<u8>>, Option<String>), ChangesError> {
    let out = Call::new(&repo.root, Index::Ours(index))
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
        .run()?;
    let ignored_now = nul_list(&out);
    let mut note = None;
    let mut fail_open = |error: ChangesError| {
        note = Some(format!(
            "The ignore rules from the start of the chat could not be checked ({error}): every file git ignores now is listed, and Revert keeps files that look new."
        ));
        std::collections::HashSet::new()
    };
    let (dirs, plain): (Vec<Vec<u8>>, Vec<Vec<u8>>) = ignored_now
        .into_iter()
        .partition(|e| e.last() == Some(&b'/'));
    let dirs: Vec<Vec<u8>> = dirs
        .into_iter()
        .map(|d| d[..d.len() - 1].to_vec())
        .collect();
    let dirs_then = rules.ignored_dirs(&dirs).unwrap_or_else(&mut fail_open);
    let mut files: Vec<Vec<u8>> = Vec::new();
    for dir in dirs.iter().filter(|d| !dirs_then.contains(*d)) {
        files.extend(walk(&repo.root, dir));
    }
    files.extend(plain);
    let files_then = rules.ignored(&files).unwrap_or_else(&mut fail_open);
    files.retain(|f| !files_then.contains(f));
    Ok((files, note))
}

/// Every file under the folder `rel` (repository-relative bytes), symlinks as entries, never following a
/// symlinked folder, never entering a nested repository.
fn walk(root: &Path, rel: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut stack = vec![rel.to_vec()];
    while let Some(dir) = stack.pop() {
        let Ok(full) = paths::inside_bytes(root, &dir) else {
            continue;
        };
        if full.join(".git").exists() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&full) else {
            continue;
        };
        for entry in entries.flatten() {
            let mut child = dir.clone();
            child.push(b'/');
            child.extend_from_slice(&paths::os_bytes(&entry.file_name()));
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(child),
                Ok(_) => out.push(child),
                Err(_) => {}
            }
        }
    }
    out
}

/// The entry of the symlink at `full` (mode 120000, its target's bytes as the blob), from the stat cache when
/// `trust` allows it.
fn link_entry(
    repo: &Repo,
    list_index: &Path,
    cache: &mut StatCache,
    trust: bool,
    full: &Path,
    key: String,
    stat: Stat,
) -> Result<(Entry, String), ChangesError> {
    let target = std::fs::read_link(full).map_err(|e| ChangesError::io("read link", full, e))?;
    let cached = cache
        .hit(&key, &stat, "120000")
        .filter(|_| trust)
        .map(|(id, sha)| (id.to_owned(), sha.to_owned()));
    let (id, sha256) = if let Some(pair) = cached {
        pair
    } else {
        let bytes = link_bytes(&target);
        let id = hash_bytes(repo, list_index, &bytes)?;
        let sha256 = crate::files::sha256_bytes(&bytes);
        cache.put(key, stat, "120000".into(), id.clone(), sha256.clone());
        (id, sha256)
    };
    Ok((
        Entry {
            mode: "120000".into(),
            id,
        },
        sha256,
    ))
}

/// How [`scan`] compares a tracked file with its baseline blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compare {
    /// Byte for byte: taking a baseline records the bytes as they are.
    Bytes,
    /// As git does: a file whose bytes differ only by the line endings git converts on checkout
    /// (`.gitattributes` `text` / `eol`, `core.autocrlf`) keeps its baseline entry (`eol`).
    AsGit,
}

/// Replaces the id of every tracked file git would call unchanged against its baseline blob by that blob's
/// id. When git cannot answer, nothing is replaced (every such file stays listed).
fn same_as_git(
    repo: &Repo,
    list_index: &Path,
    base: &Entries,
    hashed: &[(Vec<u8>, PathBuf, Stat, &'static str)],
    ids: &mut [String],
) {
    let mut at = Vec::new();
    let mut candidates = Vec::new();
    for (i, (rel, full, _, _)) in hashed.iter().enumerate() {
        if let Some(entry) = base.get(rel)
            && entry.mode != "120000"
            && entry.id != ids[i]
        {
            at.push(i);
            candidates.push(crate::eol::Candidate {
                rel: rel.clone(),
                full: full.clone(),
                base_id: entry.id.clone(),
            });
        }
    }
    match crate::eol::git_equal(repo, list_index, &candidates) {
        Ok(equal) => {
            for (i, candidate) in at.into_iter().zip(candidates) {
                if equal.contains(&candidate.rel) {
                    ids[i] = candidate.base_id;
                }
            }
        }
        // Listed is the safe direction (a removal asks about every listed file): no note, which the
        // inspection would turn into a blocker.
        Err(error) => {
            tracing::warn!(%error, "changes: line endings compared byte for byte");
        }
    }
}

/// Saved ignore evidence for a scan, if available.
#[derive(Clone, Copy)]
pub(crate) struct IgnoreEvidence<'a> {
    pub rules: Option<&'a IgnoreSnapshot>,
    pub ignored_at_start: Option<&'a crate::ignored_start::IgnoredStart>,
}

/// Reads the working tree: `base` gives the tracked paths (and keeps everything outside the scope and
/// every submodule as it is), `list_index` holds the same entries for `ls-files --others`. With `trust`
/// false (and on platforms where the cache is not trusted) every file is read and hashed again.
pub(crate) fn scan(
    repo: &Repo,
    base: &Entries,
    list_index: &Path,
    cache: &mut StatCache,
    trust: bool,
    evidence: IgnoreEvidence<'_>,
    compare: Compare,
) -> Result<Scan, ChangesError> {
    let trust = trust && crate::statcache::trusted();
    let (mut scan, mut candidates) = gather(
        repo,
        base,
        list_index,
        evidence.rules,
        evidence.ignored_at_start,
    )?;
    let mut exact = ExactNames::new(&repo.root);
    // Every path already on the list, so a case twin found below is added once (ExactNames).
    let mut listed: std::collections::HashSet<Vec<u8>> = candidates.iter().cloned().collect();
    let mut to_hash: Vec<(Vec<u8>, PathBuf, Stat, &'static str)> = Vec::new();
    let mut next = 0;
    while next < candidates.len() {
        let rel = candidates[next].clone();
        next += 1;
        let full = match paths::inside_bytes(&repo.root, &rel) {
            Ok(full) => full,
            Err(error) => {
                // Never silently out of the list: say which name could not be read and why.
                scan.notes.push(format!("Not reviewed: {error}"));
                continue;
            }
        };
        if paths::has_symlinked_parent(&repo.root, &full) {
            continue;
        }
        if !exact.exists_exactly(&full) {
            // Gone under this spelling; a case-only rename leaves it under another one, which git does not
            // list as new on this file system: read that one as a new path (it is the same file's new name).
            if let Some(twin) = exact.case_twin(&full)
                && in_scope(repo, &twin)
                && listed.insert(twin.clone())
            {
                candidates.push(twin);
            }
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        let stat = Stat::of(&meta);
        let key = paths::display(&rel);
        let tracked = base.get(&rel);
        if meta.file_type().is_symlink() {
            let (entry, sha256) = link_entry(repo, list_index, cache, trust, &full, key, stat)?;
            scan.entries.insert(rel.clone(), entry);
            scan.digests.insert(rel, sha256);
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        if tracked.is_none() && meta.len() > LARGE_UNTRACKED {
            scan.large.push(LargeFile {
                raw: rel.clone(),
                path: key,
                size: meta.len(),
                modified_ms: u64::try_from(stat.mtime_ns / 1_000_000).unwrap_or(u64::MAX),
                id: crate::origin::probe(&full).map(|p| p.id),
            });
            continue;
        }
        let mode = file_mode(&meta, tracked);
        match cache.hit(&key, &stat, mode).filter(|_| trust) {
            Some((id, sha256)) => {
                let id = id.to_owned();
                let sha256 = sha256.to_owned();
                scan.entries.insert(
                    rel.clone(),
                    Entry {
                        mode: mode.into(),
                        id,
                    },
                );
                scan.digests.insert(rel, sha256);
            }
            None => to_hash.push((rel, full, stat, mode)),
        }
    }
    if !to_hash.is_empty() {
        hash_pending(repo, list_index, base, cache, compare, to_hash, &mut scan)?;
    }
    let kept: std::collections::HashSet<String> =
        scan.entries.keys().map(|k| paths::display(k)).collect();
    cache.retain(|k| kept.contains(k));
    Ok(scan)
}

fn hash_pending(
    repo: &Repo,
    list_index: &Path,
    base: &Entries,
    cache: &mut StatCache,
    compare: Compare,
    to_hash: Vec<(Vec<u8>, PathBuf, Stat, &'static str)>,
    scan: &mut Scan,
) -> Result<(), ChangesError> {
    let paths: Vec<PathBuf> = to_hash.iter().map(|t| t.1.clone()).collect();
    let mut ids = hash_files(repo, list_index, &paths)?;
    let mut sha256s = Vec::with_capacity(paths.len());
    for path in &paths {
        let digest =
            crate::files::file_sha256(path).map_err(|e| ChangesError::io("read", path, e))?;
        sha256s.push(digest);
    }
    if compare == Compare::AsGit {
        same_as_git(repo, list_index, base, &to_hash, &mut ids);
    }
    for (((rel, _, stat, mode), id), sha256) in to_hash.into_iter().zip(ids).zip(sha256s) {
        cache.put(
            paths::display(&rel),
            stat,
            mode.into(),
            id.clone(),
            sha256.clone(),
        );
        scan.entries.insert(
            rel.clone(),
            Entry {
                mode: mode.into(),
                id,
            },
        );
        scan.digests.insert(rel, sha256);
    }
    Ok(())
}

/// What the file watcher may drop for a session: paths ignored today *and* by the baseline's rules (a rule
/// the agent added never silences the watcher). Without a stored baseline: today's rules.
///
/// # Errors
/// git failures.
pub fn watch_ignored(
    repo: &Repo,
    session: &crate::store::SessionDir,
) -> Result<Vec<String>, ChangesError> {
    let index = session.current_index();
    let now = ignored(repo, &index)?;
    let Some(rules) = IgnoreSnapshot::load(session) else {
        return Ok(now);
    };
    // Same folder rule as `revived`: folders are asked as folders. On any error nothing is dropped.
    let mut keep = Vec::new();
    for path in now {
        let (bytes, dir) = match path.strip_suffix('/') {
            Some(d) => (d.as_bytes().to_vec(), true),
            None => (path.as_bytes().to_vec(), false),
        };
        let answer = if dir {
            rules.ignored_dirs(std::slice::from_ref(&bytes))
        } else {
            rules.ignored(std::slice::from_ref(&bytes))
        };
        if answer.is_ok_and(|set| set.contains(&bytes)) {
            keep.push(path);
        }
    }
    Ok(keep)
}

/// What the upper-case spelling of `.git` says about the working tree at `root`.
#[derive(PartialEq, Eq)]
enum CaseRules {
    Sensitive,
    Insensitive,
    Unknown,
}

fn case_rules(root: &Path) -> CaseRules {
    fn identity(path: &Path) -> std::io::Result<(u64, u64)> {
        #[cfg(windows)]
        {
            let file = vw_platform::final_path::open_metadata(path)?;
            let (id, _) = vw_platform::final_path::identity(&file)?;
            Ok(id.components())
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;

            // Check the named entry and a link's target without opening either one.
            let named = std::fs::symlink_metadata(path)?;
            if !named.is_dir() && !named.is_file() && !named.file_type().is_symlink() {
                return Err(std::io::Error::other("special .git entry"));
            }
            let target = std::fs::metadata(path)?;
            if !target.is_dir() && !target.is_file() {
                return Err(std::io::Error::other("special .git target"));
            }
            // A replacement FIFO still opens immediately; the held handle is checked again.
            // Keep the open so permission-denied entries remain Unknown as before.
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)?;
            let opened = file.metadata()?;
            if !opened.is_dir() && !opened.is_file() {
                return Err(std::io::Error::other("special .git entry opened"));
            }
            let (id, _) = vw_platform::final_path::identity(&file)?;
            Ok(id.components())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    }
    let lower = match identity(&root.join(".git")) {
        Ok(lower) => lower,
        // A plain folder review has no `.git`; any other failure leaves the rules undecided.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CaseRules::Sensitive;
        }
        Err(_) => return CaseRules::Unknown,
    };
    match identity(&root.join(".GIT")) {
        Ok(upper) if upper == lower => CaseRules::Insensitive,
        Ok(_) => CaseRules::Sensitive,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => CaseRules::Sensitive,
        Err(_) => CaseRules::Unknown,
    }
}

/// Whether names in the working tree at `root` compare without case (Windows, macOS by default): `.git`
/// exists in every working tree root (folder or file), and its upper-case spelling opens the very same
/// entry only then. Tests use this to check the fixture's root case mode.
#[cfg(test)]
pub(crate) fn case_insensitive(root: &Path) -> bool {
    case_rules(root) == CaseRules::Insensitive
}

/// Like `case_insensitive`, but also true when that cannot be decided (`.git` opens and `.GIT` fails for a
/// reason other than not existing). Used wherever a wrong "no" could lose a file: the refusals of a revert
/// (refusing a restore too often is safe, writing over a differently-cased file is not) and the protective
/// keeps of the diff (a new-looking file that is a case variant of a tracked, ignored or large file is kept).
pub(crate) fn case_insensitive_or_unknown(root: &Path) -> bool {
    case_rules(root) != CaseRules::Sensitive
}

/// Rechecks the person's index and ignore rules immediately before deleting a new path.
pub(crate) fn check_delete(repo: &Repo, path: &[u8]) -> Result<(), ChangesError> {
    let ignored = crate::ignored_start::ignored_now(repo, &[path])?;
    let tracked = crate::ignored_start::tracked_now(repo)?;
    let folded = String::from_utf8_lossy(path).to_lowercase();
    let alias = case_insensitive_or_unknown(&repo.root)
        && tracked
            .iter()
            .any(|entry| String::from_utf8_lossy(entry).to_lowercase() == folded);
    if ignored.contains(path) || tracked.contains(path) || alias {
        return Err(ChangesError::Stale {
            path: paths::display(path),
        });
    }
    Ok(())
}

#[cfg(all(test, unix))]
#[path = "case_probe_tests.rs"]
mod case_probe_tests;
