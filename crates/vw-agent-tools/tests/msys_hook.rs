//! Windows MSYS hook regressions: the shipped CLI rewrites only after guarding the native destination.
//! A disposable tree and a missing copy-check endpoint prove protected paths fail closed; Linux stays unchanged.
#[cfg(windows)]
#[path = "support/rule_roots.rs"]
mod rule_roots;

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use std::io::Write as _;
    use std::path::Path;
    use std::process::{Command, Stdio};

    fn optional_shell_output(command: &mut Command) -> Option<std::process::Output> {
        match command.output() {
            Ok(output) => Some(output),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!(
                    "SKIP: optional shell is not installed: {:?}",
                    command.get_program()
                );
                None
            }
            Err(error) => panic!("optional shell could not start: {error}"),
        }
    }

    #[test]
    fn missing_optional_shell_is_skipped() {
        let root = tempfile::tempdir().unwrap();
        let bash = root.path().join("absent/Git/bin/bash.exe");
        assert!(optional_shell_output(&mut Command::new(bash)).is_none());
    }

    fn hook(home: &Path, cwd: &Path, tool: &str, input: &Value) -> Option<Value> {
        hook_at(home, cwd, tool, input, &home.join("absent-endpoint.json"))
    }

    fn hook_at(
        home: &Path,
        cwd: &Path,
        tool: &str,
        input: &Value,
        endpoint: &Path,
    ) -> Option<Value> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_vw-agent-tools"))
            .args(["guard", "folder", "--endpoint-file"])
            .arg(endpoint)
            .env("VIBE_HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = json!({"session_id":"test", "cwd":cwd, "tool_name":tool,
        "tool_call_id":"path-test", "tool_input":input});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        (!output.stdout.is_empty()).then(|| serde_json::from_slice(&output.stdout).unwrap())
    }

    #[test]
    fn failed_root_lookup_still_refuses_a_person_rule_file() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("app-data/vibe-home");
        let cwd = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let rule = home.join("config.toml");
        std::fs::write(&rule, "[tools.bash]\npermission='never'\n").unwrap();
        let result = hook(&home, &cwd, "write_file", &json!({"path":rule})).unwrap();
        assert_eq!(result["decision"], "deny", "{result}");
        assert!(
            result["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("tool rules")),
            "{result}"
        );
    }

    #[test]
    fn failed_root_lookup_reserves_a_missing_rule_file_without_claiming_it_sets_rules() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("app-data/vibe-home");
        let cwd = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let rule = home.join("config.toml");
        let result = hook(&home, &cwd, "write_file", &json!({"path":rule})).unwrap();
        assert_eq!(result["decision"], "deny", "{result}");
        let reason = result["reason"].as_str().unwrap();
        assert!(
            reason.contains("this is a reserved Vibe settings location"),
            "{result}"
        );
        assert!(
            !reason.contains("this file sets the user's tool rules"),
            "{result}"
        );
    }

    #[test]
    fn malformed_live_endpoint_does_not_exempt_a_new_native_file() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("app-data/vibe-home");
        let cwd = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(home.join("absent-endpoint.json"), "{").unwrap();
        let result = hook(
            &home,
            &cwd,
            "write_file",
            &json!({"path":cwd.join("new.txt")}),
        )
        .unwrap();
        assert_eq!(result["decision"], "deny", "{result}");
        assert!(
            result["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("tool-rule roots")),
            "{result}"
        );
    }

    #[cfg(windows)]
    fn msys(path: &Path) -> String {
        let native = path.to_string_lossy().replace('\\', "/");
        let native = native.strip_prefix("//?/").unwrap_or(&native);
        assert_eq!(&native[1..2], ":");
        format!("/{}{}", native[..1].to_lowercase(), &native[2..])
    }

    #[cfg(windows)]
    #[test]
    fn maps_file_fields_but_refuses_native_vibe_home_and_other_copy() {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("msys-hook-{}", std::process::id()));
        let home = root.join("app-data").join("vibe-home");
        let cwd = root.join("project");
        let other = home.join("worktrees/other/session");
        for dir in [&home, &cwd, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for tool in [
            "read_file",
            "write_file",
            "edit",
            "file_system.search_replace",
        ] {
            for key in vw_agent_tools::folders::PATH_FIELDS {
                let native = cwd.join("file.txt");
                let result = hook(&home, &cwd, tool, &json!({(*key):msys(&native)})).unwrap();
                if matches!(*key, "filePath" | "file_path" | "path") {
                    assert_eq!(
                        Path::new(
                            result["hook_specific_output"]["tool_input"][*key]
                                .as_str()
                                .unwrap()
                        ),
                        native
                    );
                } else {
                    assert_eq!(result["decision"], "deny", "{tool} {key}: {result}");
                    assert!(
                        result["reason"]
                            .as_str()
                            .unwrap()
                            .contains("vault or app state"),
                        "{tool} {key}: {result}"
                    );
                }
                let result = hook(
                    &home,
                    &cwd,
                    tool,
                    &json!({(*key):msys(&other.join("file.txt"))}),
                )
                .unwrap();
                assert_eq!(result["decision"], "deny", "{result}");
            }
        }
        let result = hook(
            &home,
            &cwd,
            "write_file",
            &json!({"path":msys(&home.join("config.toml"))}),
        )
        .unwrap();
        assert_eq!(result["decision"], "deny");
        for path in [
            "/tmp/a",
            "/usr/a",
            "//server/share/a",
            "/cygdrive/c/a",
            "relative.txt",
        ] {
            let result = hook(&home, &cwd, "read_file", &json!({"path":path}));
            assert!(
                result
                    .as_ref()
                    .is_none_or(|v| v.get("hook_specific_output").is_none()),
                "{path}: {result:?}"
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_hook_leaves_msys_spelling_unchanged() {
        #[cfg(target_os = "macos")]
        let temp = {
            // This test must cross a symlinked ancestor whatever TMPDIR is. The default temp folder is spelled
            // through the `/var` link; a caller that exported the canonical `/private/var` or `/private/tmp`
            // spelling is mapped back to the linked spelling. A temp folder with no linked top folder (an
            // external drive) falls back to `/tmp`, itself a link to `/private/tmp`.
            let temp = std::env::temp_dir();
            let temp = match temp.strip_prefix("/private") {
                Ok(linked) => Path::new("/").join(linked),
                Err(_) => temp,
            };
            let is_link = |top: &str| {
                std::fs::symlink_metadata(top).is_ok_and(|m| m.file_type().is_symlink())
            };
            let top = temp
                .components()
                .nth(1)
                .map(|c| Path::new("/").join(c.as_os_str()));
            let temp = match top {
                Some(top) if is_link(&top.to_string_lossy()) => temp,
                _ => Path::new("/tmp").to_path_buf(),
            };
            let top = Path::new("/").join(temp.components().nth(1).unwrap().as_os_str());
            assert!(
                is_link(&top.to_string_lossy()),
                "the temp folder's top ancestor must be linked: {temp:?}"
            );
            temp
        };
        #[cfg(not(target_os = "macos"))]
        let temp = Path::new(env!("CARGO_TARGET_TMPDIR")).to_path_buf();
        let root = temp.join(format!("msys-hook-{}", std::process::id()));
        let home = root.join("app-data").join("home");
        let cwd = root.join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        assert!(hook(&home, &cwd, "write_file", &json!({"path":"/c/Users/x"})).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn git_bash_drive_root_commands_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("app-data/vibe-home");
        let cwd = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let data = home.parent().unwrap().to_string_lossy().replace('\\', "/");
        let relative = data.trim_start_matches("//?/").split_once(":/").unwrap().1;
        let core = super::rule_roots::TestCore::new(root.path(), &cwd);
        let mut missing = Vec::new();
        for tool in ["bash", "git_bash", "file_system.bash"] {
            for command in [
                "rm -rf /c".to_owned(),
                "grep -r x /c".to_owned(),
                "find /c -delete".to_owned(),
                format!("cd /c && rm -rf '{relative}'"),
            ] {
                let Some(result) = hook_at(
                    &home,
                    &cwd,
                    tool,
                    &json!({"command": command}),
                    core.endpoint(),
                ) else {
                    missing.push(format!("{tool}: {command}"));
                    continue;
                };
                assert_eq!(result["decision"], "deny", "{tool}: {command}: {result}");
                assert!(
                    result["reason"].as_str().unwrap().contains("app data"),
                    "{result}"
                );
            }
        }
        assert!(
            missing.is_empty(),
            "commands passed the guard: {missing:#?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_windows_shell_allows_cmd_switch_and_lists_fixture() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("app-data/vibe-home");
        let cwd = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(cwd.join("src")).unwrap();
        std::fs::write(cwd.join("src/example.rs"), "// fixture").unwrap();
        let core = super::rule_roots::TestCore::new(root.path(), &cwd);
        let command = r#"cmd /c "dir src\*.rs""#;
        for tool in ["powershell", "powershell_stdin", "windows_shell"] {
            for command in [command, "cmd /c dir"] {
                let result = hook_at(
                    &home,
                    &cwd,
                    tool,
                    &json!({"command": command}),
                    core.endpoint(),
                );
                assert!(result.is_none(), "{tool}: {result:?}");
            }
        }
        for shell in ["powershell.exe", "pwsh.exe"] {
            let Some(output) = optional_shell_output(
                Command::new(shell)
                    .args(["-NoProfile", "-NonInteractive", "-Command", command])
                    .current_dir(&cwd),
            ) else {
                continue;
            };
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("example.rs"),
                "{output:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn git_bash_double_slash_cmd_switch_lists_fixture() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("app-data/vibe-home");
        let cwd = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(cwd.join("src")).unwrap();
        std::fs::write(cwd.join("src/example.rs"), "// fixture").unwrap();
        let core = super::rule_roots::TestCore::new(root.path(), &cwd);
        let command = r#"cmd //c "dir src\*.rs""#;
        let result = hook_at(
            &home,
            &cwd,
            "bash",
            &json!({"command": command}),
            core.endpoint(),
        );
        assert!(result.is_none(), "{result:?}");
        let Some(program_files) = std::env::var_os("ProgramFiles") else {
            eprintln!("SKIP: Git Bash location is unavailable (ProgramFiles is missing)");
            return;
        };
        let bash = std::path::PathBuf::from(program_files).join("Git/bin/bash.exe");
        let Some(output) = optional_shell_output(
            Command::new(bash)
                .args(["--noprofile", "--norc", "-c", command])
                .env_remove("MSYS2_ARG_CONV_EXCL")
                .current_dir(&cwd),
        ) else {
            return;
        };
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("example.rs"),
            "{output:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn native_shell_msys_program_keeps_drive_root_guard() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("app-data/vibe-home");
        let cwd = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let core = super::rule_roots::TestCore::new(root.path(), &cwd);
        let grep = std::path::PathBuf::from(std::env::var_os("ProgramFiles").unwrap())
            .join("Git/usr/bin/grep.exe");
        let command = format!("& '{}' -r x /c", grep.display());
        for tool in ["powershell", "powershell_stdin", "windows_shell"] {
            let result = hook_at(
                &home,
                &cwd,
                tool,
                &json!({"command": command}),
                core.endpoint(),
            );
            assert!(
                result.is_some(),
                "{tool}: MSYS program reached a drive root"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn native_cmd_inner_msys_program_keeps_drive_root_guard() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("app-data/vibe-home");
        let cwd = root.path().join("project");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let core = super::rule_roots::TestCore::new(root.path(), &cwd);
        let rm = std::path::PathBuf::from(std::env::var_os("ProgramFiles").unwrap())
            .join("Git/usr/bin/rm.exe");
        let mut passed = Vec::new();
        for tool in ["powershell", "powershell_stdin", "windows_shell"] {
            for command in [
                "cmd /c rm -rf /c".to_owned(),
                format!("cmd /c \"{}\" -rf /c", rm.display()),
            ] {
                let Some(result) = hook_at(
                    &home,
                    &cwd,
                    tool,
                    &json!({"command": command}),
                    core.endpoint(),
                ) else {
                    passed.push(format!("{tool}: {command}"));
                    continue;
                };
                assert_eq!(result["decision"], "deny", "{result}");
                assert!(
                    result["reason"].as_str().unwrap().contains("app data"),
                    "{result}"
                );
            }
        }
        assert!(
            passed.is_empty(),
            "inner commands passed the guard: {passed:#?}"
        );
    }
}
