//! Per-subcommand readers of the git guard (`gitparse`): git's global options and every subcommand's rule,
//! and GitHub's CLI. The policy is in `gitparse`'s module docs; this file applies it. Unknown git
//! subcommands are outside this guardrail; unknown gh commands are refused.
//!
//! Depends on: `gitparse` (`GitKind`, `Sink`), `branch` (checkout, switch, reset, update-ref and refspec readers).
//! Called by: `gitparse::scan`.

use crate::gitparse::{GitKind, Sink};

mod branch;

use branch::{
    BranchEffect, branch_name, checkout, named_branch, refspec_targets, reset, switch,
    switch_flags, update_ref,
};

/// Reads one `git` command (`args` after `git`). Returns true when a global option (`-C`, `--git-dir`,
/// `--work-tree`, `--namespace`) points it at another repository or folder. `base` is the folders the shell moved
/// through before it (`None`: computed at run time) and `git_dir_variable` the value of `GIT_DIR` the command gets.
pub(crate) fn git(
    args: &[&str],
    elsewhere: bool,
    base: Option<&[String]>,
    git_dir_variable: Option<&str>,
    switched: &mut bool,
    mut sink: Sink<'_>,
) -> bool {
    // `base` plus Git's own `-C` folders; `None` once one of them is computed at run time.
    let mut dirs = base.map(<[String]>::to_vec);
    let mut chain = |path: &str| {
        if !crate::gitparse::literal_path(path) {
            dirs = None;
        } else if let Some(list) = dirs.as_mut() {
            list.push(path.to_owned());
        }
    };
    let mut away = elsewhere;
    let mut flagged = false;
    let mut i = 0;
    let mut git_dir = None;
    let mut work_tree = None;
    while let Some(a) = args.get(i) {
        match *a {
            // `-C .` is this folder, not another repository; holding it made an own-copy
            // `git -C . rebase main` wait for the user. Any other `-C` value still counts as elsewhere.
            "-C" if args
                .get(i + 1)
                .is_some_and(|v| matches!(*v, "." | "./" | ".\\")) =>
            {
                i += 2;
            }
            "--git-dir" | "--work-tree" => {
                let value = args.get(i + 1).copied().unwrap_or("");
                if *a == "--git-dir" {
                    git_dir = Some(value);
                } else {
                    work_tree = Some(value);
                }
                flagged = true;
                i += 2;
            }
            "-C" | "--namespace" => {
                if *a == "-C" {
                    chain(args.get(i + 1).copied().unwrap_or(""));
                }
                away = true;
                flagged = true;
                i += 2;
            }
            "-c" | "--config-env" => {
                config_option(args.get(i + 1).copied().unwrap_or(""), away, &mut sink);
                i += 2;
            }
            _ if a.starts_with("--config-env=") => {
                config_option(&a["--config-env=".len()..], away, &mut sink);
                i += 1;
            }
            _ if a.starts_with("-c") => {
                config_option(&a[2..], away, &mut sink);
                i += 1;
            }
            "--version" | "--help" | "-h" => return flagged,
            _ if a.starts_with("--git-dir=") => {
                git_dir = a.strip_prefix("--git-dir=");
                flagged = true;
                i += 1;
            }
            _ if a.starts_with("--work-tree=") => {
                work_tree = a.strip_prefix("--work-tree=");
                flagged = true;
                i += 1;
            }
            _ if a.starts_with("-C") => {
                chain(&a[2..]);
                away = true;
                flagged = true;
                i += 1;
            }
            _ if a.starts_with("--namespace=") => {
                away = true;
                flagged = true;
                i += 1;
            }
            _ if a.starts_with('-') => i += 1,
            _ => break,
        }
    }
    let Some(sub) = args.get(i).copied() else {
        return flagged;
    };
    let rest = &args[i + 1..];
    let start = sink.len();
    subcommand(sub, rest, away, switched, &mut sink);
    sink.paths(start, git_dir, work_tree);
    let (dirs, repo_dir) = named_repository(dirs, git_dir.or(git_dir_variable));
    sink.place(start, dirs.as_deref(), repo_dir);
    flagged
}

/// The folders and the repository a commit uses, given the repository `--git-dir`, else `GIT_DIR` (the option wins,
/// as in Git) names, read from the folder after the `-C`s. `--work-tree` and `GIT_WORK_TREE` alone only move the
/// working files: Git still finds the repository from the folder. A path computed at run time cannot be resolved
/// here: the operation keeps the reading of the folder the shell started in.
fn named_repository(
    dirs: Option<Vec<String>>,
    git_dir: Option<&str>,
) -> (Option<Vec<String>>, Option<&str>) {
    match git_dir {
        Some(path) if crate::gitparse::literal_path(path) => (dirs, Some(path)),
        Some(_) => (None, None),
        None => (dirs, None),
    }
}

/// A `-c key=value` / `--config-env key=VAR` option: an identity key sets the user's identity for this command.
fn config_option(option: &str, away: bool, sink: &mut Sink<'_>) {
    let key = option.split_once('=').map_or(option, |(key, _)| key);
    if crate::gitparse::identity_key(key) {
        sink.op(
            GitKind::Identity,
            format!(
                "git -c {} (the user's Git identity)",
                key.to_ascii_lowercase()
            ),
            away,
        );
    }
}

/// `git config ...` writing an identity key: `set <key> <value>`, `<key> <value>`, or `--add`/`--replace-all`/
/// `--unset[-all]` of one. Reads (`get`, `list`, `--get*`, `--list`, a key alone) are not writes.
fn config_sets_identity(rest: &[&str]) -> bool {
    const READS: [&str; 8] = [
        "--get",
        "--get-all",
        "--get-regexp",
        "--get-urlmatch",
        "--list",
        "-l",
        "--get-color",
        "--get-colorbool",
    ];
    if has(rest, &READS) {
        return false;
    }
    let pos = positionals(
        rest,
        &[
            "-f",
            "--file",
            "--blob",
            "--type",
            "--default",
            "--comment",
            "--value",
        ],
    );
    let (key, value) = match pos.first().copied() {
        Some("get" | "list" | "edit") => return false,
        Some("set" | "unset" | "rename-section" | "remove-section") => {
            (pos.get(1).copied(), pos.get(2).copied())
        }
        key => (key, pos.get(1).copied()),
    };
    let writes = value.is_some()
        || matches!(pos.first().copied(), Some("set" | "unset"))
        || has(rest, &["--add", "--replace-all", "--unset", "--unset-all"]);
    key.is_some_and(crate::gitparse::identity_key) && writes
}

fn has(rest: &[&str], flags: &[&str]) -> bool {
    rest.iter().any(|a| flags.contains(a))
}

/// A cluster of short flags (`-df`) contains one of `letters`.
fn short_flag(rest: &[&str], letters: &str) -> bool {
    rest.iter().any(|a| {
        a.len() > 1
            && a.starts_with('-')
            && !a.starts_with("--")
            && a[1..].chars().all(|c| c.is_ascii_alphabetic())
            && a[1..].chars().any(|c| letters.contains(c))
    })
}

fn positionals<'a>(rest: &[&'a str], with_value: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut skip = false;
    let mut options = true;
    for a in rest {
        if skip {
            skip = false;
            continue;
        }
        if options && *a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') {
            skip = with_value.contains(a);
            continue;
        }
        out.push(*a);
    }
    out
}

#[allow(clippy::too_many_lines)] // one match over git's subcommands reads best as one table
fn subcommand(sub: &str, rest: &[&str], away: bool, switched: &mut bool, sink: &mut Sink<'_>) {
    let first = rest.first().copied();
    match sub {
        "push" | "send-pack" | "http-push" => sink.op(GitKind::Deny, format!("git {sub}"), away),
        // A `src:dst` refspec writes the local branch `dst` (`git fetch
        // origin main:main`): a rewrite of that branch, held unless it is the session's own.
        "fetch" | "pull" => {
            sink.op(GitKind::Change, format!("git {sub}"), away);
            refspec_targets(rest, away, sink);
        }
        "lfs" if first == Some("push") => sink.op(GitKind::Deny, "git lfs push", away),
        "reset" => reset(rest, away, sink),
        "branch" => {
            let changes_others = has(rest, &["--delete", "--move", "--copy", "--force"])
                || short_flag(rest, "dDmMcCf");
            if changes_others {
                // Each branch it deletes, moves, copies onto or forces is
                // named, so the core holds it unless it is the session's own branch. A move names
                // its source separately from its destination so the record can follow an own rename.
                let all = positionals(rest, &["-u", "--set-upstream-to"]);
                if (has(rest, &["--move"]) || short_flag(rest, "mM"))
                    && !has(rest, &["--delete", "--copy"])
                    && !short_flag(rest, "dDcC")
                    && matches!(all.len(), 1 | 2)
                {
                    let from = (all.len() == 2).then(|| branch_name(all[0]));
                    sink.rename(away, from, all[all.len() - 1]);
                    // A later command must not use the ownership read taken before the rename.
                    *switched = true;
                    return;
                }
                // Delete and move change every name given; copy writes the last one (`-c old new`, `-c new`); force
                // alone writes the first (`git branch -f <b> <start>`: the start point is not changed).
                let names: Vec<&str> =
                    if has(rest, &["--delete", "--move"]) || short_flag(rest, "dDmM") {
                        all
                    } else if has(rest, &["--copy"]) || short_flag(rest, "cC") {
                        all.last().copied().into_iter().collect()
                    } else {
                        all.first().copied().into_iter().collect()
                    };
                let what = "git branch (delete, move, copy or force)";
                if names.is_empty() {
                    sink.op(GitKind::Own, what, away);
                }
                for name in names {
                    sink.named(GitKind::Own, what, away, branch_name(name), &[]);
                }
            }
        }
        "stash" => {
            if first == Some("branch") {
                // `git stash branch <name>` creates that branch and switches to it.
                *switched = true;
            }
            if matches!(first, Some("drop" | "clear")) {
                // Stashes are one list shared by every copy of the repository, so a drop
                // or clear can delete the user's saved work even from the agent's own copy. Held always: the
                // target is never the agent's branch.
                sink.named(
                    GitKind::Own,
                    "git stash drop/clear (deletes saved stashes; every copy shares them)",
                    away,
                    "refs/stash",
                    &[],
                );
            } else if !matches!(first, Some("list" | "show")) {
                sink.op(GitKind::Change, "git stash", away);
            }
        }
        "worktree" => {
            if matches!(first, Some("remove" | "move")) {
                // Removing or moving a copy (worktree) can delete or strand someone else's work; Vibe
                // Work removes its own copies after the user saw the file list. Held always.
                sink.named(
                    GitKind::Own,
                    format!(
                        "git worktree {} (removes or moves a copy)",
                        first.unwrap_or("")
                    ),
                    away,
                    "a worktree",
                    &[],
                );
            } else if first != Some("list") {
                sink.op(
                    GitKind::Change,
                    format!("git worktree {}", first.unwrap_or("")),
                    away,
                );
            }
            // `git worktree add -B <branch>` resets that branch.
            if first == Some("add") {
                let flags = switch_flags(&rest[1..], 'b', 'B', false);
                if flags.effect == BranchEffect::Resets {
                    named_branch(
                        sink,
                        "git worktree add -B (resets a branch)",
                        away,
                        flags.value.as_deref(),
                    );
                }
            }
        }
        "rebase" => {
            let pos = positionals(
                rest,
                &[
                    "--onto",
                    "-C",
                    "--empty",
                    "--whitespace",
                    "-s",
                    "--strategy",
                    "-X",
                    "--strategy-option",
                    "-x",
                    "--exec",
                ],
            );
            // `git rebase <upstream> <branch>` (or `--root <branch>`) first switches to `<branch>` and rewrites it.
            let target = if has(rest, &["--root"]) {
                pos.first()
            } else {
                pos.get(1)
            };
            // a rebase rewrites a branch; the branch it names
            // is kept, so a rebase of another branch is held even from the own copy branch.
            match target {
                Some(branch) => {
                    *switched = true;
                    sink.named(GitKind::Own, "git rebase", away, branch_name(branch), &[]);
                }
                None => sink.op(GitKind::Own, "git rebase", away),
            }
        }
        "checkout" => checkout(rest, away, switched, sink),
        "switch" => switch(rest, away, switched, sink),
        "update-ref" => update_ref(rest, away, sink),
        "symbolic-ref" => {
            let pos = positionals(rest, &["-m"]);
            if pos.len() >= 2 || has(rest, &["-d", "--delete"]) {
                if pos.first() == Some(&"HEAD") {
                    // `git symbolic-ref HEAD refs/heads/<b>` switches the branch.
                    *switched = true;
                }
                // Pointing HEAD (or a branch) elsewhere without updating the files leaves
                // a folder half-switched; the agent has `git switch` for ordinary use. Held always.
                sink.named(
                    GitKind::Own,
                    "git symbolic-ref (points HEAD or a branch elsewhere)",
                    away,
                    "a symbolic ref",
                    &[],
                );
            }
        }
        "submodule" => sink.op(GitKind::Change, "git submodule", away),
        // A new repository: its first commit needs the person's name and email (`GitScan::needs_identity`).
        "init" => sink.op(GitKind::Change, "git init", away),
        // These ordinary local changes need no special reader or dialog.
        "commit"
            if rest
                .iter()
                .any(|a| *a == "--author" || a.starts_with("--author=")) =>
        {
            sink.op(
                GitKind::Identity,
                "git commit --author (the user's Git identity)",
                away,
            );
        }
        "commit" | "cherry-pick" | "revert" | "am" | "merge" | "remote" | "lfs" | "reflog"
        | "tag" | "clean" | "filter-branch" | "filter-repo" | "fast-import" | "receive-pack"
        | "replace" => sink.op(GitKind::Change, format!("git {sub}"), away),
        "config" if config_sets_identity(rest) => sink.op(
            GitKind::Identity,
            "git config (the user's Git identity)",
            away,
        ),
        "config" => sink.op(GitKind::Change, "git config", away),
        // The user's stored credentials must never reach the agent.
        _ if sub.starts_with("credential") => {
            sink.op(
                GitKind::Credential,
                format!("git {sub} (your stored git credentials)"),
                away,
            );
        }
        _ if sub.starts_with('-') => {}
        _ => {} // Unknown command names and aliases are outside the pure guardrail.
    }
}

/// Local help/version needs no account. Other commands reach the core, which knows the opt-in.
pub(crate) fn gh(args: &[&str], mut sink: Sink<'_>) {
    let text = format!("gh {}", args.join(" "));
    // The words without redirects (`2>/dev/null`, `> out.txt`): they name the command; a redirect is never one.
    let mut words: Option<Vec<String>> = None;
    if !text.contains('`') && !text.contains("$(") {
        let parsed = crate::killparse_shell::segments(&text);
        if parsed.len() == 1 {
            let plain: Vec<String> = parsed[0]
                .words
                .iter()
                .skip(1)
                .map(|w| w.text.clone())
                .collect();
            if vw_gh_broker::entry::local_command(&plain) {
                return;
            }
            words = Some(plain);
        }
    }
    let plain: Vec<&str> = words
        .as_ref()
        .map_or_else(|| args.to_vec(), |w| w.iter().map(String::as_str).collect());
    let pos = positionals(&plain, &["-R", "--repo", "--hostname", "-h"]);
    let group = pos.first().copied().unwrap_or("");
    let action = pos.get(1).copied().unwrap_or("");
    // Fail closed so the user's GitHub token never reaches the agent.
    if group == "auth" {
        sink.op(
            GitKind::Credential,
            format!("gh auth {action} (prints your GitHub token)"),
            false,
        );
        return;
    }
    let what = match (group, action) {
        ("pr", "create") => "gh pr create (the Create PR button does this for the user)".to_owned(),
        // A bare `gh` still names the CLI after "gh " (`GitScan::forge_write` matches that prefix).
        ("", _) => "gh (the GitHub CLI)".to_owned(),
        _ => format!("gh {group} {action}").trim().to_owned(),
    };
    sink.op(GitKind::Deny, what, false);
}
