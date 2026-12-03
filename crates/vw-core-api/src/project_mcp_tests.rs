//! Decision tests for project MCP inspection, independent of Vibe's process.

use super::{
    Risk, absolute, add_workspace_roots, check_checkout, config_risk, must_read_unknown_session,
    plugin_risk, worktree_target,
};
#[cfg(unix)]
use super::{like_vibe, views};
use serde_json::json;

fn project(text: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".vibe")).unwrap();
    std::fs::write(dir.path().join(".vibe/config.toml"), text).unwrap();
    dir
}

#[test]
fn both_vibe_toml_forms_block_stdio_including_disabled_rows() {
    for config in [
        "[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\n",
        "mcp_servers = [{name='cmd', transport='stdio', command='/bin/echo'}]\n",
    ] {
        let folder = project(config);
        assert_eq!(config_risk(folder.path()), Some(Risk::Command));
    }
    for config in [
        "[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\ndisabled=true\n",
        "mcp_servers = [{name='cmd', transport='stdio', command='/bin/echo', disabled=true}]\n",
    ] {
        let folder = project(config);
        assert_eq!(config_risk(folder.path()), Some(Risk::Command));
    }
}

#[test]
fn unsupported_shapes_fail_closed_without_blocking_clean_or_remote_config() {
    for config in [
        "mcp_servers = 'not an array'\n",
        "mcp_servers = [42]\n",
        "mcp_servers = [{name='unknown'}]\n",
        "[[mcp_servers]]\nname='odd'\ntransport='http'\ncommand='/bin/echo'\n",
        "[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\ndisabled='false'\n",
        "[[mcp_servers]\n",
    ] {
        let folder = project(config);
        assert_eq!(config_risk(folder.path()), Some(Risk::Uncheckable));
    }
    for config in [
        "active_model = 'safe'\n",
        "[[mcp_servers]]\nname='remote'\ntransport='http'\nurl='https://example.invalid/mcp'\n",
    ] {
        let folder = project(config);
        assert_eq!(config_risk(folder.path()), None);
    }
}

#[test]
fn nearest_project_config_wins_and_parent_is_checked_if_nearer_one_is_missing() {
    let folder = project("[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\n");
    let child = folder.path().join("child");
    std::fs::create_dir_all(&child).unwrap();
    assert_eq!(config_risk(&child), Some(Risk::Command));
    std::fs::create_dir_all(child.join(".vibe")).unwrap();
    std::fs::write(child.join(".vibe/config.toml"), "active_model='safe'\n").unwrap();
    assert_eq!(config_risk(&child), None);
}

#[test]
fn existing_worktree_is_inspected_and_future_worktree_moves_are_refused() {
    let root = std::path::Path::new("/safe/project");
    assert_eq!(worktree_target(None, root), Ok(None));
    assert_eq!(
        worktree_target(Some(&serde_json::Value::Null), root),
        Ok(None)
    );
    assert_eq!(
        worktree_target(Some(&json!({"kind":"existing","cwd":"../linked"})), root),
        Ok(Some(std::path::PathBuf::from("/safe/project/../linked")))
    );
    for value in [
        json!({"kind":"auto"}),
        json!({"kind":"existing","cwd":""}),
        json!({"kind":"existing"}),
    ] {
        assert_eq!(worktree_target(Some(&value), root), Err(Risk::WorktreeMove));
    }
    assert_eq!(
        worktree_target(
            Some(&json!({"kind":"create","branch":"a","name":"b"})),
            root
        ),
        Ok(None)
    );
}

#[test]
fn project_plugin_stdio_is_named_and_other_plugin_transports_do_not_block() {
    let root = tempfile::tempdir().unwrap();
    let plugin = root.path().join(".vibe/plugins/probe");
    std::fs::create_dir_all(&plugin).unwrap();
    let file = plugin.join("mcp.json");
    std::fs::write(
        &file,
        r#"{"mcpServers":{"local":{"type":"stdio","command":"sh"}}}"#,
    )
    .unwrap();
    assert_eq!(
        plugin_risk(root.path()),
        Some(Risk::PluginCommand("probe".to_owned(), file.clone()))
    );
    std::fs::write(
        &file,
        r#"{"mcpServers":{"remote":{"type":"http","url":"https://example.invalid"}}}"#,
    )
    .unwrap();
    assert_eq!(plugin_risk(root.path()), None);
    std::fs::write(&file, r#"{"mcpServers":{"local":{"command":"sh"}}}"#).unwrap();
    assert_eq!(plugin_risk(root.path()), Some(Risk::Uncheckable));
}

#[test]
fn extra_workspace_roots_are_project_inputs() {
    let mut roots = std::collections::HashSet::new();
    let default = std::path::Path::new("/safe");
    add_workspace_roots(&mut roots, Some(&json!(["one", "/two"])), default).unwrap();
    assert!(roots.contains(&std::path::PathBuf::from("/safe/one")));
    assert!(roots.contains(&std::path::PathBuf::from("/two")));
    assert_eq!(
        add_workspace_roots(&mut roots, Some(&json!([42])), default),
        Err(Risk::Uncheckable)
    );
}

#[test]
fn an_unlisted_session_folder_is_read_before_plugin_load_or_forced_refresh() {
    let session = json!({"sessionId":"stored"});
    for method in [
        "session/resume",
        "config/read",
        "config/reload",
        "plugin/reload",
        "mcp_catalog/refresh",
        "mcp/refresh",
        "turn/start",
    ] {
        assert!(must_read_unknown_session(method, &session), "{method}");
    }
    assert!(!must_read_unknown_session("config/read", &json!({})));
    assert!(!must_read_unknown_session("session/read", &session));
}

fn checkout_repo() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    vw_changes::prepare_root(&root.path().join("changes")).unwrap();
    git(root.path(), &["init", "-q"]);
    git_commit(root.path(), "empty", true);
    root
}

fn git(root: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn git_commit(root: &std::path::Path, message: &str, allow_empty: bool) {
    let mut args = vec![
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        message,
    ];
    if allow_empty {
        args.push("--allow-empty");
    }
    git(root, &args);
}

fn head(root: &std::path::Path) -> String {
    String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(root)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned()
}

fn commit_config(root: &std::path::Path, text: &str, message: &str) {
    std::fs::create_dir_all(root.join(".vibe")).unwrap();
    std::fs::write(root.join(".vibe/config.toml"), text).unwrap();
    git(root, &["add", ".vibe/config.toml"]);
    git_commit(root, message, false);
}

#[tokio::test]
async fn checkout_preflight_allows_clean_and_http_project_config() {
    let root = checkout_repo();
    assert!(
        check_checkout(root.path().to_path_buf(), head(root.path()))
            .await
            .is_ok()
    );
    commit_config(root.path(), "active_model='safe'\n", "project config");
    assert!(
        check_checkout(root.path().to_path_buf(), head(root.path()))
            .await
            .is_ok()
    );
    commit_config(
        root.path(),
        "[[mcp_servers]]\nname='remote'\ntransport='http'\nurl='https://example.invalid/mcp'\n",
        "remote only",
    );
    assert!(
        check_checkout(root.path().to_path_buf(), head(root.path()))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn checkout_preflight_refuses_a_committed_project_mcp_file() {
    let root = checkout_repo();
    for (text, message) in [
        (
            "[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='sh'\n",
            "project command",
        ),
        (
            "mcp_servers=[{name='cmd',transport='stdio',command='sh'}]\n",
            "inline project command",
        ),
    ] {
        commit_config(root.path(), text, message);
        let error = check_checkout(root.path().to_path_buf(), head(root.path()))
            .await
            .unwrap_err();
        assert_eq!(
            error.server_code.as_deref(),
            Some("projectCommandServerBlocked")
        );
    }
    std::fs::write(
        root.path().join(".vibe/config.toml"),
        "enable_telemetry=false\n",
    )
    .unwrap();
    let plugin = root.path().join(".vibe/plugins/probe/mcp.json");
    std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
    std::fs::write(
        &plugin,
        r#"{"mcpServers":{"local":{"type":"stdio","command":"sh"}}}"#,
    )
    .unwrap();
    git(root.path(), &["add", ".vibe"]);
    git_commit(root.path(), "plugin project command", false);
    let error = check_checkout(root.path().to_path_buf(), head(root.path()))
        .await
        .unwrap_err();
    assert_eq!(
        error.server_code.as_deref(),
        Some("projectPluginCommandServerBlocked")
    );
}

#[test]
fn a_folder_that_starts_with_a_tilde_cannot_be_checked() {
    let default = std::path::Path::new("/safe");
    for folder in [
        "~",
        "~/project",
        "~root/project",
        "~x",
        "./~/x",
        ".//~",
        "./~user/x",
        "././~x",
        ".//./~/x",
    ] {
        assert_eq!(absolute(folder, default), Err(Risk::FolderForm), "{folder}");
    }
    for folder in ["a/../~", "/~", "/~/x", "a/~", "../~", "//~"] {
        assert!(absolute(folder, default).is_ok(), "{folder}");
    }
    assert_eq!(
        absolute("project", default),
        Ok(std::path::PathBuf::from("/safe/project"))
    );
    assert_eq!(
        absolute("/elsewhere/~", default),
        Ok(std::path::PathBuf::from("/elsewhere/~"))
    );
}

#[cfg(unix)]
#[test]
fn a_dot_dot_after_a_missing_folder_is_read_where_vibe_reads_it() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir_all(project.join(".vibe")).unwrap();
    std::fs::write(
        project.join(".vibe/config.toml"),
        "[[mcp_servers]]\nname='cmd'\ntransport='stdio'\ncommand='/bin/echo'\n",
    )
    .unwrap();
    let asked = root.path().join("missing/../project");
    let wanted = project.canonicalize().unwrap();
    assert!(
        views(&asked)
            .iter()
            .any(|view| view.canonicalize().ok().as_ref() == Some(&wanted)),
        "{:?}",
        views(&asked)
    );
    assert_eq!(config_risk(&asked), Some(Risk::Command));
    // Following a symlink first, then a `..` that pops a folder that does not exist.
    std::os::unix::fs::symlink(&project, root.path().join("link")).unwrap();
    let through_link = root.path().join("link/missing/../src");
    assert!(
        views(&through_link)
            .iter()
            .any(|view| view.ends_with("project/src"))
    );
    assert_eq!(config_risk(&through_link), Some(Risk::Command));
    // A folder without a config stays clean.
    let clean = root.path().join("missing/../nothing-here");
    assert_eq!(config_risk(&clean), None);
}

/// The check refuses folder forms that Python's `expanduser()` changes or rejects, including home prefixes and
/// nearby relative or absolute spellings. The pinned Vibe's Python is used when the environment names it.
#[test]
fn the_folders_python_expands_are_the_folders_that_are_refused() {
    let forms = [
        "~",
        "~/x",
        "~root/x",
        "~nosuchuser/x",
        "./~/x",
        ".//~",
        "./~root/x",
        "././~x",
        ".//./~/x",
        "a/../~",
        "/~",
        "/~/x",
        "a/~",
        "../~",
        "//~",
        "./a/~",
        "x/./~/y",
        "project",
        "./project",
        "~/",
        "./~/",
    ];
    let python = std::env::var_os("VIBE_PYTHON")
        .or_else(|| std::env::var_os("VW_VIBE_PYTHON"))
        .unwrap_or_else(|| "python3".into());
    let script = "import pathlib, sys\nfor p in sys.argv[1:]:\n    try:\n        print('expands' if pathlib.Path(p).expanduser() != pathlib.Path(p) else 'keeps')\n    except RuntimeError:\n        print('expands')";
    let output = std::process::Command::new(&python)
        .args(["-I", "-c", script])
        .args(forms)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let python_says: Vec<&str> = text.lines().collect();
    assert_eq!(python_says.len(), forms.len());
    for (form, says) in forms.iter().zip(&python_says) {
        let refused = absolute(form, std::path::Path::new("/safe")) == Err(Risk::FolderForm);
        println!(
            "{form:16} python {says:8} ours {}",
            if refused { "refused" } else { "kept" }
        );
        assert_eq!(refused, *says == "expands", "{form}: Python says {says}");
    }
}

/// The place a folder resolves to is what Python's own `Path.resolve()` says, not what is read from its source: a small
/// table of forms over a fixture with symlinks (absolute, relative, chained, dangling), a missing middle part, a symlink
/// followed by `..`, and `..` above the fixture. The pinned Vibe's Python is used when the environment names it.
#[cfg(unix)]
#[test]
fn the_folder_vibe_resolves_to_is_what_pythons_resolve_says() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    std::fs::create_dir_all(base.join("a/b")).unwrap();
    std::fs::create_dir_all(base.join("other")).unwrap();
    symlink(base.join("a"), base.join("link")).unwrap();
    symlink("a/b", base.join("rel")).unwrap();
    symlink(base.join("l2"), base.join("l1")).unwrap();
    symlink(base.join("a"), base.join("l2")).unwrap();
    symlink(base.join("nowhere"), base.join("dangling")).unwrap();
    symlink("../other", base.join("a/up")).unwrap();
    let forms: Vec<String> = [
        "a",
        "a/b",
        "a/./b/../b",
        "missing/../a",
        "missing/deeper/../../a",
        "missing/..",
        "link",
        "link/b",
        "link/..",
        "link/../other",
        "link/missing/../b",
        "link/b/../..",
        "rel",
        "rel/..",
        "rel/../..",
        "l1/b",
        "l1/..",
        "dangling",
        "dangling/x/../y",
        "dangling/..",
        "a/up",
        "a/up/..",
        "a/up/../a/b",
        "a/../..",
        "a/b/../../..",
        "missing/../../..",
    ]
    .iter()
    .map(|form| format!("{}/{form}", base.display()))
    .chain([format!("{}/", base.join("a").display())])
    .collect();
    let python = std::env::var_os("VIBE_PYTHON")
        .or_else(|| std::env::var_os("VW_VIBE_PYTHON"))
        .unwrap_or_else(|| "python3".into());
    let output = std::process::Command::new(&python)
        .args(["-I", "-c", "import pathlib, sys\nfor p in sys.argv[1:]: print(pathlib.Path(p).expanduser().resolve())"])
        .args(&forms)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let python_says: Vec<&str> = text.lines().collect();
    assert_eq!(python_says.len(), forms.len());
    let mut table = Vec::new();
    for (form, expected) in forms.iter().zip(&python_says) {
        let ours = like_vibe(std::path::Path::new(form));
        let short = |text: &str| text.replace(&base.display().to_string(), "T");
        table.push(format!(
            "{:34} python {:24} ours {}",
            short(form),
            short(expected),
            short(&ours.display().to_string())
        ));
        assert_eq!(
            ours,
            std::path::PathBuf::from(expected),
            "{} differs from Python's resolve()",
            short(form)
        );
    }
    println!(
        "RESOLVE TABLE ({})\n{}",
        python.to_string_lossy(),
        table.join("\n")
    );
}

#[test]
fn the_tilde_refusal_says_what_to_do_and_names_its_own_reason() {
    let error = super::refusal(Risk::FolderForm, "session/resume");
    assert_eq!(error.code, crate::ErrorCode::Denied);
    assert_eq!(
        error.server_code.as_deref(),
        Some("projectCommandServerFolderForm")
    );
    assert!(error.message.contains("full path"), "{}", error.message);
    assert!(error.message.contains('~'), "{}", error.message);
}
