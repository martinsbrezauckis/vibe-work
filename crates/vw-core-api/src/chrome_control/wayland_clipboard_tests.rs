#![cfg(unix)]
use super::*;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt as _;

fn program(dir: &Path, name: &str) {
    let path = dir.join(name);
    std::fs::write(&path, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn env(wayland: bool, tools: &Path, system: &Path) -> Environment {
    Environment {
        wayland,
        tool_dirs: vec![tools.to_owned()],
        system_dirs: vec![system.to_owned()],
    }
}

#[derive(Default)]
struct Recorded {
    calls: RefCell<Vec<Vec<String>>>,
    /// Tool names to create in this folder when the command "succeeds", simulating the package landing.
    land_in: Option<PathBuf>,
}
impl Runner for Recorded {
    fn run(&self, argv: &[String]) -> std::io::Result<bool> {
        self.calls.borrow_mut().push(argv.to_vec());
        if let Some(dir) = &self.land_in {
            for tool in TOOLS {
                program(dir, tool);
            }
        }
        Ok(true)
    }
}

#[test]
fn the_line_shows_only_in_a_wayland_session_with_a_tool_missing() {
    let tools = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    program(system.path(), "apt-get");
    // Wayland, nothing installed: the Install button (no command text).
    assert_eq!(
        view(&env(true, tools.path(), system.path())),
        Some(WaylandClipboardView { command: None })
    );
    // Not Wayland: never shown.
    assert_eq!(view(&env(false, tools.path(), system.path())), None);
    // One tool missing still shows it.
    program(tools.path(), "wl-copy");
    assert!(view(&env(true, tools.path(), system.path())).is_some());
    // Both present: gone.
    program(tools.path(), "wl-paste");
    assert_eq!(view(&env(true, tools.path(), system.path())), None);
}

#[test]
fn without_a_known_package_manager_the_line_names_the_package_instead_of_a_button() {
    let tools = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    let shown = view(&env(true, tools.path(), system.path())).unwrap();
    assert!(shown.command.as_deref().unwrap().contains(PACKAGE));
}

#[test]
fn the_install_command_is_fixed_and_follows_the_manager_order() {
    let system = tempfile::tempdir().unwrap();
    program(system.path(), "pacman");
    program(system.path(), "dnf");
    let dirs = vec![system.path().to_owned()];
    let argv = install_command(&dirs).unwrap();
    assert_eq!(argv[0], "/usr/bin/pkexec");
    assert_eq!(argv[1], system.path().join("dnf").to_string_lossy());
    assert_eq!(&argv[2..], ["install", "-y", "wl-clipboard"]);
    program(system.path(), "apt-get");
    let argv = install_command(&dirs).unwrap();
    assert_eq!(argv[1], system.path().join("apt-get").to_string_lossy());
    assert_eq!(&argv[2..], ["install", "-y", "wl-clipboard"]);
    std::fs::remove_file(system.path().join("apt-get")).unwrap();
    std::fs::remove_file(system.path().join("dnf")).unwrap();
    let argv = install_command(&dirs).unwrap();
    assert_eq!(&argv[2..], ["-S", "--noconfirm", "wl-clipboard"]);
}

#[test]
fn the_install_launcher_is_absolute_even_with_a_path_candidate() {
    let path = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    program(path.path(), "pkexec");
    program(system.path(), "apt-get");
    let environment = env(true, path.path(), system.path());
    let runner = Recorded::default();
    let _ = install(&environment, &runner);
    let calls = runner.calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0][0], "/usr/bin/pkexec");
}

#[test]
fn tools_outside_the_tool_folders_do_not_hide_the_line() {
    let elsewhere = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    program(elsewhere.path(), "wl-copy");
    program(elsewhere.path(), "wl-paste");
    let environment = Environment {
        wayland: true,
        tool_dirs: vec![system.path().to_owned()],
        system_dirs: vec![system.path().to_owned()],
    };
    assert!(view(&environment).is_some());
}

fn script(dir: &Path, name: &str, marker: &Path) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn owner_of(path: &Path) -> u32 {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).unwrap().uid()
}

#[test]
fn a_fake_pkexec_first_in_path_is_never_run() {
    let fake = tempfile::tempdir().unwrap();
    let real = tempfile::tempdir().unwrap();
    let fake_marker = fake.path().join("ran");
    let real_marker = real.path().join("ran");
    script(fake.path(), "pkexec", &fake_marker);
    let launcher = script(real.path(), "checked-pkexec", &real_marker);
    let system = System {
        launcher: launcher.clone(),
        owner: owner_of(&launcher),
    };
    // A bare `pkexec` (what PATH would resolve to the fake) is refused; the checked absolute launcher runs.
    assert!(system.run(&["pkexec".to_owned()]).is_err());
    assert!(
        system
            .run(&[launcher.to_string_lossy().into_owned()])
            .unwrap()
    );
    assert!(real_marker.exists());
    assert!(!fake_marker.exists());
}

#[test]
fn the_system_runner_refuses_an_untrusted_or_different_launcher() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("ran");
    let launcher = script(dir.path(), "pkexec", &marker);
    let argv = [launcher.to_string_lossy().into_owned()];
    // Owned by someone other than the required owner.
    let wrong_owner = System {
        launcher: launcher.clone(),
        owner: owner_of(&launcher) + 1,
    };
    assert!(wrong_owner.run(&argv).is_err());
    // Writable by the group.
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o775)).unwrap();
    let system = System {
        launcher: launcher.clone(),
        owner: owner_of(&launcher),
    };
    assert!(system.run(&argv).is_err());
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A bare name, or any other program, is not the launcher.
    assert!(system.run(&["pkexec".to_owned()]).is_err());
    assert!(system.run(&["/bin/true".to_owned()]).is_err());
    assert!(!marker.exists());
}

#[test]
fn install_runs_the_fixed_command_once_and_the_line_goes() {
    let tools = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    program(system.path(), "apt-get");
    let environment = env(true, tools.path(), system.path());
    let runner = Recorded {
        land_in: Some(tools.path().to_owned()),
        ..Recorded::default()
    };
    install(&environment, &runner).unwrap();
    let calls = runner.calls.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0][0], "/usr/bin/pkexec");
    assert_eq!(calls[0].last().unwrap(), "wl-clipboard");
    assert_eq!(view(&environment), None);
}

#[test]
fn install_refuses_to_run_when_the_line_does_not_apply() {
    let tools = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    program(system.path(), "apt-get");
    let runner = Recorded::default();
    // Not Wayland.
    assert!(install(&env(false, tools.path(), system.path()), &runner).is_err());
    // Tools already there.
    program(tools.path(), "wl-copy");
    program(tools.path(), "wl-paste");
    assert!(install(&env(true, tools.path(), system.path()), &runner).is_err());
    // No package manager.
    let empty = tempfile::tempdir().unwrap();
    let bare = tempfile::tempdir().unwrap();
    assert!(install(&env(true, bare.path(), empty.path()), &runner).is_err());
    assert!(runner.calls.borrow().is_empty());
}

#[test]
fn a_failed_or_ineffective_install_says_so_and_keeps_the_line() {
    let tools = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    program(system.path(), "apt-get");
    let environment = env(true, tools.path(), system.path());
    // The command "succeeds" but no tool appears.
    let runner = Recorded::default();
    assert!(install(&environment, &runner).is_err());
    assert!(view(&environment).is_some());
}

/// A runner whose command finishes with the given answer, installing nothing.
struct Answers(std::io::Result<bool>);
impl Runner for Answers {
    fn run(&self, _argv: &[String]) -> std::io::Result<bool> {
        match &self.0 {
            Ok(done) => Ok(*done),
            Err(error) => Err(std::io::Error::new(error.kind(), "refused")),
        }
    }
}

/// Every refusal is read by a person: what happened, that nothing was installed (or what is left to do), and what to
/// do next, in plain sentences that end with a full stop. No raw error text and no internal name.
#[test]
fn install_refusals_say_what_happened_and_what_to_do_next() {
    let tools = tempfile::tempdir().unwrap();
    let system = tempfile::tempdir().unwrap();
    program(system.path(), "apt-get");
    let wayland = env(true, tools.path(), system.path());
    let by_hand = "Install the wl-clipboard package with your system's package manager.";
    let mut said = Vec::new();

    // The line does not apply: not Wayland.
    said.push((
        install(&env(false, tools.path(), system.path()), &Recorded::default()).unwrap_err(),
        "Nothing was installed. wl-clipboard is already available, or this is not a Wayland session.".to_owned(),
    ));
    // No known package manager: the person installs the package by hand.
    let bare = tempfile::tempdir().unwrap();
    said.push((
        install(&env(true, tools.path(), bare.path()), &Recorded::default()).unwrap_err(),
        format!("No package manager was found, so nothing was installed. {by_hand}"),
    ));
    // The system's password prompt could not start.
    said.push((
        install(&wayland, &Answers(Err(std::io::ErrorKind::NotFound.into()))).unwrap_err(),
        format!(
            "The system's password prompt could not be started, so nothing was installed. {by_hand}"
        ),
    ));
    // The install was cancelled or failed.
    said.push((
        install(&wayland, &Answers(Ok(false))).unwrap_err(),
        "The wl-clipboard install did not finish. Choose Install to try again.".to_owned(),
    ));
    // The command finished but the tools are still missing.
    said.push((
        install(&wayland, &Answers(Ok(true))).unwrap_err(),
        format!("wl-clipboard is still missing after the install. {by_hand}"),
    ));

    for (message, expected) in said {
        assert_eq!(message, expected);
        assert!(message.ends_with('.'), "{message}");
    }
}

/// Native check on a real Linux session (run with `--ignored --nocapture`): prints whether the Settings line applies
/// here, and with `VW_WAYLAND_INSTALL=1` runs the real fixed install through pkexec and prints the line afterwards.
#[test]
#[ignore = "runs on a real session and may install a package"]
fn native_session_line_and_install() {
    let environment = Environment::current();
    println!("LINE_BEFORE {:?}", view(&environment));
    println!("COMMAND {:?}", install_command(&environment.system_dirs));
    if std::env::var_os("VW_WAYLAND_INSTALL").is_some() {
        println!(
            "INSTALL_RESULT {:?}",
            install(&environment, &System::default())
        );
        println!("LINE_AFTER {:?}", view(&Environment::current()));
    }
}
