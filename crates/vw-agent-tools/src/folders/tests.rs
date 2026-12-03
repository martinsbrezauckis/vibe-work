//! Portable folder-guard regressions: Windows prefix text must survive glob extraction, and real errors refuse.
//! Depends on the parent folder module and std; called by the crate test harness on every platform.

use super::*;

#[path = "rule_reason_tests.rs"]
mod rule_reason;
#[path = "selected_runtime_tests.rs"]
mod runtime;

#[test]
fn an_unparseable_home_path_keeps_the_own_folder_refusal() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    let layout = Layout::new(&home, &project)?;
    let permits = |_: &Path, _: bool| Ok(());
    let invalid_home = home.join("x.txt\0code-tail");
    let reason = layout
        .check(&invalid_home, &project, Access::Unknown, &permits)
        .expect("invalid path must be refused");
    assert!(reason.starts_with("Not run: Vibe Work's own"), "{reason}");
    let invalid_outside = project.join("x.txt\0code-tail");
    let reason = layout
        .check(&invalid_outside, &project, Access::Unknown, &permits)
        .expect("invalid path must be refused");
    assert!(reason.contains("could not resolve"), "{reason}");
    Ok(())
}

#[test]
fn an_unreadable_rule_root_keeps_the_own_folder_refusal() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    let layout =
        Layout::new(&home, &project)?.with_rule_roots(&[temp.path().join("broken\0root")])?;
    let permits = |_: &Path, _: bool| Ok(());
    let reason = layout
        .check(
            &home.join("ordinary.txt"),
            &project,
            Access::Write,
            &permits,
        )
        .expect("home path must be refused");
    assert!(reason.starts_with("Not run: Vibe Work's own"), "{reason}");
    let reason = layout
        .check(
            &project.join("ordinary.txt"),
            &project,
            Access::Write,
            &permits,
        )
        .expect("unreadable rule root must refuse write");
    assert!(
        reason.contains("could not check the user's tool-rule files"),
        "{reason}"
    );
    Ok(())
}

#[test]
fn effective_skill_roots_match_pinned_vibe_order_even_before_creation() {
    let vibe = Path::new("/home/test/vibe");
    let agents = Path::new("/home/test/agents/skills");
    let project = Path::new("/work/project");
    assert_eq!(
        effective_skill_roots(vibe, Some(agents), None),
        [vibe.join("skills"), agents.to_path_buf()]
    );
    assert_eq!(
        effective_skill_roots(vibe, Some(agents), Some(project)),
        [project.join(".vibe/skills"), project.join(".agents/skills")]
    );
    assert!(names_global_agents_skill(
        &agents.join("new/SKILL.md"),
        Some(agents)
    ));
    assert!(names_global_agents_skill(
        agents.parent().expect("Agents home"),
        Some(agents)
    ));
}

#[test]
fn every_project_skill_root_refuses_agent_mutations_but_allows_reads() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().join("project");
    let home = temp.path().join("app-data/vibe-home");
    for skill in [".agents/skills/mine/SKILL.md", ".vibe/skills/mine/SKILL.md"] {
        let file = project.join(skill);
        std::fs::create_dir_all(file.parent().expect("skill parent"))?;
        std::fs::write(&file, "---\nname: mine\n---\n")?;
    }
    let layout = Layout::new(&home, &project)?;
    let permits = |_: &Path, _: bool| Ok(());
    for root in [project.join(".agents"), project.join(".vibe")] {
        for path in [
            root.clone(),
            root.join("skills/mine/SKILL.md"),
            root.join("skills/new/SKILL.md"),
        ] {
            assert!(
                layout
                    .check(&path, &project, Access::Read, &permits)
                    .is_none()
            );
            for access in [Access::Write, Access::Unknown] {
                let reason = layout
                    .check(&path, &project, access, &permits)
                    .expect("skill write refused");
                // The bare `.vibe` folder is reserved; it is not itself a rule file.
                let rules_folder = path == project.join(".vibe");
                assert!(
                    reason.contains(if rules_folder {
                        "this is a reserved Vibe settings location"
                    } else {
                        "propose_protected_change"
                    }),
                    "{path:?}: {reason}"
                );
            }
        }
    }
    assert!(
        layout
            .check(
                &project.join("src/main.rs"),
                &project,
                Access::Write,
                &permits
            )
            .is_none()
    );
    Ok(())
}

#[test]
fn skill_roots_are_refused_through_native_imported_and_shell_paths() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().join("project");
    let home = temp.path().join("app-data/vibe-home");
    std::fs::create_dir_all(project.join(".agents/skills"))?;
    let layout = Layout::new(&home, &project)?;
    let permits = |_: &Path, _: bool| Ok(());
    let input = serde_json::json!({"file_path": ".agents/skills/new/SKILL.md"});
    assert!(check_tool_input(&layout, &input, Access::Write, &permits).is_some());
    let imported = serde_json::json!({"destination": project.join(".agents/skills/new/SKILL.md")});
    assert!(check_tool_input(&layout, &imported, Access::Unknown, &permits).is_some());
    let shell = "cat > .agents/skills/new/SKILL.md";
    assert!(check_command("bash", &layout, shell, Some(temp.path()), &permits).is_some());
    assert!(check_tool_input(&layout, &input, Access::Read, &permits).is_none());
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlink_alias_into_a_skill_root_is_refused() -> std::io::Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let project = temp.path().join("project");
    let home = temp.path().join("app-data/vibe-home");
    let skill = project.join(".agents/skills/mine/SKILL.md");
    std::fs::create_dir_all(skill.parent().expect("skill parent"))?;
    std::fs::write(&skill, "---\nname: mine\n---\n")?;
    symlink(project.join(".agents/skills"), project.join("alias"))?;
    let layout = Layout::new(&home, &project)?;
    let permits = |_: &Path, _: bool| Ok(());
    assert!(
        layout
            .check(
                &project.join("alias/mine/SKILL.md"),
                &project,
                Access::Write,
                &permits
            )
            .is_some()
    );
    Ok(())
}

#[test]
fn ordinary_writes_cannot_change_person_rule_sources_or_their_links() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let config_dir = project.join(".vibe");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(config_dir.join("agents"))?;
    let config = config_dir.join("config.toml");
    let profile = config_dir.join("agents/custom.toml");
    // Before the hook learns a second workspace root, its rule-like path is reserved but unverified.
    let second_project = temp.path().join("second-project");
    let second_config = second_project.join(".vibe/config.toml");
    std::fs::create_dir_all(second_config.parent().expect("config parent"))?;
    std::fs::write(&second_config, "[tools.bash]\npermission='never'\n")?;
    std::fs::write(&config, "[tools.bash]\npermission='never'\n")?;
    std::fs::write(&profile, "[tools.write_file]\npermission='ask'\n")?;
    let hard_link = project.join("config-hard-link.toml");
    std::fs::hard_link(&config, &hard_link)?;
    let layout = Layout::new(&home, &project)?;
    let permits = |_: &Path, _: bool| Ok(());
    for path in [&config, &profile, &hard_link, &second_config] {
        assert_eq!(layout.check(path, &project, Access::Read, &permits), None);
        for access in [Access::Write, Access::Unknown] {
            let refusal = layout.check(path, &project, access, &permits);
            let expected = if path == &profile || path == &second_config {
                "this is a reserved Vibe settings location"
            } else {
                "this file sets the user's tool rules"
            };
            assert!(
                refusal
                    .as_deref()
                    .is_some_and(|text| text.contains(expected)),
                "{path:?} {access:?}: {refusal:?}"
            );
        }
    }
    #[cfg(unix)]
    {
        let link = project.join("config-symbolic-link.toml");
        std::os::unix::fs::symlink(&config, &link)?;
        assert!(
            layout
                .check(&link, &project, Access::Write, &permits)
                .as_deref()
                .is_some_and(|text| text.contains("tool rules"))
        );
    }
    assert_eq!(
        layout.check(
            &project.join("notes.txt"),
            &project,
            Access::Write,
            &permits
        ),
        None
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn linked_rule_sources_and_targets_in_every_workspace_root_refuse_writes() -> std::io::Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    let outside = temp.path().join("outside");
    for dir in [&home, &first, &second, &outside] {
        std::fs::create_dir_all(dir)?;
    }
    let mut pairs = Vec::new();
    for (named, target) in [
        (home.join("config.toml"), outside.join("home.toml")),
        (first.join(".vibe/config.toml"), outside.join("first.toml")),
        (
            second.join(".vibe/config.toml"),
            outside.join("second.toml"),
        ),
    ] {
        std::fs::create_dir_all(named.parent().expect("rule parent"))?;
        std::fs::write(&target, "[tools.write_file]\npermission='never'\n")?;
        symlink(&target, &named)?;
        pairs.push((named, target));
    }
    let direct = [
        home.join("agents/accept-edits.toml"),
        first.join(".vibe/agents/accept-edits.toml"),
        second.join(".vibe/agents/accept-edits.toml"),
    ];
    for path in &direct {
        std::fs::create_dir_all(path.parent().expect("profile parent"))?;
        std::fs::write(path, "[tools.write_file]\npermission='ask'\n")?;
    }
    let layout = Layout::new(&home, &first)?.with_rule_roots(&[second])?;
    let permits = |_: &Path, _: bool| Ok(());
    let mut admitted = Vec::new();
    for path in direct
        .iter()
        .chain(pairs.iter().flat_map(|(named, target)| [named, target]))
    {
        assert_eq!(layout.check(path, &first, Access::Read, &permits), None);
        let expected = if direct.contains(path) {
            "this is a reserved Vibe settings location"
        } else {
            "this file sets the user's tool rules"
        };
        let refusal = layout.check(path, &first, Access::Write, &permits);
        if !refusal
            .as_deref()
            .is_some_and(|text| text.contains(expected))
        {
            admitted.push(format!("file {path:?}: {refusal:?}"));
        }
        let command = format!("cat > {}", path.display());
        let refusal = check_command("bash", &layout, &command, None, &permits);
        if !refusal
            .as_deref()
            .is_some_and(|text| text.contains(expected))
        {
            admitted.push(format!("shell {path:?}: {refusal:?}"));
        }
    }
    assert!(admitted.is_empty(), "admitted rule sources: {admitted:#?}");
    Ok(())
}

#[test]
fn app_settings_containing_developer_permissions_stays_outside_agent_tools() -> std::io::Result<()>
{
    let dir = tempfile::tempdir()?;
    let cwd = dir.path().join("repo");
    let app_data = dir.path().join("app-data");
    std::fs::create_dir_all(&cwd)?;
    std::fs::create_dir_all(app_data.join("vibe-home"))?;
    let file = app_data.join("settings.json");
    std::fs::write(&file, br#"{"developerPermissions":true}"#)?;
    let layout = Layout::new(&app_data.join("vibe-home"), &cwd)?;
    let permits = |_: &Path, _: bool| Ok(());
    for access in [Access::Read, Access::Write, Access::Unknown] {
        let refusal = layout
            .check(&file, &cwd, access, &permits)
            .expect("app settings file must stay protected");
        assert!(refusal.contains("app data"), "{access:?}: {refusal}");
    }
    Ok(())
}

#[test]
fn unknown_shell_access_to_rule_source_explains_person_boundary() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let cwd = temp.path().join("project");
    let home = temp.path().join("vibe-home");
    std::fs::create_dir_all(&cwd)?;
    std::fs::create_dir_all(&home)?;
    let file = home.join("config.toml");
    std::fs::write(&file, "[tools.bash]\npermission='never'\n")?;
    let layout = Layout::new(&home, &cwd)?;
    let permits = |_: &Path, _: bool| Ok(());
    assert!(layout.check(&file, &cwd, Access::Read, &permits).is_none());
    let refusal = layout
        .check(&file, &cwd, Access::Unknown, &permits)
        .expect("shell read must be refused");
    assert!(
        refusal.contains("this file sets the user's tool rules"),
        "{refusal}"
    );
    assert!(
        refusal.contains("only the user changes those rules"),
        "{refusal}"
    );
    Ok(())
}

#[test]
fn a_selected_existing_vibe_environment_refuses_every_use_but_reading() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let app = dir.path().join("app/vibe-home");
    let work = dir.path().join("project");
    let selected = dir.path().join("external/vibe-env");
    std::fs::create_dir_all(&app)?;
    std::fs::create_dir_all(&work)?;
    std::fs::create_dir_all(selected.join("lib"))?;
    std::fs::write(selected.join("lib/token.txt"), "fixture")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&work, selected.join("outside"))?;
    let layout = Layout::new_with_runtime(&app, &work, Some(&selected))?;
    let permits = |_: &std::path::Path, _: bool| Ok(());
    for access in [Access::Write, Access::Unknown, Access::Context] {
        assert!(
            layout
                .check(&selected.join("lib/token.txt"), &work, access, &permits)
                .is_some(),
            "selected environment allowed {access:?}"
        );
    }
    let input = serde_json::json!({"path":selected.join("lib/token.txt")});
    assert!(check_tool_input(&layout, &input, Access::Read, &permits).is_none());
    assert!(check_tool_input(&layout, &input, Access::Write, &permits).is_some());
    let shell = format!("cat $(find {} -name token.txt)", selected.display());
    assert!(
        check_command("bash", &layout, &shell, None, &permits).is_some(),
        "the shell can name the selected environment through a substitution"
    );
    #[cfg(unix)]
    assert!(
        layout
            .check(
                &selected.join("outside/ordinary.txt"),
                &work,
                Access::Write,
                &permits
            )
            .is_some()
    );
    assert!(
        layout
            .check(&work.join("ordinary.txt"), &work, Access::Read, &permits)
            .is_none(),
        "the person's ordinary folder was also refused"
    );
    let second_chat = dir.path().join("other-project");
    std::fs::create_dir_all(&second_chat)?;
    let second = Layout::new_with_runtime(&app, &second_chat, Some(&selected))?;
    assert!(
        second
            .check(
                &selected.join("lib/token.txt"),
                &second_chat,
                Access::Write,
                &permits
            )
            .is_some()
    );
    assert!(Layout::new_with_runtime(&app, &work, Some(std::path::Path::new(""))).is_err());
    Ok(())
}

#[test]
fn windows_leading_assignment_is_not_a_folder_path() -> std::io::Result<()> {
    let cwd = std::fs::canonicalize(std::env::temp_dir())?;
    // If the assignment name is treated as a path, it lands inside this guarded root.
    let layout = Layout::new(&cwd.join("R=folder/guarded"), &cwd)?;
    let permits = |_: &Path, _: bool| Ok(());
    for command in [
        "R=folder/guarded/file echo ok",
        r"R=C:\worktrees\project\ac1-git echo ok",
        r#"SRC=$(find "C:/DEVELOPER/vibe-work/project" -name favicon.jpg)"#,
    ] {
        assert_eq!(
            check_segments(
                &layout,
                &crate::killparse_shell::windows_segments(command),
                None,
                &permits,
                false,
            ),
            None,
            "assignment was treated as a folder path: {command}"
        );
    }
    #[cfg(not(windows))]
    {
        // On Linux the exact Windows assignment can be a literal directory name. Guard that name to make
        // the Windows-tokenizer regression fail here too, without needing Windows' invalid-name error.
        let assignment = r"R=C:\worktrees\project\ac1-git";
        let windows_layout = Layout::new(&cwd.join(assignment), &cwd)?;
        assert_eq!(
            check_segments(
                &windows_layout,
                &crate::killparse_shell::windows_segments(&format!("{assignment} echo ok")),
                None,
                &permits,
                false,
            ),
            None,
        );
    }
    assert!(
        check_segments(
            &layout,
            &crate::killparse_shell::windows_segments("echo R=folder/guarded/file"),
            None,
            &permits,
            false,
        )
        .is_some(),
        "a later path-shaped argument must still be checked"
    );
    Ok(())
}

#[test]
fn command_substitutions_are_not_literal_folder_paths() {
    for command in [
        r#"SRC=$(find "C:/DEVELOPER/vibe-work/project" -name favicon.jpg)"#,
        r#"SRC="$(find '/tmp/project/assets' -name favicon.jpg)""#,
        r"SRC=`find /tmp/project/assets -name favicon.jpg`",
        r#"cp "$(find '/tmp/project/assets' -name favicon.jpg)" ./favicon.jpg"#,
    ] {
        let parsed = segments(command);
        let computed = parsed[0]
            .words
            .iter()
            .find(|word| word.expanded)
            .expect("command has a substitution");
        assert!(
            computed_shell_word(computed, &computed.text),
            "substitution was classified as a literal path: {command}"
        );
    }
    for command in [
        r#"SRC=$(find "C:/DEVELOPER/vibe-work/project" -name favicon.jpg)"#,
        r#"SRC=`find "C:\DEVELOPER\vibe-work\project" -name favicon.jpg`"#,
        r#"SRC="$(find 'C:/DEVELOPER/vibe-work/project' -name favicon.jpg)""#,
    ] {
        let parsed = crate::killparse_shell::windows_segments(command);
        assert!(
            computed_shell_word(&parsed[0].words[0], &parsed[0].words[0].text),
            "Windows substitution was classified as a literal path: {command}"
        );
    }
    let literal = &segments(r"cat './actual/file.txt'")[0].words[1];
    assert!(!computed_shell_word(literal, &literal.text));
    assert_eq!(
        shell_path_part(&literal.text, Path::new("/unused-folder")),
        Some("./actual/file.txt")
    );
}

#[test]
fn windows_shell_paths_keep_backslashes_without_changing_bash_escapes() {
    use crate::killparse_shell::windows_segments;

    for path in [
        r"junction\new-file.txt",
        r"#junction\new-file.txt",
        r"junction\..\ui\src\file.txt",
        r"C:\worktrees\other\file.txt",
        r"\\?\C:\worktrees\other\file.txt",
        r"\\server\share\other\file.txt",
        r"\\?\UNC\server\share\other\file.txt",
        r"junction\../ui\src/file.txt",
    ] {
        for spelling in [path.to_owned(), format!("\"{path}\""), format!("'{path}'")] {
            let parsed = windows_segments(&format!("type {spelling}"));
            assert_eq!(parsed[0].words[1].text, path, "{spelling}");
            let parsed = windows_segments(&format!("echo x > {spelling}"));
            assert_eq!(parsed[0].redirects[0].text, path, "{spelling}");
            let parsed = windows_segments(&format!("cd {spelling} && type file.txt"));
            assert_eq!(parsed[0].words[1].text, path, "{spelling}");
            assert_eq!(parsed[1].words[1].text, "file.txt");
        }
    }
    assert_eq!(
        segments(r"cat future\ file.txt")[0].words[1].text,
        "future file.txt"
    );
    assert_eq!(
        segments(r"cat junction\new-file.txt")[0].words[1].text,
        "junctionnew-file.txt"
    );
    assert_eq!(segments(r"type #junction\file.txt")[0].words.len(), 1);
}

#[test]
fn windows_prefix_components_share_one_spelling() {
    use std::ffi::OsStr;
    use std::path::Prefix;

    for prefix in [
        Prefix::Disk(b'C'),
        Prefix::Disk(b'c'),
        Prefix::VerbatimDisk(b'C'),
        Prefix::VerbatimDisk(b'c'),
    ] {
        assert_eq!(
            normalized_prefix(prefix).as_deref(),
            Some(OsStr::new(r"\\?\C:"))
        );
    }
    for prefix in [
        Prefix::UNC(OsStr::new("SeRvEr"), OsStr::new("ShArE")),
        Prefix::VerbatimUNC(OsStr::new("server"), OsStr::new("share")),
    ] {
        assert_eq!(
            normalized_prefix(prefix).as_deref(),
            Some(OsStr::new(r"\\?\UNC\server\share"))
        );
    }
    // Other device namespaces retain their identity; they are not ordinary disk/UNC roots.
    assert_eq!(
        normalized_prefix(Prefix::Verbatim(OsStr::new("Volume{test}"))),
        None
    );
    assert_eq!(
        normalized_prefix(Prefix::DeviceNS(OsStr::new("device"))),
        None
    );
}

#[test]
fn windows_prefix_question_mark_is_not_a_glob() {
    for text in [
        r"C:\Users\Someone\Downloads\VibeWork",
        r"C:/Users/Someone\Downloads/VibeWork",
        r"\\?\C:\Users\Someone\Downloads\VibeWork",
        r"\\server\share\worktrees\repo\copy",
        r"\\?\UNC\server\share\worktrees\repo\copy",
    ] {
        assert_eq!(folder_part(text), text);
        assert_eq!(folder_part(&format!("{text}/*.rs")), format!("{text}/"));
        assert_eq!(
            folder_part(&format!("{text}/file?.rs")),
            format!("{text}/file")
        );
    }
    assert_eq!(folder_part("*.rs"), "");
    assert_eq!(folder_part("src/{a,b}.rs"), "src/");
    assert_eq!(folder_part("src/[ab].rs"), "src/");
}

#[test]
fn raw_mentions_keep_spaces_and_quote_concatenations_in_every_path_form() {
    for root in [
        "/tmp/vibe home",
        "/Users/test/Vibe home",
        "C:/Vibe home",
        r"C:\Vibe home",
        r"C:\ Vibe home",
        r"\\server\share\Vibe home",
        r"\\?\C:\Vibe home",
        r"\\?\UNC\server\share\Vibe home",
    ] {
        let sep = if root.contains('\\') { "\\" } else { "/" };
        let path = format!("{root}{sep}worktrees{sep}project name{sep}own{sep}file.txt");
        for quote in ['\'', '"'] {
            assert_eq!(
                raw_mentions(&format!("cat {quote}{path}{quote}"), root),
                vec![path.clone()]
            );
            assert_eq!(
                raw_mentions(
                    &format!(
                        "echo ok >{quote}{root}{quote}{sep}{quote}worktrees{sep}project name{sep}own{quote}{sep}file.txt"
                    ),
                    root
                ),
                vec![path.clone()]
            );
        }
    }
}

// PREDICT (red before the change): the guard reserved only the app data folder, so the vault beside it
// (`<parent of app data>/Vibe Work Vault/vault`, its key file and blobs) was readable with read_file or a shell
// command, and a chat whose folder was inside the vault could work there.
#[test]
fn the_vault_beside_the_app_data_is_refused_in_every_app_data_layout() -> std::io::Result<()> {
    let base = std::fs::canonicalize(std::env::temp_dir())?
        .join(format!("vault-guard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let permits = |_: &Path, _: bool| Ok(());
    for layout_root in [
        "AppData/Roaming/app.vibework.desktop",
        "Library/Application Support/app.vibework.desktop",
        ".local/share/app.vibework.desktop",
    ] {
        let data = base.join(layout_root);
        let container = data.parent().unwrap().join("Vibe Work Vault");
        let keys = container.join("vault/local-vault-server/repos/default");
        let work = base.join("work");
        for dir in [&data.join("vibe-home"), &keys, &work] {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(keys.join("keyfile.json"), b"synthetic")?;
        let layout = Layout::new(&data.join("vibe-home"), &work)?;
        for path in [
            keys.join("keyfile.json"),
            container.join("vault/profile.json"),
            container.clone(),
        ] {
            for access in [
                Access::Read,
                Access::Write,
                Access::Unknown,
                Access::Context,
            ] {
                let refused = layout.check(&path, &work, access, &permits);
                assert!(
                    refused.as_deref().is_some_and(|r| r.contains("vault")),
                    "{path:?} {access:?}: {refused:?}"
                );
            }
        }
        assert!(
            check_command(
                "bash",
                &layout,
                &format!("cat '{}'", keys.join("keyfile.json").display()),
                None,
                &permits
            )
            .is_some(),
            "a shell read of the key file passed"
        );
        let inside = Layout::new(&data.join("vibe-home"), &container)?;
        assert!(
            inside
                .check(&container, &container, Access::Context, &permits)
                .is_some()
        );
        // A folder beside the vault stays the person's own.
        assert_eq!(
            layout.check(&work.join("notes.txt"), &work, Access::Read, &permits),
            None
        );
    }
    std::fs::remove_dir_all(&base)?;
    Ok(())
}
