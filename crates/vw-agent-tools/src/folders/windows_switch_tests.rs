//! Windows non-filename arguments stay usable while protected paths stay refused.
//! Uses the folder guard and temporary local files; run by the Windows unit harness.

use super::*;

#[test]
fn windows_markup_is_not_a_file_path() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app-data/vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    let layout = Layout::new(&home, &project)?;
    for command in [
        "Write-Output '<x/>'",
        "Write-Output '<html>fixture</html>'",
        "Write-Output 'a/<b>'",
        "Write-Output 'a/b:c'",
        "Write-Output 'a/b\"c'",
        "Write-Output '<x>'",
        "Write-Output 'https://example.com/a'",
        "Get-ChildItem src/*.rs",
        "",
    ] {
        assert_eq!(
            check_command("bash", &layout, command, None, &|_, _| Ok(())),
            None,
            "{command}"
        );
    }
    Ok(())
}

#[test]
fn windows_identity_fix_keeps_protected_spellings_refused() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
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
            format!("type '{}\\secret.txt'", home.display()),
            format!("Set-Content '{}\\.ViBe\\CoNfIg.ToMl' x", project.display()),
        ] {
            let refusal = check_command("bash", &layout, &command, None, &|_, _| {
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
