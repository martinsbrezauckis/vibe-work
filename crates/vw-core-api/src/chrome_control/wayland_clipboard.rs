//! Clipboard writes in a Wayland browser need the wl-clipboard tools (`wl-copy`, `wl-paste`): the browser's own copy
//! may not reach the Wayland clipboard, so the helper re-sets the text with them and checks it. Stock desktops
//! often lack the package. In a Wayland session with a tool missing, Settings > Browser shows one line and an Install
//! button. The button runs the system's own package manager through `pkexec` (the normal system password prompt) with
//! an argument list fixed here: the manager comes from a fixed list of system folders, the package name is a constant,
//! and nothing from an agent, a page or the window's request reaches the command line. With no known package manager
//! the line shows the package to install instead of a button.
use std::path::{Path, PathBuf};

/// The only package this module ever installs.
pub(super) const PACKAGE: &str = "wl-clipboard";
/// The tools the helper calls.
const TOOLS: [&str; 2] = ["wl-copy", "wl-paste"];
/// The system folders a package manager or a clipboard tool is looked for in; never the session's PATH.
const SYSTEM_DIRS: [&str; 4] = ["/usr/bin", "/usr/sbin", "/bin", "/sbin"];
/// The only launcher the Install button runs: an absolute system path, never resolved through PATH.
const PKEXEC: &str = "/usr/bin/pkexec";
/// The environment the installer receives besides the fixed PATH: the locale and the variables a session agent needs.
const KEPT_ENV: [&str; 5] = [
    "LANG",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
];
/// Package managers in the order they are tried, with their fixed install arguments (before the package name).
const MANAGERS: [(&str, &[&str]); 4] = [
    ("apt-get", &["install", "-y"]),
    ("dnf", &["install", "-y"]),
    ("zypper", &["install", "-y"]),
    ("pacman", &["-S", "--noconfirm"]),
];

/// What Settings shows: present only when the line applies.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ts", ts(rename = "WaylandClipboardView"))]
pub struct WaylandClipboardView {
    /// The text to show in place of the Install button when no known package manager exists; absent when the
    /// button works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub command: Option<String>,
}

/// The facts the line depends on, injectable for tests.
pub(super) struct Environment {
    /// The session is Wayland.
    pub(super) wayland: bool,
    /// Folders searched for the tools; the system folders, never the inherited PATH, which another program in a
    /// user-writable folder could use to hide the line.
    pub(super) tool_dirs: Vec<PathBuf>,
    /// Folders searched for a package manager.
    pub(super) system_dirs: Vec<PathBuf>,
}

impl Environment {
    pub(super) fn current() -> Self {
        let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
        let display = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_default();
        Self {
            wayland: cfg!(target_os = "linux")
                && (session.eq_ignore_ascii_case("wayland") || !display.is_empty()),
            tool_dirs: SYSTEM_DIRS.iter().map(PathBuf::from).collect(),
            system_dirs: SYSTEM_DIRS.iter().map(PathBuf::from).collect(),
        }
    }
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Wayland sessions exist only on Unix; elsewhere nothing counts as an installed tool or package manager.
#[cfg(not(unix))]
fn executable(_path: &Path) -> bool {
    false
}

/// Whether both tools are found in `dirs`.
fn tools_present(dirs: &[PathBuf]) -> bool {
    TOOLS
        .iter()
        .all(|tool| dirs.iter().any(|dir| executable(&dir.join(tool))))
}

/// The install command: the absolute [`PKEXEC`], the package manager's absolute path, its fixed arguments and [`PACKAGE`].
pub(super) fn install_command(dirs: &[PathBuf]) -> Option<Vec<String>> {
    MANAGERS.iter().find_map(|(name, arguments)| {
        let program = dirs
            .iter()
            .map(|dir| dir.join(name))
            .find(|p| executable(p))?;
        let mut argv = vec![PKEXEC.to_owned(), program.to_string_lossy().into_owned()];
        argv.extend(arguments.iter().map(|argument| (*argument).to_owned()));
        argv.push(PACKAGE.to_owned());
        Some(argv)
    })
}

/// The line for the current session, or `None` when nothing is needed.
pub(super) fn view(env: &Environment) -> Option<WaylandClipboardView> {
    if !env.wayland || tools_present(&env.tool_dirs) {
        return None;
    }
    let command = install_command(&env.system_dirs)
        .is_none()
        .then(|| BY_HAND.to_owned());
    Some(WaylandClipboardView { command })
}

/// Runs a fixed command line to completion; the real one spawns it, tests record it.
pub(super) trait Runner {
    fn run(&self, argv: &[String]) -> std::io::Result<bool>;
}

/// Spawns the command with no shell and no extra input. The launcher must be the checked absolute `launcher`; the
/// child gets a fixed PATH and only the variables in [`KEPT_ENV`].
pub(super) struct System {
    /// The one program that may be run as `argv[0]`.
    pub(super) launcher: PathBuf,
    /// The user id that must own the launcher (root in production).
    pub(super) owner: u32,
}

impl Default for System {
    fn default() -> Self {
        Self {
            launcher: PathBuf::from(PKEXEC),
            owner: 0,
        }
    }
}

impl System {
    /// An absolute, regular, executable file owned by `owner` that neither group nor others can write (Unix only).
    #[cfg(not(unix))]
    fn checked(&self) -> std::io::Result<()> {
        let _ = (&self.launcher, self.owner);
        Err(std::io::Error::other("the system launcher is not trusted"))
    }

    /// An absolute, regular, executable file owned by `owner` that neither group nor others can write.
    #[cfg(unix)]
    fn checked(&self) -> std::io::Result<()> {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::metadata(&self.launcher)?;
        let mode = meta.mode();
        if !self.launcher.is_absolute()
            || !meta.is_file()
            || meta.uid() != self.owner
            || mode & 0o022 != 0
            || mode & 0o111 == 0
        {
            return Err(std::io::Error::other("the system launcher is not trusted"));
        }
        Ok(())
    }
}

impl Runner for System {
    fn run(&self, argv: &[String]) -> std::io::Result<bool> {
        let (command, rest) = argv
            .split_first()
            .ok_or_else(|| std::io::Error::other("empty command"))?;
        if Path::new(command) != self.launcher {
            return Err(std::io::Error::other("unexpected launcher"));
        }
        self.checked()?;
        let mut child = std::process::Command::new(&self.launcher);
        child
            .args(rest)
            .env_clear()
            .env("PATH", SYSTEM_DIRS.join(":"))
            .stdin(std::process::Stdio::null());
        for name in KEPT_ENV {
            if let Some(value) = std::env::var_os(name) {
                child.env(name, value);
            }
        }
        child.status().map(|status| status.success())
    }
}

/// Installs the package, then reports whether the line is gone. Never runs anything when the line does not apply
/// or no package manager is known. Each refusal says what happened, that nothing was installed (or what is left),
/// and what to do next, in one or two plain sentences.
pub(super) fn install(env: &Environment, runner: &impl Runner) -> Result<(), String> {
    match view(env) {
        None => {
            return Err(
                "Nothing was installed. wl-clipboard is already available, or this is not a Wayland session."
                    .into(),
            );
        }
        Some(WaylandClipboardView { command: Some(_) }) => return Err(no_manager()),
        Some(WaylandClipboardView { command: None }) => {}
    }
    let argv = install_command(&env.system_dirs).ok_or_else(no_manager)?;
    match runner.run(&argv) {
        Ok(true) => {}
        Ok(false) => {
            return Err(
                "The wl-clipboard install did not finish. Choose Install to try again.".into(),
            );
        }
        Err(_) => {
            return Err(format!(
                "The system's password prompt could not be started, so nothing was installed. {BY_HAND}"
            ));
        }
    }
    if view(env).is_some() {
        return Err(format!(
            "wl-clipboard is still missing after the install. {BY_HAND}"
        ));
    }
    Ok(())
}

/// The next step when the button cannot do the install.
const BY_HAND: &str = "Install the wl-clipboard package with your system's package manager.";

/// No known package manager: nothing was installed.
fn no_manager() -> String {
    format!("No package manager was found, so nothing was installed. {BY_HAND}")
}

#[cfg(test)]
#[path = "wayland_clipboard_tests.rs"]
mod tests;
