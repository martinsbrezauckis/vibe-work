//! Verified rule sources get the tool-rule reason. Unverified rule-like locations get a reserved-location reason;
//! a skill or other file in a `.vibe` folder keeps its own reason.
//! Depends on the parent folder module and std; called by the crate test harness on every platform.

use super::*;

const RULES: &str = "this file sets the user's tool rules";
const RESERVED: &str = "this is a reserved Vibe settings location";
const SKILL: &str = "this is a skill folder";

fn refusal(layout: &Layout, path: &Path, base: &Path, access: Access) -> String {
    let permits = |_: &Path, _: bool| Ok(());
    layout
        .check(path, base, access, &permits)
        .unwrap_or_else(|| panic!("{path:?} must be refused"))
}

/// If a rule directory cannot be checked, a name alone does not establish the file's role.
#[test]
fn a_rule_like_file_gets_a_reserved_location_reason_when_rule_folders_cannot_be_read()
-> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let second = temp.path().join("second-project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    std::fs::create_dir_all(second.join(".vibe"))?;
    std::fs::write(second.join(".vibe/agents"), "not a folder")?;
    let config = second.join(".vibe/config.toml");
    std::fs::write(&config, "[tools.bash]\npermission='never'\n")?;
    std::fs::create_dir_all(home.join("agents"))?;
    let home_config = home.join("config.toml");
    std::fs::write(&home_config, "")?;
    let layout = Layout::new(&home, &project)?.with_rule_roots(std::slice::from_ref(&second))?;
    for access in [Access::Write, Access::Unknown] {
        for file in [&config, &home_config] {
            let reason = refusal(&layout, file, &project, access);
            assert!(reason.contains(RESERVED), "{file:?}: {reason}");
            assert!(!reason.contains(RULES), "{file:?}: {reason}");
            assert!(
                !reason.contains(SKILL) && !reason.contains("Skills editor"),
                "{reason}"
            );
        }
        // Not a rule file: still refused with the reasons these files had before.
        let note = second.join(".vibe/notes.txt");
        std::fs::write(&note, "")?;
        let reason = refusal(&layout, &note, &project, access);
        assert!(reason.contains(SKILL), "{reason}");
    }
    Ok(())
}

/// When the hook has not yet received the other project roots, a linked config gets the reserved-location reason.
#[cfg(unix)]
#[test]
fn a_linked_config_of_an_unlisted_project_gets_a_reserved_location_reason() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let second = temp.path().join("second-project");
    let rules = temp.path().join("rules/person-rules.toml");
    for dir in [
        &home,
        &project,
        &second.join(".vibe"),
        rules.parent().expect("rules folder"),
    ] {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&rules, "[tools.write_file]\npermission='never'\n")?;
    let config = second.join(".vibe/config.toml");
    std::os::unix::fs::symlink(&rules, &config)?;
    let layout = Layout::new(&home, &project)?;
    for access in [Access::Write, Access::Unknown] {
        let reason = refusal(&layout, &config, &project, access);
        assert!(reason.contains(RESERVED), "{reason}");
        assert!(!reason.contains(RULES), "{reason}");
        assert!(
            !reason.contains(SKILL) && !reason.contains("Skills editor"),
            "{reason}"
        );
    }
    // The skills of that project keep the reason they have always had.
    let skill = second.join(".vibe/skills/mine/SKILL.md");
    std::fs::create_dir_all(skill.parent().expect("skill folder"))?;
    std::fs::write(&skill, "---\nname: mine\n---\n")?;
    assert!(refusal(&layout, &skill, &project, Access::Write).contains("propose_protected_change"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn an_unlisted_fixture_is_not_called_a_user_rule_source() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let fixture = project.join("examples/.vibe/config.toml");
    let target = project.join("sample.toml");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(fixture.parent().expect("fixture folder"))?;
    std::fs::write(&target, "[tools.bash]\npermission='never'\n")?;
    std::os::unix::fs::symlink(&target, &fixture)?;
    let layout = Layout::new(&home, &project)?;
    for access in [Access::Write, Access::Unknown] {
        let reason = refusal(&layout, &fixture, &project, access);
        assert!(reason.contains(RESERVED), "{reason}");
        assert!(!reason.contains(RULES), "{reason}");
    }
    Ok(())
}

#[test]
fn a_regular_fixture_is_not_called_a_user_rule_source() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let fixture = project.join("examples/.vibe/config.toml");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(fixture.parent().expect("fixture folder"))?;
    std::fs::write(&fixture, "[tools.bash]\npermission='never'\n")?;
    let layout = Layout::new(&home, &project)?;
    for access in [Access::Write, Access::Unknown] {
        let reason = refusal(&layout, &fixture, &project, access);
        assert!(reason.contains(RESERVED), "{reason}");
        assert!(!reason.contains(RULES), "{reason}");
    }
    Ok(())
}

#[test]
fn an_agents_directory_is_not_called_a_rule_file() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let agents = project.join(".vibe/agents");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&agents)?;
    let layout = Layout::new(&home, &project)?;
    for access in [Access::Write, Access::Unknown] {
        let reason = refusal(&layout, &agents, &project, access);
        assert!(reason.contains(RESERVED), "{reason}");
        assert!(!reason.contains(RULES), "{reason}");
    }
    Ok(())
}

#[test]
fn an_inactive_or_unknown_profile_is_not_claimed_as_this_chats_rule() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let profile = project.join(".vibe/agents/custom.toml");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(profile.parent().expect("profile folder"))?;
    std::fs::write(&profile, "[tools.bash]\npermission='never'\n")?;
    let layout = Layout::new(&home, &project)?;
    let reason = refusal(&layout, &profile, &project, Access::Write);
    assert!(reason.contains(RESERVED), "{reason}");
    assert!(!reason.contains(RULES), "{reason}");
    Ok(())
}

#[test]
fn a_known_second_root_is_still_named_as_a_rule_source() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let second = temp.path().join("second-project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    std::fs::create_dir_all(second.join(".vibe"))?;
    let config = second.join(".vibe/config.toml");
    std::fs::write(&config, "[tools.bash]\npermission='never'\n")?;
    let layout = Layout::new(&home, &project)?.with_rule_roots(&[second])?;
    let reason = refusal(&layout, &config, &project, Access::Write);
    assert!(reason.contains(RULES), "{reason}");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_known_second_root_config_keeps_its_reason_through_links() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    let second = temp.path().join("second-project");
    let config = second.join(".vibe/config.toml");
    let target = temp.path().join("rules/person.toml");
    let hardlink = temp.path().join("rules/person-alias.toml");
    for dir in [
        &home,
        &project,
        config.parent().unwrap(),
        target.parent().unwrap(),
    ] {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&target, "[tools.bash]\npermission='never'\n")?;
    std::os::unix::fs::symlink(&target, &config)?;
    std::fs::hard_link(&target, &hardlink)?;
    let layout = Layout::new(&home, &project)?.with_rule_roots(&[second])?;
    for path in [&config, &target, &hardlink] {
        let reason = refusal(&layout, path, &project, Access::Write);
        assert!(reason.contains(RULES), "{path:?}: {reason}");
    }
    Ok(())
}

#[test]
fn only_the_files_vibe_reads_rules_from_are_named_as_rule_sources() {
    let home = Path::new("/app/vibe-home");
    for yes in [
        "/p/.vibe/config.toml",
        "/p/.vibe/agents/accept-edits.toml",
        "/app/vibe-home/config.toml",
        "/app/vibe-home/agents/custom.toml",
        "/app/vibe-home/managed_config_cache.json",
    ] {
        assert!(
            rule_sources::names_rule_source(home, Path::new(yes)),
            "{yes}"
        );
    }
    for no in [
        "/p/.vibe/skills/mine/SKILL.md",
        "/p/.vibe/notes.txt",
        "/p/config.toml",
        "/p/.vibe/agents/readme.md",
        "/p/.vibe/sub/config.toml",
        "/p/.vibe/managed_config_cache.json",
        "/app/vibe-home/skills/x.toml",
    ] {
        assert!(
            !rule_sources::names_rule_source(home, Path::new(no)),
            "{no}"
        );
    }
}
