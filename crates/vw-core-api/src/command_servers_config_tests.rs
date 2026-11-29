//! Literal executable-path and command-array regressions for the shared stdio config editor.
//! Depends on the editor and temporary config files; run by the core's unit-test target.
use super::*;

#[test]
fn written_executable_is_one_literal_argv_element_on_every_platform() {
    for path in [
        "/Applications/Vibe Work.app/Contents/MacOS/vw-agent-tools",
        "/home/person/Tools with spaces/vw-agent-tools",
        "/home/person/O'Brien/$tools/agent\\tools",
        r"C:\Program Files\Vibe Work\vw-agent-tools.exe",
        r"\\server\shared tools\vw-agent-tools.exe",
    ] {
        let home = tempfile::tempdir().unwrap();
        let entry = CommandEntry {
            command: path.into(),
            args: vec![
                "mcp-vault-env".into(),
                "vibe-work-mcp-0000000000000001".into(),
            ],
            cwd: None,
            env: vec![(
                "VW_HOOK_ENDPOINT_FILE".into(),
                "/private/var/with spaces/endpoint.json".into(),
            )],
        };
        add_command_entry(home.path(), "bound", &entry).unwrap();
        let text = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        let config = text.parse::<toml::Table>().unwrap();
        let rows = read_rows(&config).unwrap();
        assert_eq!(
            rows[0].get("command"),
            Some(&toml::Value::Array(vec![toml::Value::String(path.into())])),
            "Vibe shell-splits string commands; the executable must be a literal argv element"
        );
        assert_eq!(
            command_entry_checked(home.path(), "bound").unwrap(),
            Some(entry.clone())
        );
        assert_eq!(
            update_disabled(home.path(), |_, _| Some(true)).unwrap(),
            ["bound"]
        );
        add_command_entry(home.path(), "second", &entry).unwrap();
        assert_eq!(
            command_entry_checked(home.path(), "bound").unwrap(),
            Some(entry)
        );
    }
}

#[test]
fn command_array_prefix_arguments_are_preserved_before_separate_args() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "[[mcp_servers]]\nname='plain'\ntransport='stdio'\ncommand=['/Tools with spaces/python', '-I']\nargs=['fixture with spaces.py']\n",
    ).unwrap();
    let entry = command_entry_checked(home.path(), "plain")
        .unwrap()
        .unwrap();
    assert_eq!(entry.command, "/Tools with spaces/python");
    assert_eq!(entry.args, ["-I", "fixture with spaces.py"]);
}

#[test]
fn legacy_string_commands_remain_readable() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "[[mcp_servers]]\nname='plain'\ntransport='stdio'\ncommand='/usr/bin/python3'\nargs=[]\n",
    )
    .unwrap();
    assert_eq!(
        command_entry_checked(home.path(), "plain")
            .unwrap()
            .unwrap()
            .command,
        "/usr/bin/python3"
    );
}

#[test]
fn empty_missing_and_malformed_executables_are_refused() {
    let home = tempfile::tempdir().unwrap();
    for command in [
        "",
        "command=''",
        "command=[]",
        "command=['']",
        "command=['   ']",
        "command=['/bin/echo', 1]",
        "command=[1]",
        "command=1",
    ] {
        std::fs::write(
            home.path().join("config.toml"),
            format!("[[mcp_servers]]\nname='plain'\ntransport='stdio'\n{command}\n"),
        )
        .unwrap();
        assert!(
            command_entry_checked(home.path(), "plain").is_err(),
            "accepted {command}"
        );
        assert!(
            update_disabled(home.path(), |_, _| Some(true)).is_err(),
            "edited {command}"
        );
    }
}

#[test]
fn replacing_an_inline_command_keeps_pause_and_timeout_settings() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "mcp_servers=[{name='bound', transport='stdio', command='old', disabled=true, startup_timeout_sec=9}]\n",
    ).unwrap();
    let entry = CommandEntry {
        command: "/Applications/Vibe Work.app/Contents/MacOS/vw-agent-tools".into(),
        args: vec![
            "mcp-vault-env".into(),
            "vibe-work-mcp-0000000000000001".into(),
        ],
        cwd: None,
        env: Vec::new(),
    };
    replace_command_entry(home.path(), "bound", &entry).unwrap();
    let text = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
    let config = text.parse::<toml::Table>().unwrap();
    let rows = read_rows(&config).unwrap();
    assert!(rows[0].get("command").unwrap().is_array());
    assert_eq!(
        rows[0].get("disabled").and_then(toml::Value::as_bool),
        Some(true)
    );
    assert_eq!(
        rows[0]
            .get("startup_timeout_sec")
            .and_then(toml::Value::as_integer),
        Some(9)
    );
    assert_eq!(
        command_entry_checked(home.path(), "bound").unwrap(),
        Some(entry)
    );
}
