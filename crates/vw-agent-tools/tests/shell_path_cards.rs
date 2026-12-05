//! Regression tests for redirected rule files, links into a selected runtime, and session shells.
//! Depends on: `vw_agent_tools` (`folders`, `hook`), tempfile. Called by: `cargo test -p vw-agent-tools`.

use std::path::Path;
use vw_agent_tools::folders::{Access, Layout};

#[cfg(windows)]
#[path = "support/rule_roots.rs"]
mod rule_roots;

#[cfg(unix)]
#[test]
fn redirect_after_cd_cannot_empty_linked_rule_files() -> std::io::Result<()> {
    use std::os::unix::fs::symlink;
    use vw_agent_tools::folders::check_command;

    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(project.join(".vibe"))?;

    let direct_target = project.join("direct-rules.toml");
    std::fs::write(&direct_target, "[tools.bash]\npermission = \"ask\"\n")?;
    let rule_file = project.join(".vibe/config.toml");
    symlink(&direct_target, &rule_file)?;

    let alias = project.join("alias.toml");
    symlink(&rule_file, &alias)?;

    let hard = project.join("hard-alias.toml");
    std::fs::hard_link(&direct_target, &hard)?;

    let linked_target = project.join("linked-target.toml");
    std::fs::write(
        &linked_target,
        "[tools.write_file]\npermission = \"never\"\n",
    )?;
    let second_rule = project.join("sub/.vibe/config.toml");
    std::fs::create_dir_all(second_rule.parent().expect("rule dir"))?;
    symlink(&linked_target, &second_rule)?;

    let layout = Layout::new(&home, &project)?;
    let permits = |_: &Path, _: bool| Ok(());

    for command in [
        "cd . > alias.toml",
        "pushd . > alias.toml",
        "cd . > hard-alias.toml",
        "cd . > direct-rules.toml",
        "pushd . > direct-rules.toml",
        "cd sub > .vibe/config.toml",
        "cd . > .vibe/config.toml",
    ] {
        assert!(
            check_command("bash", &layout, command, None, &permits).is_some(),
            "expected refusal for {command}"
        );
    }

    // Harmless directory changes and normal project-file redirects stay allowed.
    for allowed in ["cd .", "pushd .", "cd . > notes.txt"] {
        assert_eq!(
            check_command("bash", &layout, allowed, None, &permits),
            None,
            "unexpected refusal for {allowed}"
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlink_through_selected_runtime_is_refused_for_writes_and_allowed_for_reads()
-> std::io::Result<()> {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let selected = temp.path().join("selected-vibe");
    let project = temp.path().join("project");
    for dir in [&home, &selected, &project] {
        std::fs::create_dir_all(dir)?;
    }
    let target = project.join("target.txt");
    std::fs::write(&target, b"original")?;

    let via = selected.join("out");
    symlink(&target, &via)?;
    let bounce = project.join("bounce.txt");
    symlink(&via, &bounce)?;

    let layout = Layout::new_with_runtime(&home, &project, Some(&selected))?;
    let permits = |_: &Path, _: bool| Ok(());

    for access in [Access::Write, Access::Unknown] {
        assert!(
            layout.check(&bounce, &project, access, &permits).is_some(),
            "expected refusal for symlink passing through selected runtime ({access:?})"
        );
    }
    assert_eq!(
        layout.check(&bounce, &project, Access::Read, &permits),
        None
    );
    assert_eq!(std::fs::read(&target)?, b"original");
    Ok(())
}

#[test]
fn selected_runtime_hard_link_baseline_inside_selected_vs_project() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let selected = temp.path().join("selected-vibe");
    let project = temp.path().join("project");
    for dir in [&home, &selected, &project] {
        std::fs::create_dir_all(dir)?;
    }
    let inside = selected.join("entry.py");
    std::fs::write(&inside, b"vibe")?;
    let outside_hard_link = project.join("hard-into-selected.py");
    std::fs::hard_link(&inside, &outside_hard_link)?;

    let layout = Layout::new_with_runtime(&home, &project, Some(&selected))?;
    let permits = |_: &Path, _: bool| Ok(());

    // Direct writes inside selected_runtime are refused.
    assert!(
        layout
            .check(&inside, &project, Access::Write, &permits)
            .is_some()
    );
    // Cross-directory hard links into selected_runtime are not indexed by Layout::check
    // (the selected virtual environment exceeds MAX_IDENTITY_ENTRIES = 4096).
    assert_eq!(
        layout.check(&outside_hard_link, &project, Access::Write, &permits),
        None
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_powershell_session_accepts_switches_when_vibe_names_file_system_bash()
-> std::io::Result<()> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(project.join("src"))?;

    let core = rule_roots::TestCore::new(temp.path(), &project);
    let protected = format!(r#"cmd /c "dir {}\*.rs""#, home.display());
    for (command, allowed) in [
        (r#"cmd /c "dir src\*.rs""#, true),
        (&protected, false),
        (r#""C:\WINDOWS\system32\cmd.exe" /d /c echo hi"#, true),
        (r#""C:\WINDOWS\system32\cmd.exe" /d /s /c echo hi"#, true),
        ("cmd /c dir /s", true),
    ] {
        // Pin the fixture's shell. Windows can restore ProgramFiles in the child, where Git
        // Bash is discoverable even with an empty PATH. The no-Git fallback has a unit test.
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_vw-agent-tools"));
        cmd.args(["guard", "folder", "--endpoint-file"])
            .arg(core.endpoint())
            .env("VIBE_HOME", &home)
            .env_remove("VW_GIT_BASH")
            .env(
                "VW_POWERSHELL",
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        let payload = serde_json::json!({
            "session_id": "test",
            "cwd": project,
            "tool_name": "file_system.bash",
            "tool_call_id": "switch-test",
            "tool_input": { "command": command },
        });
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(payload.to_string().as_bytes())?;
        let output = child.wait_with_output()?;
        assert!(
            output.status.success(),
            "{command}: {:?} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        if allowed {
            assert!(stdout.is_empty(), "{command} refused: {stdout}");
        } else {
            let reply: serde_json::Value = serde_json::from_slice(&output.stdout)?;
            assert_eq!(reply["decision"], "deny", "{command}: {stdout}");
            assert!(
                reply["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("the chats' copies")),
                "{command} was not refused for the protected copies: {stdout}"
            );
        }
    }
    Ok(())
}

#[test]
fn hard_linked_skill_files_refuse_direct_and_shell_writes_while_ordinary_hard_links_stay_allowed()
-> std::io::Result<()> {
    use vw_agent_tools::folders::check_command;

    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let second = temp.path().join("second-project");

    let proj_agents = project.join(".agents/skills/mine/SKILL.md");
    let proj_vibe = project.join(".vibe/skills/local/SKILL.md");
    let home_skill = home.join("skills/shared/SKILL.md");
    let second_skill = second.join(".agents/skills/other/SKILL.md");

    for file in [&proj_agents, &proj_vibe, &home_skill, &second_skill] {
        std::fs::create_dir_all(file.parent().expect("skill dir"))?;
        std::fs::write(file, "---\nname: test\n---\n")?;
    }

    let alias_proj_agents = project.join("alias-proj-agents.md");
    let alias_proj_vibe = project.join("alias-proj-vibe.md");
    let alias_home = project.join("alias-home.md");
    let alias_second = project.join("alias-second.md");
    std::fs::hard_link(&proj_agents, &alias_proj_agents)?;
    std::fs::hard_link(&proj_vibe, &alias_proj_vibe)?;
    std::fs::hard_link(&home_skill, &alias_home)?;
    std::fs::hard_link(&second_skill, &alias_second)?;

    // Ordinary hard-linked files (like package manager caches) must stay allowed.
    let cache_pkg = project.join("cache/pkg.js");
    let node_pkg = project.join("node_modules/pkg/index.js");
    std::fs::create_dir_all(cache_pkg.parent().expect("cache"))?;
    std::fs::create_dir_all(node_pkg.parent().expect("node_modules"))?;
    std::fs::write(&cache_pkg, "export default 1;\n")?;
    std::fs::hard_link(&cache_pkg, &node_pkg)?;

    let layout = Layout::new(&home, &project)?.with_rule_roots(&[second])?;
    let permits = |_: &Path, _: bool| Ok(());

    for alias in [
        &alias_proj_agents,
        &alias_proj_vibe,
        &alias_home,
        &alias_second,
    ] {
        for access in [Access::Write, Access::Unknown] {
            assert!(
                layout.check(alias, &project, access, &permits).is_some(),
                "expected refusal for hard-linked skill {} ({access:?})",
                alias.display()
            );
        }
        assert_eq!(
            layout.check(alias, &project, Access::Read, &permits),
            None,
            "reading hard-linked skill {} should stay allowed",
            alias.display()
        );
        let cmd = format!("echo x > {}", alias.display());
        assert!(
            check_command("bash", &layout, &cmd, None, &permits).is_some(),
            "expected shell refusal for {cmd}"
        );
    }

    assert_eq!(
        layout.check(&node_pkg, &project, Access::Write, &permits),
        None,
        "ordinary hard-linked project file should not be refused"
    );
    assert_eq!(
        check_command(
            "bash",
            &layout,
            &format!("echo x > {}", node_pkg.display()),
            None,
            &permits
        ),
        None
    );
    Ok(())
}

#[test]
fn hard_linked_global_agents_skill_refuses_hook_writes() -> std::io::Result<()> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let agents_home = temp.path().join("agents-home");
    let global_skill = agents_home.join("skills/global/SKILL.md");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    std::fs::create_dir_all(global_skill.parent().expect("skill dir"))?;
    std::fs::write(&global_skill, "---\nname: global\n---\n")?;

    let alias_global = project.join("alias-global.md");
    std::fs::hard_link(&global_skill, &alias_global)?;

    let endpoint = home.join("absent-endpoint.json");
    for (tool_name, tool_input) in [
        (
            "file_system.write_file",
            serde_json::json!({ "path": alias_global }),
        ),
        (
            "file_system.bash",
            serde_json::json!({ "command": format!("echo x > {}", alias_global.display()) }),
        ),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_vw-agent-tools"))
            .args(["guard", "folder", "--endpoint-file"])
            .arg(&endpoint)
            .env("VIBE_HOME", &home)
            .env("AGENTS_HOME", &agents_home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let payload = serde_json::json!({
            "session_id": "test",
            "cwd": project,
            "tool_name": tool_name,
            "tool_call_id": "skill-link-test",
            "tool_input": tool_input,
        });
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(payload.to_string().as_bytes())?;
        let output = child.wait_with_output()?;
        assert!(output.status.success(), "{tool_name}: {output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("deny"),
            "{tool_name} allowed hard link into AGENTS_HOME/skills: {stdout}"
        );
    }
    Ok(())
}
