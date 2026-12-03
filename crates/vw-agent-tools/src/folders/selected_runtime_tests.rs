//! The selected runtime is readable by native file tools; every other use, including any shell command naming it,
//! is refused. Uses the existing folder guard only; no process is launched and no installed environment is changed.
use super::*;

fn fixture() -> (tempfile::TempDir, Layout, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("project");
    let runtime = root.path().join("selected/venv");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(runtime.join("bin")).unwrap();
    std::fs::write(runtime.join("pyvenv.cfg"), "fixture").unwrap();
    std::fs::write(runtime.join("bin/python"), "fixture").unwrap();
    let layout =
        Layout::new_with_runtime(&root.path().join("app/vibe"), &work, Some(&runtime)).unwrap();
    (root, layout, work, runtime)
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[test]
fn selected_runtime_reads_are_allowed() {
    let (_root, layout, work, runtime) = fixture();
    let path = runtime.join("pyvenv.cfg");
    let input = serde_json::json!({"path":path});
    assert_eq!(
        check_tool_input(&layout, &input, Access::Read, &|_, _| Ok(())),
        None
    );
    assert_eq!(
        layout.check(&path, &work, Access::Read, &|_, _| Ok(())),
        None
    );
    for access in [Access::Write, Access::Unknown, Access::Context] {
        assert!(layout.check(&path, &work, access, &|_, _| Ok(())).is_some());
    }
    // A case variant names the same folder where the file system ignores case.
    #[cfg(any(windows, target_os = "macos"))]
    {
        let variant = PathBuf::from(path.to_string_lossy().to_uppercase());
        assert!(
            layout
                .check(&variant, &work, Access::Write, &|_, _| Ok(()))
                .is_some()
        );
    }
}

#[test]
fn selected_runtime_read_does_not_override_vault_or_another_chats_copy() {
    let (root, _layout, work, _runtime) = fixture();
    let home = root.path().join("app/vibe");
    let vault = private_vault_container(home.parent().unwrap()).unwrap();
    let other = home.join("worktrees/repo/other");
    for selected in [vault.join("venv"), other.join("venv")] {
        std::fs::create_dir_all(&selected).unwrap();
        let file = selected.join("python");
        std::fs::write(&file, "fixture").unwrap();
        let layout = Layout::new_with_runtime(&home, &work, Some(&selected)).unwrap();
        let refused = |_: &Path, _: bool| Err("another active chat".to_owned());
        assert!(layout.check(&file, &work, Access::Read, &refused).is_some());
    }
}

/// Shell text is not given a launch exemption: every command naming the selected runtime is refused, the plain
/// launch included, as before this change.
#[test]
fn every_shell_command_naming_the_runtime_is_refused() {
    let (_root, layout, _work, runtime) = fixture();
    let file = slashed(&runtime.join("pyvenv.cfg"));
    let python = slashed(&runtime.join("bin/python"));
    let bin = slashed(&runtime.join("bin"));
    let mut commands = vec![
        format!("{python} script.py"),
        format!("{python} -m module args"),
        format!("{python} -c print(1)"),
        format!("'{python}' script.py"),
        format!("rm '{file}'"),
        format!("cp script.py '{file}'"),
        format!("echo changed > '{file}'"),
        format!("cd '{}' && touch new.txt", runtime.display()),
        format!("python3 - <<EOF\nPath('{file}').write_text('changed')\nEOF"),
        format!("python3 - <<EOF\nEOF\r\n{file} == 0\nEOF"),
        format!("python3 - <<EOF\nx = 1 \\\nEOF\n{file} == 0\nEOF"),
        format!("python3 - <<$'EOF'\nEOF\n{file} == 0\nEOF"),
        format!("files=(\n  first\n  {file}\n)"),
        format!("files=({file})"),
        format!("Copy-Item (Get-Item x) '{file}'"),
        format!("[System.IO.File]::WriteAllText('{file}', 'changed')"),
        format!("'{file}' |\nRemove-Item"),
        format!("'{file}' | & Remove-Item"),
        format!("{python} script.py >| {file}"),
        format!("{python} script.py 1>| {file}"),
        format!("{python} a,\n{file}"),
        format!("{python} --% {file}"),
        format!("X=1 {file}"),
        format!("x{python} script.py"),
        format!("{bin}/pyth* script.py"),
        format!("{bin}/../bin/python script.py"),
        format!("bash <<< '{file}'"),
        format!("python3 <<< \"open('{file}', 'w')\""),
    ];
    for space in ['\u{a0}', '\u{85}', '\u{b}', '\u{c}', '\u{2000}', '\u{200a}'] {
        commands.push(format!("Remove-Item{space}{file}"));
    }
    for command in &commands {
        assert!(
            check_command("bash", &layout, command, None, &|_, _| Ok(())).is_some(),
            "{command:?}"
        );
    }
}
