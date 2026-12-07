//! Windows shell switches and non-filename arguments stay usable while protected paths stay refused.
//! Uses the folder guard and temporary local files; run by the Windows unit harness.

use super::*;

#[test]
fn windows_command_switches_are_not_drive_paths() -> std::io::Result<()> {
    let temp = tempfile::Builder::new().prefix("vw switch ").tempdir()?;
    let home = temp.path().join("app-data/vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    let layout = Layout::new(&home, &project)?;
    let mut refusals = Vec::new();
    for command in [
        "cmd /c echo hi",
        "cmd.exe /d /c echo hi",
        "cmd /s /c echo hi",
        "findstr /c:\"text\" file.txt",
        "choice /c yn",
        "xcopy /c source target",
        "net help /c",
        "cmd /k echo hi",
        "Write-Output /d",
        "Write-Output /e",
        "Write-Output /s",
        "Write-Output /cTEXT",
        "findstr /C:\"text\" file.txt",
    ] {
        if let Some(reason) = check_command("powershell", &layout, command, None, &|_, _| Ok(())) {
            refusals.push(format!("{command}: {reason}"));
        }
    }
    assert!(refusals.is_empty(), "{refusals:#?}");
    Ok(())
}

#[test]
fn windows_switch_fix_keeps_protected_spellings_refused() -> std::io::Result<()> {
    let temp = tempfile::Builder::new().prefix("vw switch ").tempdir()?;
    let home = temp.path().join("app-data/vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(project.join(".vibe"))?;
    std::fs::write(project.join(".vibe/config.toml"), "# rules")?;
    let layout = Layout::new(&home, &project)?;
    let home_text = home.to_string_lossy().replace('\\', "/");
    let home_text = home_text.strip_prefix("//?/").unwrap_or(&home_text);
    let msys = format!("/{}{}", home_text[..1].to_lowercase(), &home_text[2..]);
    for permits_edits in [false, true] {
        for command in [
            format!("type '{msys}/secret.txt'"),
            format!(
                "findstr /c:\"{}\" normal.txt",
                home.join("secret.txt").display()
            ),
            format!("cmd /c type '{}\\secret.txt'", home.display()),
            format!("Set-Content '{}\\.ViBe\\CoNfIg.ToMl' x", project.display()),
        ] {
            let refusal = check_command("powershell", &layout, &command, None, &|_, _| {
                if permits_edits {
                    Ok(())
                } else {
                    Err("ask".into())
                }
            });
            assert!(refusal.is_some(), "{command}");
        }
    }
    Ok(())
}

// Git Bash turns `cmd /c` into `cmd C:/`: the drive root stays refused, but the reason names the cause and the fix.
#[test]
fn git_bash_cmd_switch_refusal_names_the_cause_and_the_fix() -> std::io::Result<()> {
    let temp = tempfile::Builder::new().prefix("vw switch ").tempdir()?;
    let home = temp.path().join("app-data/vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    let layout = Layout::new(&home, &project)?;
    let permits = |_: &Path, _: bool| Ok(());
    // Only drives the guard refuses on the guest (C: holds the temp folder, `/k` would be K:/ and may not exist).
    for (command, want) in [
        (
            "cmd /c dir",
            "Not run: Git Bash turned `cmd /c` into `cmd C:/`. Write `cmd //c <command>` or run the command without cmd.",
        ),
        (
            "cmd.exe /C dir",
            "Not run: Git Bash turned `cmd /C` into `cmd C:/`. Write `cmd //c <command>` or run the command without cmd.",
        ),
        (
            "cmd /d /c dir",
            "Not run: Git Bash turned `cmd /d /c` into `cmd D:/ C:/`. Write `cmd //d //c <command>` or run the command without cmd.",
        ),
    ] {
        let reason = check_command("bash", &layout, command, None, &permits)
            .unwrap_or_else(|| panic!("no longer refused: {command}"));
        assert_eq!(reason, want, "{command}");
    }
    Ok(())
}

#[test]
fn other_drive_root_refusals_keep_the_app_data_text() -> std::io::Result<()> {
    let temp = tempfile::Builder::new().prefix("vw switch ").tempdir()?;
    let home = temp.path().join("app-data/vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    let layout = Layout::new(&home, &project)?;
    let permits = |_: &Path, _: bool| Ok(());
    let drive = home.to_string_lossy().chars().next().unwrap_or('C');
    for command in [
        format!("dir {drive}:/"),
        format!("ls '{drive}:\\'"),
        format!("cmd {drive}:/ dir"),
        format!("dir /{}", drive.to_ascii_lowercase()),
    ] {
        let reason = check_command("bash", &layout, &command, None, &permits)
            .unwrap_or_else(|| panic!("not refused: {command}"));
        assert!(
            reason.contains("own app data") && !reason.contains("Git Bash turned"),
            "{command}: {reason}"
        );
    }
    // `cmd //c dir` is not a drive: it behaves as before (not refused).
    assert_eq!(
        check_command("bash", &layout, "cmd //c dir", None, &permits),
        None
    );
    Ok(())
}
