use super::*;

fn plan(parent: Vec<(OsString, OsString)>, extra: &[(String, OsString)]) -> EnvPlan<'_> {
    EnvPlan {
        parent,
        extra,
        vibe_home: Path::new("/vh"),
        home: None,
        key: None,
        mcp_token: None,
    }
}

fn value(env: &[(OsString, OsString)], name: &str) -> Option<OsString> {
    env.iter()
        .find(|(existing, _)| same_name(existing, OsStr::new(name)))
        .map(|(_, value)| value.clone())
}

#[test]
fn redirected_core_foundation_home_reaches_the_child_only_when_set() {
    let parent = vec![("CFFIXED_USER_HOME".into(), "/isolated/home".into())];
    let env = build_env(&plan(parent, &[])).unwrap();
    assert_eq!(
        value(&env, "CFFIXED_USER_HOME"),
        Some("/isolated/home".into())
    );
    let env = build_env(&plan(Vec::new(), &[])).unwrap();
    assert_eq!(value(&env, "CFFIXED_USER_HOME"), None);
}

#[test]
fn windows_alone_gets_gits_standard_input_from_the_null_device() {
    assert_eq!(
        platform_vars(true),
        &[(vw_agent_tools::agent_env::GIT_STDIN_VAR, "NUL")]
    );
    assert_eq!(platform_vars(false), []);
}

#[test]
fn an_inherited_or_explicit_git_stdin_redirect_never_sets_the_value() {
    let parent = vec![
        (
            OsString::from("GIT_REDIRECT_STDIN"),
            OsString::from("C:\\evil.txt"),
        ),
        (OsString::from("git_redirect_stdin"), OsString::from("off")),
    ];
    let env = build_env(&plan(parent, &[])).unwrap();
    let ours = value(&env, "GIT_REDIRECT_STDIN");
    if cfg!(windows) {
        assert_eq!(ours, Some(OsString::from("NUL")));
        let spellings = env
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("GIT_REDIRECT_STDIN"))
            .count();
        assert_eq!(spellings, 1, "one spelling, ours");
    } else {
        assert_eq!(ours, None, "never on Linux or macOS, also not inherited");
    }
    let extra = [("GIT_REDIRECT_STDIN".to_owned(), OsString::from("NUL"))];
    assert_eq!(
        build_env(&plan(Vec::new(), &extra)),
        Err(EnvError::Hijack("GIT_REDIRECT_STDIN".to_owned())),
        "only the builder sets it"
    );
}

#[test]
fn cli_oidc_stays_off_with_an_app_managed_api_key() {
    let parent = vec![(
        OsString::from("VIBE_CLI_OIDC_ENABLED"),
        OsString::from("true"),
    )];
    let env = build_env(&plan(parent, &[])).unwrap();
    assert_eq!(value(&env, "VIBE_CLI_OIDC_ENABLED"), Some("false".into()));
    let extra = [("VIBE_CLI_OIDC_ENABLED".to_owned(), "true".into())];
    assert_eq!(
        build_env(&plan(Vec::new(), &extra)),
        Err(EnvError::Experiment("VIBE_CLI_OIDC_ENABLED".to_owned()))
    );
}

#[test]
fn selected_runtime_location_is_owned_by_the_launcher() {
    let name = vw_agent_tools::folders::SELECTED_RUNTIME_ENV;
    let parent = vec![(name.into(), "/untrusted/runtime".into())];
    let env = build_env(&plan(parent, &[])).unwrap();
    assert_eq!(value(&env, name), None);
    let extra = [(name.to_owned(), "/untrusted/runtime".into())];
    assert_eq!(
        build_env(&plan(Vec::new(), &extra)),
        Err(EnvError::PinnedSetting(name.to_owned()))
    );
}

#[test]
fn remote_plugins_are_forced_off_in_the_child_environment() {
    let env = build_env(&plan(Vec::new(), &[])).unwrap();
    assert_eq!(
        value(&env, "VIBE_EXPERIMENTAL_ENABLE_REMOTE_PLUGINS"),
        Some("false".into())
    );
}

#[test]
fn goal_tools_are_disabled_in_every_child_environment() -> Result<(), EnvError> {
    let parent = vec![(OsString::from("VIBE_DISABLED_TOOLS"), OsString::from("[]"))];
    let env = build_env(&plan(parent, &[]))?;
    let expected = OsString::from("[\"get_goal\",\"create_goal\",\"update_goal\"]");
    assert_eq!(value(&env, "VIBE_DISABLED_TOOLS"), Some(expected.clone()));
    let env = build_env(&plan(Vec::new(), &[]))?;
    assert_eq!(value(&env, "VIBE_DISABLED_TOOLS"), Some(expected));
    let extra = [("VIBE_DISABLED_TOOLS".to_owned(), "[]".into())];
    assert_eq!(
        build_env(&plan(Vec::new(), &extra)),
        Err(EnvError::PinnedSetting("VIBE_DISABLED_TOOLS".to_owned()))
    );
    Ok(())
}

/// The real pinned Vibe registry, read through Vibe's own environment config layer with the exact value this
/// builder gives every Vibe child: no goal tool reaches the model, ordinary tools stay, and a saved goal
/// reopens paused without starting a turn. Inherited `VIBE_*` names are removed so only the pin is read.
#[test]
fn pinned_vibe_offers_no_goal_tools_with_the_child_environment() -> Result<(), EnvError> {
    let env = build_env(&plan(Vec::new(), &[]))?;
    let disabled = value(&env, "VIBE_DISABLED_TOOLS").unwrap();
    let python = std::env::var_os("VIBE_PYTHON").map_or_else(
        || {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../data")
                .join(format!(
                    "vibe-{}/venv",
                    include_str!("../../../tools/public/codegen/vibe.pin").trim()
                ))
                .join(if cfg!(windows) {
                    "Scripts/python.exe"
                } else {
                    "bin/python"
                })
        },
        std::path::PathBuf::from,
    );
    let mut command = std::process::Command::new(python);
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("VIBE_")
        {
            command.env_remove(name);
        }
    }
    let output = command
        .args(["-I", "-B"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/public/python/test_goal_tools_off.py"
        ))
        .env("VIBE_DISABLED_TOOLS", disabled)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
