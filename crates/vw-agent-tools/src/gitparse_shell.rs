//! Shell readings and Git repository environment used by the command identity check.
//! Depends on the operation types in `gitparse` and the shared command segment tokenizer.

use super::defs::{defines_function, separate_parens_define};
use super::{
    GitKind, GitScan, NestedMode, PendingScript, ScriptContext, Sink, assigns_identity, cd_target,
    literal_path, makes_commits,
};
use crate::command_segments::{EnvEdit, command_words_edits, executable_name, segments};

/// How a shell reads and sets environment variables, which decides what `GIT_DIR` a command is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shell {
    /// Bash and other POSIX shells, reading exactly what they export: variable names are case-sensitive, a plain
    /// assignment (`GIT_DIR=x;`) is only a shell variable until `export` (or `declare -x`) hands it on, `set NAME=value`
    /// only changes the positional arguments, and `$env:NAME=value` is no assignment.
    Posix,
    /// The same shell started by a program that already exported `GIT_DIR`: then a plain assignment, and `declare`,
    /// `typeset` or `readonly` without `-x`, change the exported value too.
    PosixInherited,
    /// cmd and PowerShell: names are read without regard to case, and `set NAME=value` and `$env:NAME=value` assign.
    Windows,
}

/// Which of the [`readings`] each check pass reads, and as which shell: the literal and the Bash reading as a POSIX
/// shell, the Windows reading as cmd and PowerShell. A command whose shell is not known is checked as each shell would
/// run it (a pass that finds another repository adds it): more checks, never fewer.
pub(super) const READING_PASSES: [(usize, Shell); 5] = [
    (0, Shell::Posix),
    (1, Shell::Posix),
    (2, Shell::Windows),
    (0, Shell::PosixInherited),
    (1, Shell::PosixInherited),
];

impl Shell {
    /// True when `name` is the `GIT_DIR` variable in this shell.
    fn is_git_dir(self, name: &str) -> bool {
        match self {
            Self::Posix | Self::PosixInherited => name == GIT_DIR,
            Self::Windows => name.eq_ignore_ascii_case(GIT_DIR),
        }
    }

    /// True for the verbs that set the shell variable's value even when they do not export it.
    fn assigns_without_export(verb: &str) -> bool {
        matches!(verb, "export" | "declare" | "typeset" | "readonly")
    }

    /// True when the command `verb args` gives the commands after it the `GIT_DIR` it assigns. `exported`: the
    /// variable is already exported, so any assignment updates what the commands get.
    fn exports(self, verb: &str, args: &[&str], exported: bool) -> bool {
        let inherited = self != Self::Posix;
        match verb {
            "export" => true,
            "declare" | "typeset" => {
                inherited
                    || exported
                    || args.iter().any(|arg| {
                        arg.starts_with('-') && !arg.starts_with("--") && arg.contains('x')
                    })
            }
            "readonly" => inherited || exported,
            "set" => self == Self::Windows,
            _ => false,
        }
    }
}

/// Unquoted literal words, plus the dequoted words as Bash and Windows shells read them.
pub(crate) fn readings(command: &str) -> [Vec<Vec<String>>; 3] {
    let dequoted = |parsed: Vec<crate::killparse_shell::Segment>| {
        parsed
            .into_iter()
            .map(|segment| segment.words.into_iter().map(|word| word.text).collect())
            .collect()
    };
    [
        segments(command)
            .into_iter()
            // A literal reading cannot resolve quoted arguments; the shell readings below can. A quoted `cd` stays as
            // a `cd` to an unreadable folder, and a quoted `GIT_DIR` assignment as one to an unreadable repository,
            // so a command after it is not taken to run in the folder or repository before it.
            .flat_map(|segment| {
                if !segment.iter().any(|word| word.contains(['"', '\''])) {
                    return vec![segment.into_iter().map(str::to_owned).collect()];
                }
                if matches!(segment.first(), Some(&("cd" | "pushd" | "popd"))) {
                    return vec![vec![segment[0].to_owned(), "$".to_owned()]];
                }
                let mut kept = Vec::new();
                if segment
                    .iter()
                    .any(|word| word.to_ascii_uppercase().contains(GIT_DIR))
                {
                    kept.push(vec!["export".to_owned(), format!("{GIT_DIR}=$")]);
                }
                // A one-line definition (`f() { GIT_DIR=x "$g" commit; }`) has quotes in its body, so the segment is
                // dropped; the dequoted readings split the name from its parentheses at `(`. Keep the name and `()`
                // too, which is all the definition check reads, so the body is still held as an unread script.
                // The header itself must be unquoted (`"[guid]::NewGuid() { x }"` is a string); its body may be quoted.
                kept.extend(definition_header(&segment));
                kept
            })
            .collect(),
        dequoted(crate::killparse_shell::segments(command)),
        dequoted(crate::killparse_shell::windows_segments(command)),
    ]
}

pub(super) fn scan_reading<'a>(
    reading: impl Iterator<Item = Vec<&'a str>>,
    shell: Shell,
    initial: Option<&ScriptContext>,
    scripts: &mut Vec<PendingScript>,
    defs: bool,
) -> GitScan {
    let mut out = GitScan::default();
    let mut elsewhere = initial.is_some_and(|state| state.elsewhere);
    // Where the shell stands after the `cd`s so far; `None` once one cannot be read literally.
    let mut dirs: Option<Vec<String>> =
        initial.map_or_else(|| Some(Vec::new()), |state| state.dirs.clone());
    // The `GIT_DIR` the shell holds for the commands that follow (`export`, a bare assignment, `$env:`, cmd's `set`).
    let mut held_git_dir =
        initial.map_or_else(GitDirVar::default, |state| state.held_git_dir.clone());
    for segment in reading.flat_map(|segment| compound_starts(&segment)) {
        if assigns_identity(&segment) {
            out.mentions = true;
            Sink(&mut out).op(
                GitKind::Identity,
                "GIT_AUTHOR_* / GIT_COMMITTER_* (the user's Git identity)",
                elsewhere,
            );
        }
        let mut edits = Vec::new();
        let words = command_words_edits(&segment, &mut edits);
        out.identity_uncertain |= edits
            .iter()
            .any(|edit| matches!(edit, EnvEdit::Set(word) if git_config_setting(word)));
        // The folder this command runs in: the shell's, then an `env -C` before it (for this command only).
        let (command_dirs, env_chdir) = env_chdirs(dirs.as_ref(), &edits);
        let Some((&name, args)) = words.split_first() else {
            // Assignments alone are shell variables: the commands that follow get one only when the variable was
            // exported before (earlier here, or by the program that started the shell).
            if let Some(value) = edits.iter().rev().find_map(|edit| match *edit {
                EnvEdit::Set(word) => git_dir_value(word, shell),
                EnvEdit::Unset(_) | EnvEdit::Clear | EnvEdit::Chdir(_) => None,
            }) {
                held_git_dir.value = Some(value.to_owned());
                // Handed on when it already was, or when this reading takes an assignment for an export.
                held_git_dir.exported |= shell != Shell::Posix;
            }
            continue;
        };
        let (uncertain, opaque) = same_shell_uncertainty(name, args, shell, defs);
        out.identity_uncertain |= uncertain;
        out.opaque_commit_possible |= opaque;
        hold_git_dir(&mut held_git_dir, name, args, shell);
        doubt_git_dir(&mut held_git_dir, name, args, &edits, shell, defs);
        out.identity_uncertain |= held_git_dir.unsure;
        let git_dir_variable = command_git_dir(held_git_dir.exported_value(), &edits, shell);
        let others = held_git_dir.others(git_dir_variable, &edits, shell);
        if matches!(name, "cd" | "pushd" | "popd") {
            elsewhere = true;
            match (name, cd_target(args), dirs.as_mut()) {
                ("cd", Some(path), Some(chain)) => chain.push(path.to_owned()),
                _ => dirs = None,
            }
            continue;
        }
        let name = executable_name(name).to_ascii_lowercase();
        if let Some(script) = nested_identity_script(&name, args) {
            scripts.push(PendingScript {
                command: script,
                mode: NestedMode::Identity,
                real_bash: false,
                context: Some(script_context(
                    &held_git_dir,
                    git_dir_variable,
                    &edits,
                    shell,
                    command_dirs.clone(),
                    elsewhere || env_chdir,
                )),
            });
        }
        // Windows shells: `cmd /c …` (Git Bash writes `cmd //c`) and PowerShell run command text, the natural Windows
        // form of a wrapped credential read. Text PowerShell takes from elsewhere is held for the user.
        let shell = crate::windows_shell::command_text(&name, args);
        for script in shell.scripts {
            scripts.push(PendingScript {
                command: script,
                mode: NestedMode::Credentials,
                context: None,
                real_bash: false,
            });
        }
        if let Some(why) = shell.unreadable {
            out.mentions = true;
            Sink(&mut out).op(GitKind::Unread, format!("PowerShell ({why})"), elsewhere);
        }
        let mut switched = false;
        let git_words: Option<Vec<&str>> = if name == "git" {
            Some(args.to_vec())
        } else {
            name.strip_prefix("git-")
                .map(|sub| std::iter::once(sub).chain(args.iter().copied()).collect())
        };
        if let Some(words) = git_words {
            out.mentions = true;
            let at = GitCall {
                elsewhere: elsewhere || env_chdir,
                dirs: command_dirs.as_deref(),
            };
            read_git(&mut out, &words, &at, git_dir_variable, &mut switched);
            read_other_repositories(&mut out, &words, &at, &others);
        } else if name == "gh" {
            out.mentions = true;
            crate::gitparse_cmds::gh(args, Sink(&mut out));
        }
        elsewhere |= switched;
    }
    out
}

/// Same-shell code and export changes can alter where Git reads its identity after a literal command has been
/// scanned. An unread script, function or alias can also contain a commit with no visible `git` command word.
/// Accepted limits: `printf -v` / `read` writes to `GIT_DIR`, and EXIT / DEBUG traps with hidden commits.
fn same_shell_uncertainty(name: &str, args: &[&str], shell: Shell, defs: bool) -> (bool, bool) {
    let mut verb = executable_name(name).to_ascii_lowercase();
    let mut rest = args;
    while matches!(verb.as_str(), "builtin" | "command" | "time" | "!") {
        let timed = verb == "time";
        let Some((&next, tail)) = rest.split_first() else {
            break;
        };
        verb = executable_name(next).to_ascii_lowercase();
        rest = tail;
        // `time -p -- f() { ...; }`: the options of `time` are not the command.
        while timed && (verb.starts_with('-') || verb == "--") {
            let Some((&next, tail)) = rest.split_first() else {
                break;
            };
            verb = executable_name(next).to_ascii_lowercase();
            rest = tail;
        }
    }
    let opaque = matches!(
        verb.as_str(),
        "eval" | "source" | "." | "alias" | "function"
    ) || (shell == Shell::Windows && verb == "filter")
        || defines_function(&verb, shell, defs)
        || (rest.first() == Some(&"()") && separate_parens_define(shell, defs));
    let changes_export = match verb.as_str() {
        "set" => sets_allexport(rest),
        "unset" => rest.iter().any(|word| identity_setting(word)),
        "export" => {
            rest.iter().any(|word| git_config_setting(word))
                || rest.iter().any(|word| {
                    word.starts_with('-') && !word.starts_with("--") && word.contains('n')
                }) && rest.iter().any(|word| identity_setting(word))
        }
        "declare" | "typeset" => {
            rest.iter().any(|word| git_config_setting(word))
                || rest
                    .iter()
                    .any(|word| word.starts_with('+') && word.contains('x'))
                    && rest.iter().any(|word| identity_setting(word))
        }
        "readonly" => rest.iter().any(|word| git_config_setting(word)),
        _ => false,
    };
    (opaque || changes_export, opaque)
}

fn git_config_setting(word: &str) -> bool {
    let name = word.split_once('=').map_or(word, |(name, _)| name);
    name.to_ascii_uppercase().starts_with("GIT_CONFIG_")
}

/// Variables that can name the repository or alter the Git config and home locations used for a commit's identity.
fn identity_setting(word: &str) -> bool {
    let name = word.split_once('=').map_or(word, |(name, _)| name);
    if name.contains(['$', '`', '%']) {
        return true;
    }
    let name = name.to_ascii_uppercase();
    matches!(
        name.as_str(),
        "GIT_DIR" | "GIT_WORK_TREE" | "HOME" | "XDG_CONFIG_HOME"
    ) || name.starts_with("GIT_CONFIG")
}

/// Literal command text run by a nested POSIX shell or by the current shell's `eval` builtin.
fn nested_identity_script(name: &str, args: &[&str]) -> Option<String> {
    match name {
        "bash" | "sh" | "dash" | "zsh" | "ksh" | "mksh" | "ash" => {
            shell_c_script(args).map(str::to_owned)
        }
        "eval" if !args.is_empty() => Some(args.join(" ")),
        _ => None,
    }
}

/// The literal script given to a POSIX shell's `-c` option, including an option cluster such as `-ec`.
fn shell_c_script<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        if *arg == "--" || !arg.starts_with('-') {
            break;
        }
        if matches!(*arg, "-o" | "-O") {
            at += 2;
            continue;
        }
        if !arg.starts_with("--") && arg.contains('c') {
            return args.get(at + 1).copied();
        }
        at += 1;
    }
    None
}

/// A child shell inherits the effective environment of its launching command. An explicit assignment or `env -i` /
/// `-u GIT_DIR` settles its value; otherwise an uncertain outer shell keeps every candidate for the inner commit.
fn script_context(
    held: &GitDirVar,
    effective: Option<&str>,
    edits: &[EnvEdit<'_>],
    shell: Shell,
    dirs: Option<Vec<String>>,
    elsewhere: bool,
) -> ScriptContext {
    let mut inherited = held.clone();
    if edits_git_dir(edits, shell) {
        inherited.unsure = false;
        inherited.maybe.clear();
    }
    inherited.value = effective.map(str::to_owned);
    inherited.exported = effective.is_some();
    ScriptContext {
        dirs,
        held_git_dir: inherited,
        elsewhere,
    }
}

/// A leading compound keyword is shell syntax, not the command word. Read it for shell uncertainty, then read the
/// command after it as another start. The literal reading keeps braces and parentheses in the same segment.
fn compound_starts<'a>(segment: &[&'a str]) -> Vec<Vec<&'a str>> {
    let mut rest = segment;
    let mut starts = Vec::new();
    while let Some((&word, tail)) = rest.split_first() {
        if !COMPOUND_WORDS.contains(&word) {
            break;
        }
        starts.push(vec![word]);
        rest = tail;
    }
    if !rest.is_empty() {
        starts.push(rest.to_vec());
    }
    starts
}

/// The environment variable that names the repository Git uses (compared as the [`Shell`] compares names).
const GIT_DIR: &str = "GIT_DIR";

/// The folders a command runs in when its `env` wrapper changes the folder (`env -C DIR`): the shell's `dirs` and then
/// each literal `DIR`; `None` once one cannot be read literally. The second value says whether `env` changed it.
fn env_chdirs(dirs: Option<&Vec<String>>, edits: &[EnvEdit<'_>]) -> (Option<Vec<String>>, bool) {
    let mut now = dirs.cloned();
    let mut changed = false;
    for edit in edits {
        if let EnvEdit::Chdir(path) = *edit {
            changed = true;
            match now.as_mut() {
                Some(list) if literal_path(path) => list.push(path.to_owned()),
                _ => now = None,
            }
        }
    }
    (now, changed)
}

/// The `GIT_DIR` one command gets: the one the shell holds, then the command's own assignments and its `env` wrapper's
/// `-u`/`-i` options, in the order they apply. The wrapper's changes are for this command only.
fn command_git_dir<'a>(
    held: Option<&'a str>,
    edits: &[EnvEdit<'a>],
    shell: Shell,
) -> Option<&'a str> {
    let mut current = held;
    for edit in edits {
        match *edit {
            EnvEdit::Set(word) => {
                if let Some(value) = git_dir_value(word, shell) {
                    current = Some(value);
                }
            }
            EnvEdit::Unset(name) => {
                if shell.is_git_dir(name) {
                    current = None;
                }
            }
            EnvEdit::Clear => current = None,
            EnvEdit::Chdir(_) => {}
        }
    }
    current
}

/// The shell's `GIT_DIR`: its value, and whether the value is handed to the commands that follow (the export flag). The
/// two change separately: `export -n` and `declare +x` clear only the flag, and a bare `export GIT_DIR` or
/// `declare -x GIT_DIR` sets it again for the value the shell kept.
///
/// What the shell does with it beyond that is not always followed exactly (see [`doubt_git_dir`]): once a segment did
/// something to `GIT_DIR` that the model does not read, `unsure` is set and every literal value that segment could have
/// left in it is kept in `maybe`.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct GitDirVar {
    value: Option<String>,
    exported: bool,
    /// A segment touched `GIT_DIR`, or the shell's export behavior, in a way the model above does not follow.
    unsure: bool,
    /// The literal values such segments could have left in `GIT_DIR`.
    maybe: Vec<String>,
}

impl GitDirVar {
    /// The value commands get, when the shell hands it on.
    fn exported_value(&self) -> Option<&str> {
        self.value.as_deref().filter(|_| self.exported)
    }

    /// The other repositories a Git command may use besides the one `exact` names, once the shell is `unsure`: the
    /// folder's own (no `GIT_DIR`), the value the shell holds (exported or not) and every value `maybe` holds.
    /// The guard's rule is to ask more, never less: the identity check reads each of them.
    fn others(
        &self,
        exact: Option<&str>,
        edits: &[EnvEdit<'_>],
        shell: Shell,
    ) -> Vec<Option<String>> {
        // The command's own `GIT_DIR=`, `env -u GIT_DIR` or `env -i` settles what it gets whatever the shell holds.
        if !self.unsure || edits_git_dir(edits, shell) {
            return Vec::new();
        }
        let mut all = vec![None];
        all.extend(self.value.iter().cloned().map(Some));
        all.extend(self.maybe.iter().cloned().map(Some));
        let mut out: Vec<Option<String>> = Vec::new();
        for candidate in all {
            if candidate.as_deref() != exact && !out.contains(&candidate) {
                out.push(candidate);
            }
        }
        out
    }
}

/// Updates the `GIT_DIR` the shell holds after the command `name args`: `export` and its kin set the value and (see
/// [`Shell::exports`]) the export flag, `export -n` / `declare +x` clear the flag, a bare `export GIT_DIR` /
/// `declare -x GIT_DIR` set it again, `unset` forgets the variable, and in the Windows shells cmd's `set` and PowerShell's
/// `$env:` assignment set both. A POSIX shell reads `export`, `unset` and the variable name case-sensitively and has
/// no `$env:`.
fn hold_git_dir(var: &mut GitDirVar, name: &str, args: &[&str], shell: Shell) {
    let verb = match shell {
        Shell::Posix | Shell::PosixInherited => name.to_owned(),
        Shell::Windows => name.to_ascii_lowercase(),
    };
    if let Some(value) = git_dir_value(name, shell) {
        var.value = Some(value.to_owned());
        var.exported = true;
        return;
    }
    if verb == "unset" && args.iter().any(|arg| shell.is_git_dir(arg)) {
        var.value = None;
        var.exported = false;
        return;
    }
    let assigned = args
        .iter()
        .rev()
        .find_map(|word| git_dir_value(word, shell));
    if unexports_git_dir(&verb, args, shell) {
        if let Some(value) = assigned {
            var.value = Some(value.to_owned());
        }
        var.exported = false;
    } else if let Some(value) = assigned {
        let exports = shell.exports(&verb, args, var.exported);
        if exports || Shell::assigns_without_export(&verb) {
            var.value = Some(value.to_owned());
        }
        var.exported |= exports;
    } else if reexports_git_dir(&verb, args, shell) {
        var.exported = var.value.is_some();
    }
}

/// True for a bare `export GIT_DIR` and `declare -x GIT_DIR` / `typeset -x GIT_DIR` (no value given): they hand the
/// value the shell kept to the commands that follow again.
fn reexports_git_dir(verb: &str, args: &[&str], shell: Shell) -> bool {
    let sets_flag = match verb {
        "export" => true,
        "declare" | "typeset" => args
            .iter()
            .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains('x')),
        _ => false,
    };
    sets_flag && args.iter().any(|arg| shell.is_git_dir(arg))
}

/// True for `export -n GIT_DIR[=value]` and `declare +x GIT_DIR` / `typeset +x GIT_DIR`: they take the variable out of the
/// environment of the commands that follow (it stays a shell variable).
fn unexports_git_dir(verb: &str, args: &[&str], shell: Shell) -> bool {
    let removes = match verb {
        "export" => args
            .iter()
            .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains('n')),
        "declare" | "typeset" => args
            .iter()
            .any(|arg| arg.starts_with('+') && arg.contains('x')),
        _ => false,
    };
    removes
        && args.iter().any(|arg| {
            let name = arg.split_once('=').map_or(*arg, |(name, _)| name);
            shell.is_git_dir(name)
        })
}

/// Builtins that keep a leading `GIT_DIR=value` after the command (`GIT_DIR=C export GIT_DIR` leaves C exported, while
/// `GIT_DIR=C declare GIT_DIR` does not; probed with Bash): which one depends on the builtin and the shell's mode, so
/// the exact reading does not follow it.
const KEEPS_LEADING_ASSIGNMENTS: [&str; 9] = [
    "export", "declare", "typeset", "readonly", "local", "eval", "source", ".", "builtin",
];

/// First words of a compound command or a function definition: what follows may or may not run, and a function body
/// runs only when the function is called, so the exact reading of the words after them is not reliable.
/// The words of a one-line definition up to and including its `()` (`f()`, or `f` `()`), found after any run of leading
/// compound words, parentheses and `time` with its options (`time -p -- f() {`, `! time f() {`, `then ( f() {`). The `()`
/// must lie outside quotes (`"f"() {` is a definition for the shells that accept a quoted name; the string
/// `"[guid]::NewGuid() { x }"` is not), judged by balanced quotes before it.
fn definition_header(segment: &[&str]) -> Option<Vec<String>> {
    let mut lead = 0;
    let mut after_time = false;
    while let Some(word) = segment.get(lead) {
        let skip = if (COMPOUND_WORDS.contains(word) && *word != "function")
            || word.chars().all(|c| c == '(')
        {
            true
        } else if *word == "time" {
            after_time = true;
            true
        } else {
            after_time && (word.starts_with('-') || *word == "--")
        };
        if !skip {
            break;
        }
        lead += 1;
    }
    let words = &segment[lead..];
    let at = words.iter().take(2).position(|word| word.contains("()"))?;
    let header = &words[..=at];
    let last = header[at];
    let before = &last[..last.find("()")?];
    let balanced = |quote: char| before.matches(quote).count().is_multiple_of(2);
    if header.iter().any(|word| word.contains('\\')) || !balanced('"') || !balanced('\'') {
        return None;
    }
    Some(
        header
            .iter()
            .map(|word| {
                if word.starts_with("()") {
                    (*word).to_owned()
                } else {
                    word.trim_start_matches('(').to_owned()
                }
            })
            .collect(),
    )
}

const COMPOUND_WORDS: [&str; 15] = [
    "{", "}", "(", ")", "!", "if", "then", "else", "elif", "while", "until", "do", "for", "case",
    "function",
];

/// Notes that the shell may hand Git commands a `GIT_DIR` the exact reading ([`hold_git_dir`]) does not follow.
///
/// Rather than model every shell form one by one, the guard's own rule applies: ask more, never less. When the segment
/// `name args` (with its leading `edits`) is such a form, the shell is marked `unsure` and each literal value the
/// segment could have left in `GIT_DIR` is remembered (`maybe`); every Git command after it is then also read in the
/// folder's own repository and in each of those (see [`GitDirVar::others`]). The forms:
/// - a leading `GIT_DIR=value` before a builtin that may keep it (`GIT_DIR=C export GIT_DIR`, `declare -x`, `readonly`);
/// - text the shell runs or reads (`eval`, `source`, `.`, `builtin`): the values written in it, if any;
/// - `set -a` / `set -o allexport`: every assignment after it is exported;
/// - a compound command or a function definition (`f() { export GIT_DIR=C; }`, `then export GIT_DIR=C`).
///
/// A leading assignment before an ordinary program, and before Git itself, is for that command only: not a form.
fn doubt_git_dir(
    var: &mut GitDirVar,
    name: &str,
    args: &[&str],
    edits: &[EnvEdit<'_>],
    shell: Shell,
    defs: bool,
) {
    let program = executable_name(name).to_ascii_lowercase();
    if program == "git" || program.starts_with("git-") {
        return;
    }
    let verb = match shell {
        Shell::Posix | Shell::PosixInherited => name.to_owned(),
        Shell::Windows => program,
    };
    let mut written: Vec<String> = Vec::new();
    let mut unsure = false;
    if KEEPS_LEADING_ASSIGNMENTS.contains(&verb.as_str()) {
        for edit in edits {
            if let EnvEdit::Set(word) = *edit
                && let Some(value) = git_dir_value(word, shell)
            {
                written.push(value.to_owned());
                unsure = true;
            }
        }
    }
    if matches!(verb.as_str(), "eval" | "source" | "." | "builtin")
        || (shell == Shell::Windows && verb == "filter")
        || defines_function(&verb, shell, defs)
        || (args.first() == Some(&"()") && separate_parens_define(shell, defs))
        || COMPOUND_WORDS.contains(&verb.as_str())
    {
        written.extend(written_git_dirs(args));
        unsure = true;
    }
    if verb == "set" && sets_allexport(args) {
        unsure = true;
    }
    if unsure {
        var.unsure = true;
        for value in written {
            if !var.maybe.contains(&value) {
                var.maybe.push(value);
            }
        }
    }
}

/// True for `set -a`, `set -o allexport` and the like (a cluster such as `-eua` too, or `+a`): from there on Bash
/// exports every variable assigned, so a plain `GIT_DIR=value` reaches the commands that follow.
fn sets_allexport(args: &[&str]) -> bool {
    args.iter()
        .take_while(|arg| **arg != "--")
        .any(|arg| *arg == "allexport" || (arg.starts_with(['-', '+']) && arg[1..].contains('a')))
}

/// The literal values of every `GIT_DIR=value` written in `words` (a script text, an `eval` argument, a function
/// body), the variable name read as `Shell::Windows` reads names: without regard to case. A value ends at a space or
/// shell punctuation; quotes around it are dropped.
fn written_git_dirs(words: &[&str]) -> Vec<String> {
    const NEEDLE: &str = "git_dir=";
    let mut found = Vec::new();
    for word in words {
        let lower = word.to_ascii_lowercase();
        let mut from = 0;
        while let Some(at) = lower[from..].find(NEEDLE) {
            let name_at = from + at;
            let value_at = name_at + NEEDLE.len();
            from = value_at;
            // `MY_GIT_DIR=x` is another variable.
            if lower[..name_at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                continue;
            }
            let value = word[value_at..].trim_start_matches(['"', '\'']);
            let end = value
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, ';' | '&' | '|' | '"' | '\'' | ')' | '}')
                })
                .unwrap_or(value.len());
            if end > 0 {
                found.push(value[..end].to_owned());
            }
        }
    }
    found
}

/// True when the command's own leading assignments and `env` options settle its `GIT_DIR` (a `GIT_DIR=value`, `-u
/// GIT_DIR` or `-i`): whatever the shell holds does not reach it.
fn edits_git_dir(edits: &[EnvEdit<'_>], shell: Shell) -> bool {
    edits.iter().any(|edit| match *edit {
        EnvEdit::Set(word) => git_dir_value(word, shell).is_some(),
        EnvEdit::Unset(name) => shell.is_git_dir(name),
        EnvEdit::Clear => true,
        EnvEdit::Chdir(_) => false,
    })
}

/// Where a Git command runs: whether a global option or `env -C` moved it elsewhere, and the folders it moved through.
struct GitCall<'a> {
    elsewhere: bool,
    dirs: Option<&'a [String]>,
}

/// Reads one Git command (`words` after `git`) with the `GIT_DIR` the shell hands it.
fn read_git(
    out: &mut GitScan,
    words: &[&str],
    at: &GitCall<'_>,
    git_dir: Option<&str>,
    switched: &mut bool,
) {
    crate::gitparse_cmds::git(words, at.elsewhere, at.dirs, git_dir, switched, Sink(out));
}

/// Reads the Git command `words` once more for each repository of `others` (see [`GitDirVar::others`]), as if the shell
/// handed it that `GIT_DIR` (`None`: none, the folder's own repository). Only the commit-making operations are kept:
/// the identity check is what reads the repository a command uses.
fn read_other_repositories(
    out: &mut GitScan,
    words: &[&str],
    at: &GitCall<'_>,
    others: &[Option<String>],
) {
    for other in others {
        let mut scratch = GitScan::default();
        read_git(&mut scratch, words, at, other.as_deref(), &mut false);
        out.ops
            .extend(scratch.ops.into_iter().filter(makes_commits));
    }
}

/// The value of a `GIT_DIR=value` word (in the Windows shells also PowerShell's `$env:GIT_DIR=value`).
fn git_dir_value(word: &str, shell: Shell) -> Option<&str> {
    let word = match shell {
        Shell::Posix | Shell::PosixInherited => word,
        Shell::Windows => word
            .get(..5)
            .filter(|prefix| prefix.eq_ignore_ascii_case("$env:"))
            .map_or(word, |_| &word[5..]),
    };
    let (name, value) = word.split_once('=')?;
    shell.is_git_dir(name).then_some(value)
}
