//! Finding the git repository a session folder belongs to, and what the review covers in it.
//!
//! Depends on: `git`, `error`. Called by: `baseline`, `diff`, vw-core-api (folder checks, two sessions on
//! one folder).
//! Invariants:
//! - Read only: `rev-parse` and `config --get` read no index and write nothing.
//! - A folder outside any repository, a bare repository and a `.git` folder itself are "no repository"
//!   (`Ok(None)`); git missing or refusing the folder (another user's repository: "dubious ownership") is an
//!   error the UI shows, never a silent non-git fallback.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::ChangesError;
use crate::git::{Call, Index};

#[path = "repo_negative.rs"]
mod negative;

/// Oldest git this crate supports (`add`/`restore` with `--pathspec-from-file`).
pub const MIN_GIT: (u32, u32) = (2, 26);

/// A repository as seen from a session folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// The working tree root (`git rev-parse --show-toplevel`).
    pub root: PathBuf,
    /// The git directory (absolute; a linked worktree's own, under the main repository's `.git/worktrees`).
    pub git_dir: PathBuf,
    /// File identity of the discovered git directory, retained across later `.git` changes.
    pub git_dir_id: (u64, u64),
    /// The discovered primary object destination, including a linked worktree's common directory.
    pub destination: ObjectDestination,
    /// The session folder relative to `root` (`""` when it is the root), `/`-separated. The review covers
    /// this subtree only: an agent working in `repo/app` sees changes under `repo/app`, and a home-folder
    /// repository never gets hashed whole for a session in `~/notes`.
    pub scope: String,
    /// The repository's object id hash (`sha1` or `sha256`), to verify objects we read.
    pub object_format: String,
    /// The repository asks git to hide untracked files (`status.showUntrackedFiles=no`, typical for a
    /// dotfiles repository in the home folder): the review then covers tracked files only.
    pub tracked_only: bool,
}

/// Directories that must still name the same primary object store before any object write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectDestination {
    /// Resolved common directory (the git directory itself for an ordinary worktree).
    pub common_dir: PathBuf,
    /// Identity of that directory.
    pub common_dir_id: (u64, u64),
    /// Resolved primary object directory passed to Git as `GIT_OBJECT_DIRECTORY`.
    pub objects_dir: PathBuf,
    /// Identity of that directory.
    pub objects_dir_id: (u64, u64),
}

fn checked_directory_id(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if meta.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    crate::origin::probe(path).filter(|p| p.dir).map(|p| p.id)
}

impl ObjectDestination {
    pub(crate) fn resolve(git_dir: &Path) -> Option<Self> {
        let control = git_dir.join("commondir");
        let common_raw = match crate::read_fixed::regular(&control) {
            Ok(bytes) => {
                let text = std::str::from_utf8(&bytes)
                    .ok()?
                    .trim_end_matches(['\r', '\n']);
                if text.is_empty() {
                    return None;
                }
                let named = PathBuf::from(text);
                if named.is_absolute() {
                    named
                } else {
                    git_dir.join(named)
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => git_dir.to_path_buf(),
            Err(_) => return None,
        };
        let common_dir_id = checked_directory_id(&common_raw)?;
        let common_dir = std::fs::canonicalize(&common_raw).ok()?;
        if checked_directory_id(&common_dir) != Some(common_dir_id) {
            return None;
        }
        let objects_raw = common_dir.join("objects");
        let objects_dir_id = checked_directory_id(&objects_raw)?;
        let objects_dir = std::fs::canonicalize(&objects_raw).ok()?;
        if checked_directory_id(&objects_dir) != Some(objects_dir_id) {
            return None;
        }
        Some(Self {
            common_dir,
            common_dir_id,
            objects_dir,
            objects_dir_id,
        })
    }
}

impl Repo {
    /// Refuses any changed git, common, or object directory before an object write.
    pub(crate) fn check_git_dir(&self) -> Result<(), ChangesError> {
        let stale = || ChangesError::Stale {
            path: self.root.display().to_string(),
        };
        if checked_directory_id(&self.git_dir) != Some(self.git_dir_id) {
            return Err(stale());
        }
        let out = Call::new(&self.root, Index::User)
            .args(["rev-parse", "--absolute-git-dir"])
            .run()
            .map_err(|_| stale())?;
        let current = PathBuf::from(String::from_utf8_lossy(&out).trim());
        let current = std::fs::canonicalize(current).map_err(|_| stale())?;
        if checked_directory_id(&current) != Some(self.git_dir_id)
            || ObjectDestination::resolve(&self.git_dir) != Some(self.destination.clone())
        {
            return Err(stale());
        }
        Ok(())
    }

    /// The scope as a pathspec (`:(literal)app` or `.` for the root).
    #[must_use]
    pub fn scope_pathspec(&self) -> std::ffi::OsString {
        if self.scope.is_empty() {
            ".".into()
        } else {
            crate::paths::literal(&self.scope)
        }
    }
}

/// Finds the repository of `folder`.
///
/// # Errors
/// `GitMissing` when git cannot run; `Refused` when git refuses the folder (e.g. owned by another user) or
/// is older than [`MIN_GIT`].
pub fn discover(folder: &Path) -> Result<Option<Repo>, ChangesError> {
    if !folder.is_dir() {
        return Ok(None);
    }
    let negative = negative::key(folder);
    if negative.as_ref().is_some_and(negative::known) {
        return Ok(None);
    }
    let out = Call::new(folder, Index::User)
        .args([
            "rev-parse",
            "--is-inside-work-tree",
            "--show-toplevel",
            "--absolute-git-dir",
            "--show-prefix",
        ])
        .timeout(Duration::from_secs(10))
        .output()?;
    if !out.ok() {
        let message = out.stderr.to_ascii_lowercase();
        if message.contains("dubious ownership") {
            return Err(ChangesError::Refused(
                "git refuses this folder: it belongs to another user (git's safe.directory check)"
                    .into(),
            ));
        }
        // "not a git repository", "must be run in a work tree" (bare), "inside .git": no repository.
        negative::remember(negative);
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    if lines.next() != Some("true") {
        negative::remember(negative);
        return Ok(None);
    }
    let (Some(root), Some(git_dir)) = (lines.next(), lines.next()) else {
        return Err(ChangesError::Parse(
            "rev-parse printed too few lines".into(),
        ));
    };
    let prefix = lines.next().unwrap_or("").trim_end_matches('/').to_owned();
    if let Some(found) = crate::git::version(folder)
        && found < MIN_GIT
    {
        return Err(ChangesError::Refused(format!(
            "git {}.{} is too old for the Changes view (needs {}.{} or newer)",
            found.0, found.1, MIN_GIT.0, MIN_GIT.1
        )));
    }
    let root = PathBuf::from(root);
    // A session folder that the enclosing repository ignores (a scratch folder, a home folder under a
    // dotfiles repository that ignores `*`) is not reviewed with that repository: every file in it would be
    // invisible to `git add`. Say why rather than claiming there is no repository. `check-ignore` only reads.
    if !prefix.is_empty() {
        let ignored = Call::new(&root, Index::User)
            .args(["check-ignore", "-q", "--"])
            .args([format!("{prefix}/")])
            .timeout(Duration::from_secs(10))
            .output()?;
        if ignored.ok() {
            // git prints the top level with `/` on Windows too (`C:/Users/...`); the sentence names the folder the way
            // the rest of the app shows it (rebuilt from its components: `\` on Windows, unchanged elsewhere).
            return Err(ChangesError::Refused(format!(
                "Ignored by the {} repository",
                root.components().collect::<PathBuf>().display()
            )));
        }
    }
    let tracked_only = Call::new(&root, Index::User)
        .args(["config", "--get", "status.showUntrackedFiles"])
        .timeout(Duration::from_secs(10))
        .run()
        .is_ok_and(|v| {
            String::from_utf8_lossy(&v)
                .trim()
                .eq_ignore_ascii_case("no")
        });
    let object_format = Call::new(&root, Index::User)
        .args(["rev-parse", "--show-object-format"])
        .timeout(Duration::from_secs(10))
        .run()
        .map_or_else(
            |_| "sha1".to_owned(),
            |v| String::from_utf8_lossy(&v).trim().to_owned(),
        );
    let git_dir = std::fs::canonicalize(git_dir)
        .map_err(|e| ChangesError::io("resolve git dir", Path::new(git_dir), e))?;
    let stale = || ChangesError::Stale {
        path: root.display().to_string(),
    };
    let git_dir_id = checked_directory_id(&git_dir).ok_or_else(stale)?;
    let destination = ObjectDestination::resolve(&git_dir).ok_or_else(stale)?;
    Ok(Some(Repo {
        root,
        git_dir,
        git_dir_id,
        destination,
        scope: prefix,
        object_format,
        tracked_only,
    }))
}

/// The tree of `HEAD`, `None` on an unborn branch (a repository without commits).
///
/// # Errors
/// git failures other than "no HEAD yet".
pub fn head_tree(repo: &Repo, index: &Path) -> Result<Option<String>, ChangesError> {
    let out = Call::new(&repo.root, Index::Ours(index))
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{tree}"])
        .output()?;
    if out.ok() {
        Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()))
    } else {
        Ok(None)
    }
}
