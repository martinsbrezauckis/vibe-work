//! Classifies literal Git and GitHub CLI command starts for the hook and core.
//! Depends on `command_segments`, `killparse_shell` (quote-aware readings) and `gitparse_cmds`; called by the hook,
//! core and tests.
//! This is a guardrail: only shell `-c` payloads are also checked for credential calls; ordinary argument data is not code. Each command is read as unquoted literal words and as Bash and Windows
//! dequoted words and every operation any reading finds counts, so a
//! quoted value with a space (`git -C "C:\work\git test" push`) or a quoted program name cannot hide a push
//! (a literal reading could otherwise take `"C:\...\git` as the `-C` value).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Policy for a recognized literal operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GitKind {
    /// Push or GitHub CLI write.
    Deny,
    /// Branch rewrite, subject to own-branch check.
    Own,
    /// Ordinary local operation, handled by Vibe's access-mode card.
    Change,
    /// Credential command.
    Credential,
    /// Sets the Git identity (the name and email Git writes into commits): the user's to set, refused.
    Identity,
    /// A shell call whose command text cannot be read here (PowerShell reading standard input, for example):
    /// always held for the user.
    Unread,
}

/// Git config keys that make up the identity commits carry (compared in lower case).
pub(crate) const IDENTITY_KEYS: [&str; 6] = [
    "user.name",
    "user.email",
    "author.name",
    "author.email",
    "committer.name",
    "committer.email",
];

/// Environment variables that set the identity of a commit (compared in upper case).
const IDENTITY_VARIABLES: [&str; 4] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

/// True when `key` is one of [`IDENTITY_KEYS`].
pub(crate) fn identity_key(key: &str) -> bool {
    IDENTITY_KEYS.contains(&key.to_ascii_lowercase().as_str())
}

/// True when the segment assigns one of [`IDENTITY_VARIABLES`]: as leading assignments (`NAME=x git ...`), after
/// `export`/`declare`/`typeset`/`readonly`/`env`, with `setx NAME value`, or as PowerShell's `$env:NAME=...`.
fn assigns_identity(segment: &[&str]) -> bool {
    let named = |word: &str| {
        let word = word
            .get(..5)
            .filter(|p| p.eq_ignore_ascii_case("$env:"))
            .map_or(word, |_| &word[5..]);
        let name = word.split_once('=').map_or("", |(name, _)| name);
        IDENTITY_VARIABLES.contains(&name.to_ascii_uppercase().as_str())
    };
    let Some((&first, rest)) = segment.split_first() else {
        return false;
    };
    match first.to_ascii_lowercase().as_str() {
        "export" | "declare" | "typeset" | "readonly" | "env" => rest.iter().any(|w| named(w)),
        "setx" => rest
            .first()
            .is_some_and(|w| IDENTITY_VARIABLES.contains(&w.to_ascii_uppercase().as_str())),
        _ => segment
            .iter()
            .take_while(|w| w.contains('='))
            .any(|w| named(w)),
    }
}

/// Reason for refusing credential commands.
pub const CREDENTIAL_REASON: &str = "Not run: the agent cannot use the user's stored Git or GitHub sign-in. Continue without reading credentials; the user can push or create a PR in the Changes tab.";
/// Reason for refusing a Git identity the agent sets itself.
pub const IDENTITY_REASON: &str = "Not run: the name and email Git writes into commits are the user's to set. When a commit needs them, Vibe Work asks the user.";
/// Reason for refusing a GitHub CLI command while reads are off.
pub const GH_WRITE_REASON: &str = vw_gh_broker::remote_change_refusal!(concat!(
    "GitHub reads are off. Ask the user to turn them on in ",
    vw_vocabulary::settings_path!("General"),
    ", or use the GitHub connector for reads."
));

/// One recognized Git or GitHub CLI operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitOp {
    /// Operation policy.
    pub kind: GitKind,
    /// Short human-readable command name.
    pub what: String,
    /// Global Git option selected another repository.
    pub elsewhere: bool,
    /// Explicit branch target for a rewrite.
    pub name: Option<String>,
    /// Destination of a branch rename; the source is `name` or the current branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename_to: Option<String>,
    /// Explicit Git directory, resolved by the core before an own-branch rewrite is released.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dir: Option<String>,
    /// Explicit worktree root, resolved by the core before an own-branch rewrite is released.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_tree: Option<String>,
    /// The folders the command moves through before it runs, in order, as written: leading `cd <path>` words, then
    /// Git's own `-C <path>` options (each relative to the one before, as Git reads them). `Some(vec![])`: the
    /// folder the shell was started in. `None`: a path computed at run time (`$VAR`, `~`, `cd -`, `popd`, a
    /// command substitution): unknown, the caller keeps the starting folder.
    #[serde(default)]
    pub dirs: Option<Vec<String>>,
    /// For `git init` / `git commit`: the repository Git's own choice names as written, a literal path, read from the
    /// folder in `dirs`: `--git-dir`, else the `GIT_DIR` variable (the option wins). Git then uses that repository's
    /// settings, not those of the one found from the folder. `None`: no such choice, or a path computed at run time
    /// (`dirs` is then `None` too, so the caller keeps the folder the shell started in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_dir: Option<String>,
}

/// The repository one commit-making operation will use, as far as the command's own words say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityRepo {
    /// The folder the command runs in (after its `cd`s and `-C`s).
    pub folder: PathBuf,
    /// The repository `--git-dir` / `GIT_DIR` names, resolved from `folder`; `None`: the repository found from `folder`.
    pub git_dir: Option<PathBuf>,
}

/// Recognized literal command starts in one shell input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitScan {
    /// Whether a recognized command starts with Git or GitHub CLI.
    pub mentions: bool,
    /// Recognized operations.
    pub ops: Vec<GitOp>,
    /// Same-shell code can change the repository or Git settings beyond a literal reading; a commit needs the
    /// person's identity answer even when one guessed repository already has a name and email.
    #[serde(
        default,
        rename = "identityUncertain",
        skip_serializing_if = "std::ops::Not::not"
    )]
    identity_uncertain: bool,
    /// The command may run a commit hidden in an unread script, function or alias.
    #[serde(skip)]
    opaque_commit_possible: bool,
}

impl GitScan {
    #[must_use]
    /// True for a GitHub CLI write.
    pub fn forge_write(&self) -> bool {
        self.ops
            .iter()
            .any(|o| o.kind == GitKind::Deny && o.what.starts_with("gh "))
            && !self
                .ops
                .iter()
                .any(|o| o.kind == GitKind::Deny && !o.what.starts_with("gh "))
    }

    #[must_use]
    /// True when an operation needs refusal, own-branch ownership or the person's Git identity.
    pub fn needs_core(&self) -> bool {
        self.needs_identity()
            || self.ops.iter().any(|o| {
                matches!(
                    o.kind,
                    GitKind::Deny
                        | GitKind::Own
                        | GitKind::Credential
                        | GitKind::Identity
                        | GitKind::Unread
                )
            })
    }

    #[must_use]
    /// True for a `git init` or `git commit`: the core makes sure the person's name and email exist first (it asks
    /// the person when Git has none).
    pub fn needs_identity(&self) -> bool {
        self.ops.iter().any(makes_commits)
    }

    #[must_use]
    /// True when a commit-making command contains same-shell code whose repository or identity settings cannot be
    /// read exactly, so the person's identity question must be asked without trusting the guessed repository.
    pub fn identity_uncertain(&self) -> bool {
        self.identity_uncertain && self.needs_identity()
    }

    #[must_use]
    /// The repositories (given the folder the shell starts in) the commit-making operations (`git init`,
    /// `git commit`) use, each once: the folder after the command's literal `cd`s and Git's `-C`, and the repository
    /// `--git-dir` / `GIT_DIR` names when it does. A folder or path computed at run time stays the folder `start`.
    pub fn identity_repos(&self, start: &Path) -> Vec<IdentityRepo> {
        let mut repos = Vec::new();
        for op in self.ops.iter().filter(|o| makes_commits(o)) {
            let folder = op
                .dirs
                .as_deref()
                .map_or_else(|| start.to_path_buf(), |dirs| resolve_dirs(start, dirs));
            let git_dir = op
                .repo_dir
                .as_ref()
                .map(|dir| resolve_dirs(&folder, std::slice::from_ref(dir)));
            let repo = IdentityRepo { folder, git_dir };
            if !repos.contains(&repo) {
                repos.push(repo);
            }
        }
        repos
    }

    #[must_use]
    /// True when the command sets the Git identity ([`GitKind::Identity`]).
    pub fn identity_set(&self) -> bool {
        self.ops.iter().any(|o| o.kind == GitKind::Identity)
    }

    #[must_use]
    /// True for a credential command.
    pub fn credential_read(&self) -> bool {
        self.ops.iter().any(|o| o.kind == GitKind::Credential)
    }

    #[must_use]
    /// True for a push or forge write.
    pub fn denied(&self) -> bool {
        self.ops.iter().any(|o| o.kind == GitKind::Deny)
    }
}

/// Read command starts after transparent wrappers and environment assignments, in each of the shell readings
/// (module doc); the result holds every operation any reading recognized, once.
#[must_use]
pub fn scan(command: &str) -> GitScan {
    scan_for_host(command, cfg!(windows))
}

/// [`scan`] for a named host. On a Windows host Vibe runs a command in Git Bash (a real bash) or in PowerShell, so the
/// POSIX readings stand for Git Bash and may use Bash's exact rules for what defines a function; on Linux and macOS the
/// shell is whatever `$SHELL` names (`sh`, `dash`, `zsh`, ...), so every `word()` stays a possible definition there.
#[must_use]
pub fn scan_for_host(command: &str, windows_host: bool) -> GitScan {
    let mut out = GitScan::default();
    let mut pending = vec![PendingScript {
        command: command.to_owned(),
        mode: NestedMode::All,
        context: None,
        real_bash: windows_host,
    }];
    let mut seen = Vec::new();
    while let Some(job) = pending.pop() {
        if seen.contains(&job) {
            continue;
        }
        seen.push(job.clone());
        // Shells delete a backslash-newline pair before reading, except inside a comment or single quotes. The text is
        // read as written and with the pairs removed the way Bash removes them, and what either reading holds stays
        // held. Bash also accepts blanks inside the parentheses of a definition (`f( ) {`), which splits the word
        // `f()` apart, so each reading is also made with `(` blanks `)` collapsed to `()`.
        let neutral_text = defs::neutralize_data_heredocs(&job.command);
        let joined = defs::join_continuations(&neutral_text);
        // A `$'it\'s'` string escapes its quote, which the tokenizers do not follow; with the escaped quote made an
        // ordinary character the lines after it are still read.
        // A lone quote in a here-document body that is not neutralized would swallow the lines after it in the
        // tokenizers, so a text with a `<<` is also read with its quotes made ordinary characters.
        let unquoted = if neutral_text.contains("<<") {
            neutral_text.replace(['\'', '"'], "_")
        } else {
            neutral_text.clone()
        };
        let variants = [
            defs::collapse_parens(&neutral_text),
            defs::collapse_parens(&joined),
            neutral_text.replace("\\'", "_"),
            unquoted,
            joined,
        ];
        for variant in variants {
            if variant != job.command {
                pending.push(PendingScript {
                    command: variant,
                    ..job.clone()
                });
            }
        }
        let mut found = Vec::new();
        let neutral = defs::neutralize_data_heredocs(&job.command);
        let all = readings(&neutral);
        let defs = !job.real_bash || defs::definition_possible(&neutral);
        for (reading, shell) in READING_PASSES.map(|(at, shell)| (&all[at], shell)) {
            let one = scan_reading(
                reading
                    .iter()
                    .map(|segment| segment.iter().map(String::as_str).collect()),
                shell,
                job.context.as_ref(),
                &mut pending,
                defs,
            );
            if job.mode != NestedMode::Credentials {
                out.identity_uncertain |= one.identity_uncertain;
                out.opaque_commit_possible |= one.opaque_commit_possible;
            }
            out.mentions |= if job.mode == NestedMode::All {
                one.mentions
            } else {
                one.ops.iter().any(|op| job.mode.keeps(op))
            };
            found.push(one.ops);
        }
        drop_unread_copies(&mut found);
        for op in found.into_iter().flatten() {
            if job.mode.keeps(&op) && !out.ops.contains(&op) {
                out.ops.push(op);
            }
        }
    }
    if out.opaque_commit_possible && !out.needs_identity() {
        out.mentions = true;
        Sink(&mut out).op(GitKind::Change, "git commit", true);
    }
    out
}

/// A nested shell can run a commit, and a Windows command-text reading can expose credential calls. Both keep their
/// earlier scope while the top-level input reads every operation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NestedMode {
    All,
    Identity,
    Credentials,
}

impl NestedMode {
    fn keeps(self, op: &GitOp) -> bool {
        match self {
            Self::All => true,
            Self::Identity => {
                makes_commits(op) || matches!(op.kind, GitKind::Credential | GitKind::Unread)
            }
            Self::Credentials => matches!(op.kind, GitKind::Credential | GitKind::Unread),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct PendingScript {
    command: String,
    mode: NestedMode,
    context: Option<ScriptContext>,
    /// Whether the interpreter that runs this text is known to be Bash: only the top-level text of a Windows host (see
    /// [`scan_for_host`]). A program named `bash` proves nothing (a path, a changed `PATH`, an alias), so nested text never is.
    real_bash: bool,
}

/// The shell state one literal `-c` command receives from the command that starts it.
#[derive(Clone, PartialEq, Eq)]
struct ScriptContext {
    dirs: Option<Vec<String>>,
    held_git_dir: GitDirVar,
    elsewhere: bool,
}

/// True for the operations the core checks the Git identity for.
fn makes_commits(op: &GitOp) -> bool {
    op.what == "git init" || op.what == "git commit"
}

/// The readings of one command (module doc) can disagree about where a commit runs: one cannot read a quoted or
/// backslash path another reads. When every reading that has a given commit-making operation has it the same number
/// of times, its n-th occurrence is the same command segment in each reading, so an occurrence whose folder one
/// reading could not read (`dirs: None`) is dropped when another reading read it. Operations of different segments
/// are never taken for each other: a second commit after a path computed at run time keeps its own reading of the
/// folder the shell started in. When the counts differ (a reading left a quoted segment out) nothing is dropped: an
/// extra reading of the starting folder asks more, never less.
fn drop_unread_copies(readings: &mut [Vec<GitOp>]) {
    let label = |op: &GitOp| GitOp {
        dirs: None,
        repo_dir: None,
        git_dir: None,
        work_tree: None,
        ..op.clone()
    };
    let mut labels: Vec<GitOp> = Vec::new();
    for op in readings.iter().flatten().filter(|op| makes_commits(op)) {
        let one = label(op);
        if !labels.contains(&one) {
            labels.push(one);
        }
    }
    let mut dropped: Vec<(usize, usize)> = Vec::new();
    for one in labels {
        let places: Vec<Vec<usize>> = readings
            .iter()
            .map(|ops| {
                ops.iter()
                    .enumerate()
                    .filter(|(_, op)| label(op) == one)
                    .map(|(at, _)| at)
                    .collect()
            })
            .collect();
        let mut counts = places.iter().map(Vec::len).filter(|&count| count > 0);
        let Some(count) = counts.next() else {
            continue;
        };
        if counts.any(|other| other != count) {
            continue;
        }
        for n in 0..count {
            let read = readings
                .iter()
                .zip(&places)
                .any(|(ops, at)| at.get(n).is_some_and(|&i| ops[i].dirs.is_some()));
            if read {
                for (reading, (ops, at)) in readings.iter().zip(&places).enumerate() {
                    if let Some(&i) = at.get(n)
                        && ops[i].dirs.is_none()
                    {
                        dropped.push((reading, i));
                    }
                }
            }
        }
    }
    for (reading, ops) in readings.iter_mut().enumerate() {
        let mut at = 0;
        ops.retain(|_| {
            at += 1;
            !dropped.contains(&(reading, at - 1))
        });
    }
}

#[path = "gitparse_defs.rs"]
mod defs;
#[path = "gitparse_shell.rs"]
mod shell;
pub(crate) use shell::readings;
use shell::{GitDirVar, READING_PASSES, scan_reading};

/// The one literal folder a `cd` moves to (`cd`'s own `-L`/`-P`/`--` and cmd's `/d` skipped); `None` when it is
/// missing or computed at run time.
fn cd_target<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut operands = args.iter().copied().filter(|a| {
        !matches!(*a, "--" | "-L" | "-P" | "-e" | "-@") && !a.eq_ignore_ascii_case("/d")
    });
    let path = operands.next()?;
    (operands.next().is_none() && literal_path(path)).then_some(path)
}

/// The folder a command runs in: `start` moved through each of `dirs` in order (an absolute one replaces the folder
/// so far, a relative one is joined, as `cd` and Git's `-C` do). Windows spellings are read as such on every platform
/// (`C:\\x`, `C:/x`, `\\\\server\\share`, and Git Bash's `/c/x` when `start` is a drive path), so the result is the
/// same wherever the check runs.
#[must_use]
pub fn resolve_dirs(start: &Path, dirs: &[String]) -> PathBuf {
    let mut here = start.to_path_buf();
    for dir in dirs {
        let windows_here = drive_prefix(&here.to_string_lossy()).is_some();
        let text = dir.as_str();
        here = if drive_prefix(text).is_some_and(|rest| rest.starts_with(['\\', '/']))
            || text.starts_with("\\\\")
        {
            PathBuf::from(text)
        } else if windows_here && let Some(drive) = msys_drive(text) {
            PathBuf::from(drive)
        } else if windows_here {
            // `join` on another platform would not split at a backslash.
            let mut joined = here
                .to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_owned();
            joined.push('\\');
            joined.push_str(&text.replace('/', "\\"));
            PathBuf::from(joined)
        } else {
            here.join(text)
        };
    }
    here
}

/// What follows a `X:` drive prefix, when the text has one.
fn drive_prefix(text: &str) -> Option<&str> {
    let mut chars = text.chars();
    (chars.next()?.is_ascii_alphabetic() && chars.next()? == ':').then(|| &text[2..])
}

/// Git Bash's `/c/dir` as `C:\dir`.
fn msys_drive(text: &str) -> Option<String> {
    let rest = text.strip_prefix('/')?;
    let (letter, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let mut chars = letter.chars();
    let drive = chars.next().filter(char::is_ascii_alphabetic)?;
    chars.next().is_none().then(|| {
        format!(
            "{}:\\{}",
            drive.to_ascii_uppercase(),
            tail.replace('/', "\\")
        )
    })
}

/// A path word the shell takes as written: no variable, home, command substitution, glob, option or drive-relative form.
pub(crate) fn literal_path(path: &str) -> bool {
    // `C:dir` (a drive's own current folder) is also what a Unix-style reading leaves of `C:\dir`: not read.
    let drive_relative = drive_prefix(path).is_some_and(|rest| !rest.starts_with(['\\', '/']));
    !path.is_empty()
        && !drive_relative
        && !path.starts_with('-')
        && !path.contains([
            '$', '`', '%', '~', '*', '?', '(', ')', '{', '}', '!', ';', '|', '&', '<', '>',
        ])
}

pub(crate) struct Sink<'a>(&'a mut GitScan);

impl Sink<'_> {
    pub(crate) fn op(&mut self, kind: GitKind, what: impl Into<String>, elsewhere: bool) {
        self.0.ops.push(GitOp {
            kind,
            what: what.into(),
            elsewhere,
            name: None,
            rename_to: None,
            git_dir: None,
            work_tree: None,
            dirs: Some(Vec::new()),
            repo_dir: None,
        });
    }

    pub(crate) fn named(
        &mut self,
        kind: GitKind,
        what: impl Into<String>,
        elsewhere: bool,
        name: &str,
        _rest: &[&str],
    ) {
        self.0.ops.push(GitOp {
            kind,
            what: what.into(),
            elsewhere,
            name: Some(name.to_owned()),
            rename_to: None,
            git_dir: None,
            work_tree: None,
            dirs: Some(Vec::new()),
            repo_dir: None,
        });
    }

    pub(crate) fn rename(&mut self, elsewhere: bool, from: Option<&str>, to: &str) {
        self.0.ops.push(GitOp {
            kind: GitKind::Own,
            what: "git branch (move)".to_owned(),
            elsewhere,
            name: from.map(str::to_owned),
            rename_to: Some(to.to_owned()),
            git_dir: None,
            work_tree: None,
            dirs: Some(Vec::new()),
            repo_dir: None,
        });
    }

    pub(crate) fn len(&self) -> usize {
        self.0.ops.len()
    }

    /// Sets the folders and the named repository of every commit-making operation from `start` on (no other
    /// operation depends on them, so the readings of a command keep agreeing about those).
    pub(crate) fn place(&mut self, start: usize, dirs: Option<&[String]>, repo_dir: Option<&str>) {
        for op in self.0.ops[start..]
            .iter_mut()
            .filter(|op| makes_commits(op))
        {
            op.dirs = dirs.map(<[String]>::to_vec);
            op.repo_dir = repo_dir.map(str::to_owned);
        }
    }

    pub(crate) fn paths(&mut self, start: usize, git_dir: Option<&str>, work_tree: Option<&str>) {
        for op in &mut self.0.ops[start..] {
            op.git_dir = git_dir.map(str::to_owned);
            op.work_tree = work_tree.map(str::to_owned);
        }
    }
}
