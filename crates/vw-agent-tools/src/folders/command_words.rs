//! Shell paths and interpreter source arguments passed through the folder guard.
//! Depends on the parent folder layout and path parser; called after raw protected-root mentions.

use std::path::Path;

use super::{Access, Layout, Permits, mentions, shell_path_part};

pub(super) fn check(
    layout: &Layout,
    words: &[String],
    index: usize,
    dir: &Path,
    access: Access,
    permits: &Permits<'_>,
    native_windows: bool,
) -> Option<String> {
    // A native shell can still launch MSYS programs whose arguments use drive mounts.
    let native_windows = native_windows
        && native_command(words, index).is_some_and(|command| {
            let executable = command
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(command)
                .to_ascii_lowercase();
            matches!(
                executable.strip_suffix(".exe").unwrap_or(&executable),
                "cmd"
                    | "choice"
                    | "xcopy"
                    | "findstr"
                    | "net"
                    | "robocopy"
                    | "write-output"
                    | "get-childitem"
                    | "dir"
            )
        });
    let word = &words[index];
    // Bare executable names use PATH, even when a local file has that name.
    if index == 0
        && !word.contains('/')
        && !word.contains(std::path::MAIN_SEPARATOR)
        && !word.starts_with('.')
        && !word.starts_with('~')
    {
        return None;
    }
    if cfg!(windows)
        && index > 0
        && words.get(index - 1).is_some_and(|word| word == "-c")
        && words
            .first()
            .is_some_and(|word| matches!(word.as_str(), "python" | "python3" | "py"))
        && let Some(path) = literal_python_write_path(word)
    {
        let path = mentions::native(path, native_windows);
        return layout.check(Path::new(&*path), dir, Access::Unknown, permits);
    }
    // Source is not a filename. Absolute protected-root mentions were already checked by
    // check_command before this word pass; later file arguments still take the ordinary path guard.
    if inline_code_word(words, 0, index) {
        return None;
    }
    let part = shell_path_part(word, dir).or((index == 0).then_some(word.as_str()))?;
    let part = mentions::native(if part.is_empty() { "." } else { part }, native_windows);
    let refusal = layout.check(Path::new(&*part), dir, access, permits)?;
    Some(git_bash_cmd_switch_hint(words, index).unwrap_or(refusal))
}

/// Agent-facing refusal for `cmd /c ...` written in Git Bash: MSYS turns the bare switch `/c` into the drive root
/// `C:/`, the guard still refuses that drive, and the app-data text would hide the real cause. `None` for any other
/// word, so every other refusal keeps its own text. Only used where the word was already refused.
fn git_bash_cmd_switch_hint(words: &[String], index: usize) -> Option<String> {
    if !cfg!(windows) || index == 0 {
        return None;
    }
    let executable = words.first()?.rsplit(['/', '\\']).next()?;
    if !(executable.eq_ignore_ascii_case("cmd") || executable.eq_ignore_ascii_case("cmd.exe")) {
        return None;
    }
    // MSYS converts every bare switch in the run (`cmd /d /c dir` -> `cmd D:/ C:/ dir`): name them all.
    let run: Vec<&String> = words[1..]
        .iter()
        .take_while(|word| crate::msys_paths::is_bare_switch(word))
        .collect();
    if index > run.len() {
        return None;
    }
    let written = run
        .iter()
        .map(|word| word.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let converted = run
        .iter()
        .map(|word| format!("{}:/", word[1..].to_ascii_uppercase()))
        .collect::<Vec<_>>()
        .join(" ");
    let fixed = run
        .iter()
        .map(|word| format!("//{}", word[1..].to_ascii_lowercase()))
        .collect::<Vec<_>>()
        .join(" ");
    Some(format!(
        "Not run: Git Bash turned `cmd {written}` into `cmd {converted}`. Write `cmd {fixed} <command>` or run the command without cmd."
    ))
}

// cmd's leading options belong to cmd; the command after /c or /k has its own arguments.
fn native_command(words: &[String], index: usize) -> Option<&str> {
    let command = words.first()?;
    let executable = command.rsplit(['/', '\\']).next()?;
    if executable.eq_ignore_ascii_case("cmd") || executable.eq_ignore_ascii_case("cmd.exe") {
        for (position, word) in words.iter().enumerate().take(index + 1).skip(1) {
            let run = word.eq_ignore_ascii_case("/c") || word.eq_ignore_ascii_case("/k");
            if run || !crate::msys_paths::is_bare_switch(word) {
                let start = position + usize::from(run);
                if start <= index {
                    return native_command(&words[start..], index - start);
                }
                break;
            }
        }
    }
    Some(command)
}

// Recognize source only at a known interpreter option. The prefix allowlist contains switches
// that consume no following value: `node --require -e file.js` must not hide a script filename.
fn inline_code_word(words: &[String], first: usize, index: usize) -> bool {
    let Some(executable) = words.get(first) else {
        return false;
    };
    let executable = executable.rsplit(['/', '\\']).next().unwrap_or(executable);
    let executable = executable.to_ascii_lowercase();
    let executable = executable.strip_suffix(".exe").unwrap_or(&executable);
    let Some(prefix) = words.get(first.saturating_add(1)..index) else {
        return false;
    };
    let Some((flag, switches)) = prefix.split_last() else {
        return false;
    };
    let valid_flag = match executable {
        "node" | "nodejs" => matches!(flag.as_str(), "-e" | "--eval" | "-p" | "--print"),
        "deno" => flag == "eval",
        "ruby" | "perl" => flag == "-e",
        "powershell" | "pwsh" => flag.eq_ignore_ascii_case("-Command"),
        _ => false,
    };
    valid_flag
        && switches.iter().all(|switch| match executable {
            "node" | "nodejs" => matches!(switch.as_str(), "--no-warnings" | "--trace-warnings"),
            "deno" => matches!(switch.as_str(), "--quiet" | "-q"),
            "ruby" => matches!(
                switch.as_str(),
                "-w" | "-W0" | "-W1" | "-W2" | "--disable-gems"
            ),
            "perl" => matches!(switch.as_str(), "-w" | "-W" | "-T" | "-t"),
            "powershell" | "pwsh" => ["-NoProfile", "-NonInteractive", "-NoLogo", "-Sta", "-Mta"]
                .iter()
                .any(|allowed| switch.eq_ignore_ascii_case(allowed)),
            _ => false,
        })
}

// Only this complete literal shape can bypass the conservative shell-word check. Code with
// another operation or a computed argument retains the old refusal path.
fn literal_python_write_path(code: &str) -> Option<&str> {
    let mut arg = code.trim().strip_prefix("open(")?.trim_start();
    let raw = arg.starts_with('r') || arg.starts_with('R');
    if raw {
        arg = &arg[1..];
    }
    let (path, rest) = quoted(arg)?;
    if path.is_empty() || (!raw && path.contains('\\')) {
        return None;
    }
    let (mode, rest) = quoted(rest.trim_start().strip_prefix(',')?.trim_start())?;
    if !matches!(mode, "w" | "a" | "x" | "wb" | "ab" | "xb") {
        return None;
    }
    let rest = rest.trim_start().strip_prefix(')')?.trim_start();
    let (_, rest) = quoted(rest.strip_prefix(".write(")?.trim_start())?;
    rest.trim_start()
        .strip_prefix(')')?
        .trim()
        .is_empty()
        .then_some(path)
}

fn quoted(text: &str) -> Option<(&str, &str)> {
    let quote = text
        .chars()
        .next()
        .filter(|quote| matches!(quote, '\'' | '"'))?;
    let rest = &text[quote.len_utf8()..];
    let end = rest.find(quote)?;
    Some((&rest[..end], &rest[end + quote.len_utf8()..]))
}

#[cfg(test)]
mod tests {
    use super::super::{Access, Layout, check_command};
    use super::{
        git_bash_cmd_switch_hint, inline_code_word, literal_python_write_path, native_command,
    };
    use std::path::Path;

    #[test]
    fn cmd_options_stop_at_the_inner_command() {
        for (command, index, expected) in [
            ("cmd /d /c rm -rf /c", 5, "rm"),
            ("CMD.EXE /c cmd /k rm -rf /c", 6, "rm"),
            ("cmd /c xcopy /c source target", 3, "xcopy"),
            ("cmd /s /c dir", 2, "cmd"),
            ("cmd /c dir", 2, "dir"),
        ] {
            let words: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
            assert_eq!(native_command(&words, index), Some(expected));
        }
        assert_eq!(native_command(&[], 0), None);
    }

    #[test]
    fn interpreter_inline_code_is_not_resolved_as_a_filename() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let project = temp.path().join("project");
        let home = temp.path().join("app-data/vibe-home");
        std::fs::create_dir_all(&project)?;
        std::fs::create_dir_all(&home)?;
        let layout = Layout::new(&home, &project)?;
        let permits = |_: &Path, _: bool| Ok(());
        // This is valid inline source, longer than a filesystem component. A path resolver
        // rejects it on Unix as well as Windows, making the misclassification portable.
        let text = "x".repeat(300);
        for (prefix, code) in [
            ("node -e", format!("console.log('{text}/value')")),
            ("node -p", format!("'{text}/value'")),
            ("deno eval", format!("console.log('{text}/value')")),
            ("ruby -e", format!("puts '{text}/value'")),
            ("perl -e", format!("print '{text}/value'")),
            (
                "powershell -Command",
                format!("Write-Output '{text}/value'"),
            ),
            ("pwsh -command", format!("Write-Output '{text}/value'")),
        ] {
            let command = format!("{prefix} \"{code}\"");
            let refusal = check_command("bash", &layout, &command, None, &permits);
            assert!(refusal.is_none(), "{prefix}: {refusal:?}");
        }
        Ok(())
    }

    #[test]
    fn interpreter_inline_code_with_a_native_path_is_not_a_filename() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("app-data/vibe-home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project)?;
        std::fs::create_dir_all(&home)?;
        let layout = Layout::new(&home, &project)?;
        let path = project
            .join("awake.txt")
            .to_string_lossy()
            .replace('\\', "/");
        let permits = |_: &Path, _: bool| Ok(());
        let mut refused = Vec::new();
        for (prefix, code) in [
            (
                "node -e",
                format!(
                    "setTimeout(()=>require('fs').writeFileSync('{path}','awake complete'),8000)"
                ),
            ),
            ("node -p", format!("require('path').normalize('{path}')")),
            (
                "deno eval",
                format!("Deno.writeTextFileSync('{path}','awake complete')"),
            ),
            ("ruby -e", format!("File.write('{path}','awake complete')")),
            ("perl -e", format!("print '{path}'")),
            ("powershell -Command", format!("Write-Output '{path}'")),
        ] {
            let command = format!("{prefix} \"{code}\"");
            if let Some(reason) = check_command("bash", &layout, &command, None, &permits) {
                refused.push((prefix, reason));
            }
        }
        assert!(
            refused.is_empty(),
            "inline source refused as paths: {refused:?}"
        );
        Ok(())
    }

    #[test]
    fn inline_code_keeps_protected_roots_and_later_file_arguments_guarded() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path().join("app-data/vibe-home");
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project)?;
        std::fs::create_dir_all(&home)?;
        let layout = Layout::new(&home, &project)?;
        let permits = |_: &Path, _: bool| Ok(());
        for prefix in [
            "node -e",
            "node -p",
            "deno eval",
            "ruby -e",
            "perl -e",
            "powershell -Command",
        ] {
            let protected = home.join("config.toml");
            let command = format!("{prefix} \"print('{}')\"", protected.display());
            assert!(
                check_command("bash", &layout, &command, None, &permits).is_some(),
                "{command}"
            );
            let command = format!("{prefix} \"1/2\" \"../app-data/vibe-home/config.toml\"");
            assert!(
                check_command("bash", &layout, &command, None, &permits).is_some(),
                "{command}"
            );
        }
        assert!(
            layout
                .check(&home.join("config.toml"), &project, Access::Write, &permits)
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn only_actual_inline_options_mark_source_arguments() {
        for words in [
            vec!["node", "-e", "1/2"],
            vec!["node.exe", "-p", "1/2"],
            vec!["C:\\Program Files\\nodejs\\NODE.EXE", "--eval", "1/2"],
            vec!["deno", "eval", "1/2"],
            vec!["ruby", "-w", "-e", "1/2"],
            vec!["perl", "-e", "1/2"],
            vec!["pwsh", "-NoProfile", "-NonInteractive", "-command", "1/2"],
        ] {
            let words: Vec<String> = words.into_iter().map(str::to_owned).collect();
            assert!(inline_code_word(&words, 0, words.len() - 1), "{words:?}");
        }
        for words in [
            vec!["echo", "-e", "../file"],
            vec!["node", "script.js", "-e", "../file"],
            vec!["node", "--require", "-e", "../file"],
            vec!["deno", "run", "eval", "../file"],
            vec!["powershell", "-File", "-Command", "../file"],
            vec!["node", "-e"],
        ] {
            let words: Vec<String> = words.into_iter().map(str::to_owned).collect();
            assert!(!inline_code_word(&words, 0, words.len() - 1), "{words:?}");
        }
        assert!(!inline_code_word(&[], 0, 0));
    }

    #[test]
    fn literal_python_write_extracts_only_one_complete_path() {
        assert_eq!(
            literal_python_write_path("open('C:/project/ok.txt', 'w').write('x')"),
            Some("C:/project/ok.txt")
        );
        assert_eq!(
            literal_python_write_path("open(r\"C:\\vibe-home\\x.txt\", \"w\").write(\"x\")"),
            Some(r"C:\vibe-home\x.txt")
        );
        assert_eq!(literal_python_write_path("open(path).write('x')"), None);
        assert_eq!(literal_python_write_path("open('unfinished)"), None);
        assert_eq!(
            literal_python_write_path("open('a', 'w').write('x'); open('b', 'w').write('y')"),
            None
        );
        assert_eq!(
            literal_python_write_path("open('a', 'w').write('x'); os.remove('b')"),
            None
        );
        assert_eq!(
            literal_python_write_path("open('C:\\home\\x', 'w').write('x')"),
            None
        );
    }

    #[test]
    fn git_bash_cmd_switch_hint_names_cause_and_fix_only_for_cmd_switches() {
        let words =
            |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_owned).collect() };
        let hint = |text: &str, index: usize| git_bash_cmd_switch_hint(&words(text), index);
        if cfg!(windows) {
            for (text, index, want) in [
                (
                    "cmd /c dir",
                    1,
                    "`cmd /c` into `cmd C:/`. Write `cmd //c <command>`",
                ),
                (
                    "CMD.EXE /C dir",
                    1,
                    "`cmd /C` into `cmd C:/`. Write `cmd //c <command>`",
                ),
                (
                    "cmd /k dir",
                    1,
                    "`cmd /k` into `cmd K:/`. Write `cmd //k <command>`",
                ),
                (
                    "cmd /d /c dir",
                    2,
                    "`cmd /d /c` into `cmd D:/ C:/`. Write `cmd //d //c <command>`",
                ),
                (
                    "cmd /d /c dir",
                    1,
                    "`cmd /d /c` into `cmd D:/ C:/`. Write `cmd //d //c <command>`",
                ),
            ] {
                let text = hint(text, index).unwrap_or_default();
                assert!(text.contains(want), "{text}");
            }
        }
        for (text, index) in [
            ("cmd //c dir", 1),
            ("cmd dir", 1),
            ("cmd /c dir", 0),
            ("rm /c", 1),
            ("cmd /c C:/x", 2),
        ] {
            assert_eq!(hint(text, index), None, "{text}");
        }
    }

    #[test]
    fn dir_switches_are_native_only_in_powershell_mode() {
        assert_eq!(
            native_command(&["cmd".into(), "/c".into(), "dir".into(), "/s".into()], 3),
            Some("dir")
        );
    }
}
