//! Recognizes literal process-stop commands at command starts for the process guard.
//! Depends on `command_segments` and `killparse_cmds`; the hook and core call `scan`.
//! This is a guardrail for common commands, not a shell parser or sandbox.

use serde::{Deserialize, Serialize};

use crate::killparse_cmds as cmds;

/// How a name target matches a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NameMatch {
    /// Exact executable name, ignoring a trailing `.exe`.
    Exact,
    /// Executable name contains the word.
    Substring,
}

/// A process target carried over the guard's existing wire format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum KillTarget {
    /// A process ID.
    Pid {
        /// The process ID.
        pid: u32,
    },
    /// A process group ID, retained for existing wire readers.
    Group {
        /// The process group ID.
        pgid: u32,
    },
    /// All processes of the user, retained for existing wire readers.
    AllProcesses,
    /// A process name.
    Name {
        /// The name as written.
        name: String,
        /// How the process name is matched.
        how: NameMatch,
    },
    /// A listening TCP port, retained for existing wire readers.
    Port {
        /// The TCP port.
        port: u16,
    },
}

/// One scan of the command text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillScan {
    /// A recognized process-stop command starts a segment.
    pub mentions: bool,
    /// Literal targets; complete only when `unparseable` is empty.
    pub targets: Vec<KillTarget>,
    /// Reasons for asking the user to decide.
    pub unparseable: Vec<String>,
}

impl KillScan {
    /// Whether all targets of a recognized command were read literally.
    #[must_use]
    pub fn understood(&self) -> bool {
        self.mentions && self.unparseable.is_empty()
    }

    pub(crate) fn target(&mut self, target: KillTarget) {
        if !self.targets.contains(&target) {
            self.targets.push(target);
        }
    }

    pub(crate) fn reason(&mut self, why: impl Into<String>) {
        let why = why.into();
        if !self.unparseable.contains(&why) {
            self.unparseable.push(why);
        }
    }
}

/// The literal basename of a program token, including Windows paths.
pub(crate) fn command_name(word: &str) -> String {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

/// Gives the agent a refusal for a standalone interactive shell with no command or input.
/// Only recognize literal invocations here. Everything else goes through the normal scan.
#[must_use]
pub fn interactive_shell_refusal(command: &str) -> Option<&'static str> {
    let command = command.trim_matches([' ', '\t', '\r', '\n']);
    if command.contains([
        '\r', '\n', '|', '&', ';', '<', '>', '(', ')', '$', '`', '^', '%', '!', '*', '?', '[',
    ]) {
        return None;
    }
    let segments = crate::killparse_shell::windows_segments(command);
    let [segment] = segments.as_slice() else {
        return None;
    };
    let (program, args) = segment.words.split_first()?;
    let args: Vec<_> = args.iter().map(|arg| arg.text.as_str()).collect();
    let name = command_name(&program.text);
    let bare = match name.as_str() {
        "cmd" => {
            matches!(args.as_slice(), [flag] if flag.eq_ignore_ascii_case("/k") || flag.eq_ignore_ascii_case("//k"))
        }
        "bash" | "sh" => args == ["-i"],
        "pwsh" | "powershell" => crate::windows_shell::bare_interactive(&name, &args),
        _ => false,
    };
    bare.then_some(
        "Not run: this only opens an interactive shell that waits for input. Run the command itself instead.",
    )
}

/// Reads command starts after assignments and transparent wrappers in the unquoted literal, Bash and Windows readings
/// (`gitparse::readings`): a quoted program name or a quoted argument with a space is read like the shell reads
/// it, and every target or reason any reading finds counts. An `osascript` that quits an app counts as a stop of
/// that app (`killparse_cmds::osascript_quit`).
#[must_use]
pub fn scan(command: &str) -> KillScan {
    let mut out = KillScan::default();
    scan_into(command, &mut out, 0);
    cmds::osascript_quit(command, &mut out);
    out
}

/// Windows shells nest at most this deep (`cmd /c pwsh -Command …`); deeper text is not read.
const MAX_SHELL_DEPTH: u8 = 3;

fn scan_into(command: &str, out: &mut KillScan, depth: u8) {
    // Preserve conservative quoting checks while keeping redirections out of process arguments.
    let literal = crate::killparse_shell::segments(command)
        .into_iter()
        .map(|segment| {
            segment
                .words
                .into_iter()
                .map(|word| {
                    if word.quoted {
                        format!("'{}'", word.text)
                    } else {
                        word.text
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    for reading in
        std::iter::once(literal).chain(crate::gitparse::readings(command).into_iter().skip(1))
    {
        for segment in &reading {
            let segment: Vec<&str> = segment.iter().map(String::as_str).collect();
            scan_segment(&segment, out, depth);
        }
    }
}

fn scan_segment(segment: &[&str], out: &mut KillScan, depth: u8) {
    let words = crate::command_segments::command_words(segment);
    let Some(program) = words.first() else {
        return;
    };
    let args = &words[1..];
    let name = command_name(program);
    // `cmd /c …` (Git Bash: `cmd //c`) and PowerShell run their text: the natural Windows forms. Text PowerShell
    // takes from elsewhere (standard input, a server mode) cannot be read: ask instead of letting a stop through.
    let shell = crate::windows_shell::command_text(&name, args);
    if let Some(why) = shell.unreadable {
        out.mentions = true;
        out.reason(format!("the command text cannot be read: {why}"));
    }
    if !shell.scripts.is_empty() || shell.unreadable.is_some() {
        for script in shell.scripts {
            if depth < MAX_SHELL_DEPTH {
                scan_into(&script, out, depth + 1);
            } else if script.to_ascii_lowercase().contains("kill")
                || script.to_ascii_lowercase().contains("stop-process")
            {
                // Too deep to read: ask instead of letting a possible stop through.
                out.mentions = true;
                out.reason("a process stop is nested in too many shells to read");
            }
        }
        return;
    }
    match name.as_str() {
        "kill" => cmds::kill(args, out),
        "pkill" => cmds::pkill(args, out),
        "killall" => cmds::killall(args, out),
        "taskkill" => cmds::taskkill(args, out),
        "stop-process" | "spps" => cmds::stop_process(args, out),
        _ => return,
    }
    out.mentions = true;
}
