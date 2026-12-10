//! Literal command segments shared by the Git and process guardrails.
//! Depends on no shell parser. Called by `gitparse` and `killparse`.
//!
//! Separators inside quotes are data. Substitutions, here-documents and scripts are not interpreted
//! as nested command languages; the other shell readings cover executable names and argument quoting.

/// Split at unquoted `;`, `&&`, `||`, `|` and newlines, then split each piece on whitespace.
#[must_use]
pub fn segments(command: &str) -> Vec<Vec<&str>> {
    let bytes = command.as_bytes();
    let mut start = 0;
    let mut parts = Vec::new();
    let mut at = 0;
    let mut quote = None;
    while at < bytes.len() {
        if matches!(bytes[at], b'\'' | b'"') && (quote.is_none() || quote == Some(bytes[at])) {
            quote = if quote.is_none() {
                Some(bytes[at])
            } else {
                None
            };
            at += 1;
            continue;
        }
        if bytes[at] == b'\\' && quote != Some(b'\'') {
            at += 2;
            continue;
        }
        if quote.is_some() {
            at += 1;
            continue;
        }
        let step = match bytes[at] {
            b';' | b'\n' | b'|' => {
                if bytes[at] == b'|' && bytes.get(at + 1) == Some(&b'|') {
                    2
                } else {
                    1
                }
            }
            b'&' if bytes.get(at + 1) == Some(&b'&') => 2,
            _ => {
                at += 1;
                continue;
            }
        };
        parts.push(command[start..at].split_whitespace().collect());
        at += step;
        start = at;
    }
    parts.push(command[start..].split_whitespace().collect());
    parts
}

/// The literal executable basename, including a Windows `.exe` suffix.
/// This does not remove quotes or expand variables.
#[must_use]
pub fn executable_name(word: &str) -> &str {
    let basename = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let suffix = basename.get(basename.len().saturating_sub(4)..);
    if suffix.is_some_and(|s| s.eq_ignore_ascii_case(".exe")) {
        &basename[..basename.len() - 4]
    } else {
        basename
    }
}

/// Skip plain assignments and the small set of wrappers that pass through a command name.
/// An option or value consumed by a wrapper is not itself a command.
#[must_use]
pub fn command_words<'a>(words: &'a [&'a str]) -> &'a [&'a str] {
    command_words_env(words, &mut Vec::new())
}

/// [`command_words`] that also collects, in order, the `NAME=value` words it skipped: leading assignments and the ones
/// an `env` wrapper takes (`env GIT_DIR=x git ...`), so a caller can read the environment the command gets.
#[must_use]
pub fn command_words_env<'a>(words: &'a [&'a str], env: &mut Vec<&'a str>) -> &'a [&'a str] {
    let mut edits = Vec::new();
    let rest = command_words_edits(words, &mut edits);
    env.extend(edits.into_iter().filter_map(|edit| match edit {
        EnvEdit::Set(word) => Some(word),
        EnvEdit::Unset(_) | EnvEdit::Clear | EnvEdit::Chdir(_) => None,
    }));
    rest
}

/// One change to the environment a command gets, in the order the shell and `env` apply it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvEdit<'a> {
    /// A `NAME=value` word (a leading assignment or one an `env` wrapper takes).
    Set(&'a str),
    /// `env -u NAME`, `--unset NAME`, `--unset=NAME` or `-uNAME`: the variable is removed.
    Unset(&'a str),
    /// `env -i` / `--ignore-environment`: every variable inherited so far is removed.
    Clear,
    /// `env -C DIR`, `--chdir DIR`, `--chdir=DIR` or `-CDIR`: the command runs in `DIR`.
    Chdir(&'a str),
}

/// [`command_words_env`] with every change the wrapper makes to the environment, not only the assignments: an
/// `env -u NAME` or `env -i` removes what an earlier `export` left, so a caller that reads the environment the command
/// gets applies the edits in order, starting from the shell's own.
#[must_use]
pub fn command_words_edits<'a>(
    mut words: &'a [&'a str],
    edits: &mut Vec<EnvEdit<'a>>,
) -> &'a [&'a str] {
    loop {
        let assigned = words.iter().take_while(|w| assignment(w)).count();
        edits.extend(words[..assigned].iter().map(|&w| EnvEdit::Set(w)));
        words = &words[assigned..];
        let Some((&first, rest)) = words.split_first() else {
            return words;
        };
        let name = executable_name(first).to_ascii_lowercase();
        let Some(next) = wrapper_args(&name, rest) else {
            return words;
        };
        let consumed = &rest[..rest.len() - next.len()];
        if name == "env" {
            // One `env` runs its command in the folder of the LAST `-C` / `--chdir` only, resolved from the folder `env`
            // itself started in; a nested `env` starts in the folder this one chose, so its folder change follows.
            let own = env_edits(consumed);
            let last = own
                .iter()
                .rposition(|edit| matches!(edit, EnvEdit::Chdir(_)));
            edits.extend(own.into_iter().enumerate().filter_map(|(at, edit)| {
                (!matches!(edit, EnvEdit::Chdir(_)) || Some(at) == last).then_some(edit)
            }));
        } else {
            edits.extend(
                consumed
                    .iter()
                    .filter(|w| assignment(w))
                    .map(|&w| EnvEdit::Set(w)),
            );
        }
        words = next;
    }
}

fn wrapper_args<'a>(name: &str, rest: &'a [&'a str]) -> Option<&'a [&'a str]> {
    let name = name.to_ascii_lowercase();
    let at = match name.as_str() {
        "sudo" | "doas" => sudo_options(rest),
        "env" => env_options(rest),
        "nohup" => usize::from(rest.first() == Some(&"--")),
        "command" => rest
            .iter()
            .take_while(|w| matches!(**w, "-p" | "--"))
            .count(),
        "exec" => exec_options(rest),
        "time" => time_options(rest),
        "timeout" => timeout_options(rest).saturating_add(1),
        "nice" if rest.first() == Some(&"-n") => 2,
        "nice" => usize::from(rest.first().is_some_and(|w| w.starts_with('-'))),
        _ => return None,
    };
    Some(&rest[at.min(rest.len())..])
}

fn sudo_options(words: &[&str]) -> usize {
    let mut at = 0;
    while at < words.len() && words[at].starts_with('-') {
        let value = matches!(
            words[at],
            "-u" | "-g" | "-h" | "-p" | "-C" | "--user" | "--group" | "--host" | "--prompt"
        );
        at += if value { 2 } else { 1 };
    }
    at
}

/// How many words of `env`'s arguments are its own options and assignments (the command starts after them).
fn env_options(words: &[&str]) -> usize {
    env_walk(words).0
}

/// The environment changes `env`'s own options and assignments in `words` make, in order.
fn env_edits<'a>(words: &[&'a str]) -> Vec<EnvEdit<'a>> {
    env_walk(words).1
}

/// Walks `env`'s options as getopt does (a short option cluster such as `-iu NAME` is read letter by letter; `-u`,
/// `-C` and `-S` take a value, attached or the next word): the number of words consumed and the changes made.
fn env_walk<'a>(words: &[&'a str]) -> (usize, Vec<EnvEdit<'a>>) {
    let mut edits = Vec::new();
    let mut at = 0;
    while at < words.len() {
        let word = words[at];
        if assignment(word) {
            edits.push(EnvEdit::Set(word));
            at += 1;
        } else if matches!(word, "-" | "-i" | "--ignore-environment") {
            // A lone `-` is `-i`.
            edits.push(EnvEdit::Clear);
            at += 1;
        } else if matches!(word, "-0" | "--null") {
            at += 1;
        } else if matches!(word, "--unset" | "--chdir" | "--split-string") {
            if let Some(value) = words.get(at + 1).copied() {
                match word {
                    "--unset" => edits.push(EnvEdit::Unset(value)),
                    "--chdir" => edits.push(EnvEdit::Chdir(value)),
                    _ => {}
                }
            }
            at += 2;
        } else if let Some(name) = word.strip_prefix("--unset=") {
            edits.push(EnvEdit::Unset(name));
            at += 1;
        } else if let Some(dir) = word.strip_prefix("--chdir=") {
            edits.push(EnvEdit::Chdir(dir));
            at += 1;
        } else if word.starts_with("--") {
            at += 1;
        } else if let Some(cluster) = word.strip_prefix('-').filter(|c| !c.is_empty()) {
            at += 1;
            for (index, letter) in cluster.char_indices() {
                match letter {
                    'i' => edits.push(EnvEdit::Clear),
                    'u' | 'C' | 'S' => {
                        let attached = &cluster[index + letter.len_utf8()..];
                        let value = if attached.is_empty() {
                            at += 1;
                            words.get(at - 1).copied()
                        } else {
                            Some(attached)
                        };
                        if let Some(value) = value {
                            match letter {
                                'u' => edits.push(EnvEdit::Unset(value)),
                                'C' => edits.push(EnvEdit::Chdir(value)),
                                _ => {}
                            }
                        }
                        break;
                    }
                    _ => {}
                }
            }
        } else {
            break;
        }
    }
    (at.min(words.len()), edits)
}

fn exec_options(words: &[&str]) -> usize {
    let mut at = 0;
    while at < words.len() {
        match words[at] {
            "-a" => at += 2,
            "-c" | "-l" | "--" => at += 1,
            _ => break,
        }
    }
    at
}

fn time_options(words: &[&str]) -> usize {
    let mut at = 0;
    while at < words.len() {
        match words[at] {
            "-f" | "--format" | "-o" | "--output" => at += 2,
            "-p" | "--portability" | "-a" | "--append" | "-v" | "--verbose" | "--" => at += 1,
            _ => break,
        }
    }
    at
}

fn timeout_options(words: &[&str]) -> usize {
    let mut at = 0;
    while at < words.len() {
        match words[at] {
            "-s" | "--signal" | "-k" | "--kill-after" => at += 2,
            "--foreground" | "--preserve-status" | "--verbose" | "--" => at += 1,
            arg if arg.starts_with("--signal=") || arg.starts_with("--kill-after=") => at += 1,
            _ => break,
        }
    }
    // The first non-option word is the duration, followed by the command.
    at
}

fn assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}
