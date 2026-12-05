//! Tests that secret-command guard rendering preserves arguments after a leading `#`.
//! Depends on: `vw_core_api` (`secret_run`, `secret_dialog`), `vw_agent_tools` (`folders`). Called by: `cargo test -p vw-core-api`.

use std::path::Path;
use vw_agent_tools::folders::{self, Layout};

#[test]
fn hash_prefixed_argument_does_not_comment_out_later_arguments_for_guards() -> std::io::Result<()> {
    let temp = tempfile::tempdir()?;
    let home = temp.path().join("app/vibe-home");
    let project = temp.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(project.join(".vibe"))?;
    let config = project.join(".vibe/config.toml");
    std::fs::write(&config, "[tools.bash]\npermission = \"ask\"\n")?;

    let layout = Layout::new(&home, &project)?;
    let permits = |_: &Path, _: bool| Ok(());

    for args in [
        vec!["#tag".to_owned(), ".vibe/config.toml".to_owned()],
        vec![
            "#note".to_owned(),
            home.join("secrets.toml").display().to_string(),
        ],
    ] {
        let rendered = super::secret_run::command_text("env", &args);
        assert!(
            folders::check_command("bash", &layout, &rendered, None, &permits).is_some(),
            "command after `#` bypassed bash folder guard: {rendered}"
        );
    }

    let summary = super::secret_dialog::summary(
        "secret check",
        &project.to_string_lossy(),
        &project,
        &["API_KEY".to_owned()],
        "env",
        &["#tag".to_owned(), ".vibe/config.toml".to_owned()],
    );
    assert!(
        summary.contains("#tag") && summary.contains(".vibe/config.toml"),
        "{summary}"
    );
    Ok(())
}
