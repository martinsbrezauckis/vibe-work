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
