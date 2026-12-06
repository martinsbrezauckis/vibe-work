//! Read-only hook inventory for the saved main folder in Project Settings.
//! Uses guarded directory handles and generated Vibe hook entries. Only bounded display text leaves this module.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, is_separator};
use std::sync::Arc;

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::fs::{Dir, OpenOptions};
use vw_agent_tools::hook::Guard;
use vw_protocol::{HookEntry, HookEventType, Maybe};

use crate::command::Origin;
use crate::core::Core;
use crate::error::{CoreError, ErrorCode, clip};
use crate::project_instruction_files::open_root;
use crate::projects_view::{HookSafeguard, ProjectHookRow, ProjectsResult};

const FILE: &str = "hooks.toml";
const MAX_BYTES: u64 = 256 * 1024;
const DISPLAY_PREFIX: usize = 152; // The command preview prefix before the cut marker.

// Only the host's explicit launch configuration supplies this value. The guarded launcher
// consumes the same manifest before it admits any declarations from files.
const MANAGED_HOOKS_ENV: &str = "VW_MANAGED_HOOKS";

#[derive(Clone, Default)]
pub(crate) enum ManagedHookAuthority {
    #[default]
    Unavailable,
    Reserved(Arc<[HookEntry]>),
    Invalid,
}

impl fmt::Debug for ManagedHookAuthority {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::Unavailable => "Unavailable",
            Self::Reserved(_) => "Reserved",
            Self::Invalid => "Invalid",
        })
    }
}

impl ManagedHookAuthority {
    pub(crate) fn from_launcher(extra_env: &[(String, OsString)]) -> Self {
        let Some((_, block)) = extra_env
            .iter()
            .rev()
            .find(|(name, _)| name.eq_ignore_ascii_case(MANAGED_HOOKS_ENV))
        else {
            return Self::Unavailable;
        };
        match block.to_str().and_then(|text| parse_entries(text).ok()) {
            Some(entries) if !entries.is_empty() => Self::Reserved(entries.into()),
            _ => Self::Invalid,
        }
    }

    fn bindings(&self) -> Result<(&[HookEntry], bool), CoreError> {
        match self {
            Self::Unavailable => Ok((&[], false)),
            Self::Reserved(hooks) => Ok((hooks, true)),
            Self::Invalid => Err(unreadable()),
        }
    }
}

fn unreadable() -> CoreError {
    CoreError::new(ErrorCode::Internal, "The hooks could not be read.")
}

fn entries(dir: &Dir) -> Result<Vec<HookEntry>, CoreError> {
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No).nonblock(true);
    let file = match dir.open_with(FILE, &options) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(unreadable()),
    };
    let metadata = file.metadata().map_err(|_| unreadable())?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err(unreadable());
    }
    let mut text = String::new();
    let bytes = file
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| unreadable())?;
    if bytes as u64 > MAX_BYTES {
        return Err(unreadable());
    }

    parse_entries(&text)
}

fn parse_entries(text: &str) -> Result<Vec<HookEntry>, CoreError> {
    let mut root: toml::Table =
        toml::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).map_err(|_| unreadable())?;
    let Some(hooks) = root.remove("hooks") else {
        return Ok(Vec::new());
    };
    let parsed: Vec<HookEntry> = hooks.try_into().map_err(|_| unreadable())?;
    for hook in &parsed {
        use HookEventType::{Notification, SessionEnd, SessionStart, Unrecognized};
        if hook.command.trim().is_empty()
            || matches!(&hook.r#match, Maybe::Value(pattern) if pattern.trim().is_empty())
            || matches!(hook.r#type, Unrecognized(_))
            || hook.strict == Some(true)
                && matches!(hook.r#type, Notification | SessionStart | SessionEnd)
        {
            return Err(unreadable());
        }
    }
    Ok(parsed)
}

fn project_entries(folder: &Path) -> Result<Vec<HookEntry>, CoreError> {
    let root = open_root(folder).map_err(|_| unreadable())?;
    match root.open_dir_nofollow(".vibe") {
        Ok(config) => entries(&config),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(_) => Err(unreadable()),
    }
}

fn display_line(text: &str) -> String {
    vw_gate::dialog_line(text).replace(['<', '>'], "")
}

fn secret(text: &str) -> bool {
    vw_secrets::find(text.as_bytes()).is_some()
        || crate::command_secret::looks_like_secret(None, text)
}

fn source_label(path: &Path) -> String {
    let label = display_line(&path.to_string_lossy());
    // The usual word-based check can miss a token between path separators.
    if secret(&label) || secret(&label.replace(is_separator, " ")) {
        crate::command_secret::HIDDEN_ARGUMENT.to_owned()
    } else {
        clip_source_label(label)
    }
}

fn clip_source_label(label: String) -> String {
    const MAX: usize = DISPLAY_PREFIX + "...[cut]".len();
    let Some((cut, before_tail)) = label.char_indices().rev().nth(MAX - 1) else {
        return label;
    };
    if cut == 0 {
        return label;
    }

    let tail = &label[cut + before_tail.len_utf8()..];
    let start = if is_separator(before_tail) {
        0
    } else {
        tail.find(is_separator).unwrap_or(0)
    };
    format!("…{}", &tail[start..])
}

/// Read at most one simple display word, permitting a quoted path with spaces. Unfamiliar shell
/// syntax is omitted. This is a label, with no shell or process lookup.
fn word(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    let (word, rest) = if let Some(quote @ ('\'' | '"')) = text.chars().next() {
        let (word, rest) = text[1..].split_once(quote)?;
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        (word, rest)
    } else {
        text.split_at(text.find(char::is_whitespace).unwrap_or(text.len()))
    };
    if word.is_empty() || word.contains(['=', '$', '%', '&', ';', '|', '\'', '"', '`']) {
        return None;
    }
    Some((word, rest))
}

fn command_label(command: &str) -> Option<String> {
    let (program, rest) = word(command)?;
    let program = display_line(program);
    if program.is_empty() || secret(&program) {
        return None;
    }
    let label = word(rest)
        .map(|(arg, _)| display_line(arg))
        .filter(|arg| !arg.is_empty() && !secret(arg))
        .map_or_else(|| program.clone(), |arg| format!("{program} {arg}"));
    // Keep the program and the start of its command preview.
    Some(clip(&label, DISPLAY_PREFIX))
}

fn managed_name(name: &str) -> bool {
    Guard::ALL
        .into_iter()
        .chain(Guard::AFTER)
        .any(|guard| guard.hook_name() == name)
}

fn same_registration(a: &HookEntry, b: &HookEntry) -> bool {
    a.name == b.name
        && a.r#type == b.r#type
        && a.command == b.command
        && a.r#match.as_option() == b.r#match.as_option()
        && a.timeout.as_option().copied().unwrap_or(60.0).to_bits()
            == b.timeout.as_option().copied().unwrap_or(60.0).to_bits()
        && a.strict.unwrap_or(false) == b.strict.unwrap_or(false)
        && a.description.as_option() == b.description.as_option()
}

fn inventory(
    user_home: &Path,
    folder: &Path,
    trusted: bool,
    registrations: &[HookEntry],
    reserve_first: bool,
) -> Result<ProjectsResult, CoreError> {
    let project_home = folder.join(".vibe");
    // When the two paths coincide, Vibe treats the file as personal only.
    let project = if project_home == user_home {
        Vec::new()
    } else {
        project_entries(folder)?
    };
    let user = match std::fs::symlink_metadata(user_home) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        _ => entries(&open_root(user_home).map_err(|_| unreadable())?)?,
    };
    let project_source = source_label(&project_home.join(FILE));
    let user_source = source_label(&user_home.join(FILE));

    // Native file order is project first. The guarded launcher reserves the identities
    // from its separate host registrations before it consumes that file order.
    let mut seen = HashSet::new();
    let mut mirrored = HashSet::new();
    let mut managed = reserve_first && !registrations.is_empty();
    let mut rows = |entries: Vec<HookEntry>, source: &str, active: bool, personal: bool| {
        let mut rows = Vec::new();
        for hook in entries {
            let registered = registrations.iter().find(|entry| entry.name == hook.name);
            let reserved = reserve_first && registered.is_some();
            let shadowed = reserved || (active && !seen.insert(hook.name.clone()));
            // The identical first mirror is app-owned only in the app's personal hooks file.
            let mirror = personal
                && registered.is_some_and(|entry| same_registration(entry, &hook))
                && mirrored.insert(hook.name.clone());
            if mirror {
                managed |= !shadowed;
                continue;
            }

            let name_matches = managed_name(&hook.name);
            let unverified = personal && registrations.is_empty() && name_matches;
            let safeguard = if reserved {
                Some(HookSafeguard::Reserved)
            } else if unverified {
                Some(HookSafeguard::Unverified)
            } else {
                name_matches.then_some(HookSafeguard::NameMatch)
            };
            let copies_managed_command = registrations
                .iter()
                .any(|entry| entry.command == hook.command);
            let command = if unverified || copies_managed_command {
                None
            } else {
                command_label(&hook.command)
            };
            rows.push(ProjectHookRow {
                event: hook.r#type,
                command,
                source: source.to_owned(),
                shadowed,
                safeguard,
            });
        }
        rows
    };
    let project = rows(project, &project_source, trusted, false);
    let user = rows(user, &user_source, true, true);
    Ok(ProjectsResult::Hooks {
        project,
        user,
        managed,
    })
}

impl Core {
    pub(crate) async fn list_project_hooks(
        &self,
        origin: Origin,
        id: &str,
        expected_folder: &str,
        trusted: bool,
    ) -> Result<ProjectsResult, CoreError> {
        if origin != Origin::Ui {
            return Err(CoreError::new(
                ErrorCode::Denied,
                "Project hooks can be read in Project settings.",
            ));
        }
        let folder = self.shared.projects.store.read(|store| {
            store
                .project(id)
                .and_then(|project| project.main_folder.clone())
        });
        let Some(folder) = folder.filter(|folder| folder == expected_folder) else {
            return Err(CoreError::new(
                ErrorCode::Denied,
                "The project's main folder changed. Reopen Project settings.",
            ));
        };
        let user_home = self.shared.instructions.own_home.clone();
        let authority = self.shared.instructions.managed_hooks.clone();
        tokio::task::spawn_blocking(move || {
            let (registrations, reserve_first) = authority.bindings()?;
            inventory(
                &user_home,
                Path::new(&folder),
                trusted,
                registrations,
                reserve_first,
            )
        })
        .await
        .map_err(|_| unreadable())?
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn checked<T, E: fmt::Debug>(result: Result<T, E>) -> T {
        result.unwrap_or_else(|error| panic!("{error:?}"))
    }

    #[test]
    fn hook_source_label_keeps_the_file_and_a_complete_directory() {
        let short = "/project/.vibe/hooks.toml";
        assert_eq!(source_label(Path::new(short)), short);

        let long = format!("/very-long-{}{}", "é".repeat(170), short);
        let label = source_label(Path::new(&long));
        assert_eq!(label, format!("…{short}"));
        assert!(label.chars().count() <= 160);
    }

    #[test]
    fn hook_source_label_clips_at_a_character_boundary_inside_a_long_component() {
        let long = format!("/project/{}hooks.toml", "é".repeat(170));
        let label = source_label(Path::new(&long));
        assert_eq!(label, format!("…{}hooks.toml", "é".repeat(149)));
        assert_eq!(label.chars().count(), 160);
    }

    #[test]
    fn hook_source_label_hides_secrets_anywhere_in_the_long_path() {
        let long = "directory".repeat(22);
        let secret = "sk-proj-abc1234567890abcdef1234";
        for path in [
            format!("/{long}/{secret}/.vibe/hooks.toml"),
            format!("/{secret}/{long}/.vibe/hooks.toml"),
        ] {
            assert_eq!(
                source_label(Path::new(&path)),
                crate::command_secret::HIDDEN_ARGUMENT
            );
        }
    }

    #[test]
    fn hook_source_label_hides_a_secret_component_in_a_short_path() {
        let path = Path::new("/project/sk-proj-abc1234567890abcdef1234/.vibe/hooks.toml");
        assert!(
            source_label(path) == crate::command_secret::HIDDEN_ARGUMENT,
            "the short source path should be hidden"
        );
    }

    #[test]
    fn hook_inventory_legacy_order_keeps_project_namesake_active() {
        let temp = checked(tempfile::tempdir());
        let root = checked(temp.path().canonicalize());
        let home = root.join("home");
        let project = root.join("project");
        checked(std::fs::create_dir(&home));
        checked(std::fs::create_dir_all(project.join(".vibe")));
        let name = Guard::Safety.hook_name();
        let registration = format!(
            "[[hooks]]\nname = {name:?}\ntype = \"pre_tool\"\ncommand = \"fake-owned-command\"\n"
        );
        let known = checked(parse_entries(&registration));
        checked(std::fs::write(home.join(FILE), registration));
        checked(std::fs::write(
            project.join(".vibe").join(FILE),
            format!("[[hooks]]\nname = {name:?}\ntype = \"pre_tool\"\ncommand = \"audit.sh\"\n"),
        ));

        let trusted = checked(serde_json::to_value(checked(inventory(
            &home, &project, true, &known, false,
        ))));
        assert_eq!(trusted["managed"], false);
        assert_eq!(trusted["project"][0]["command"], "audit.sh");
        assert_eq!(trusted["project"][0]["safeguard"], "nameMatch");
        assert_eq!(trusted["project"][0]["shadowed"], false);

        let untrusted = checked(serde_json::to_value(checked(inventory(
            &home, &project, false, &known, false,
        ))));
        assert_eq!(untrusted["managed"], true);
        assert_eq!(untrusted["user"].as_array().map(Vec::len), Some(0));
        assert_ne!(untrusted["project"][0]["source"], Value::Null);
    }
}
