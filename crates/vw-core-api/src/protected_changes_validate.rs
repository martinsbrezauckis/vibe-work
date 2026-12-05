//! Agent proposal validation before capture: bounded text inside the explicitly allowed Vibe folders.
//! Uses filesystem metadata without following links; called only by the authenticated tool handler.
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};
use vw_proposals::{Change, Proposal, Request};

use crate::command_servers_config::{StdioChange, stdio_change};
const MAX_FILES: usize = 20;
const MAX_BYTES: u64 = 1024 * 1024;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    #[serde(default)]
    location: Location,
    reason: String,
    changes: Vec<FileInput>,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) enum Location {
    #[default]
    VibeHome,
    AgentsHome,
    Project,
}

pub(super) fn location(args: &serde_json::Value) -> Result<Location, String> {
    args.get("location")
        .map_or(Ok(Location::VibeHome), |value| {
            serde_json::from_value(value.clone())
                .map_err(|e| format!("invalid proposal location: {e}"))
        })
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileInput {
    path: String,
    kind: String,
    content: Option<String>,
}

#[cfg(unix)]
#[allow(
    clippy::unnecessary_wraps,
    reason = "Windows link inspection opens handle metadata and may fail"
)]
fn is_hard_linked(_path: &Path, meta: &std::fs::Metadata) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt as _;
    Ok(meta.is_file() && meta.nlink() != 1)
}

#[cfg(windows)]
fn is_hard_linked(path: &Path, meta: &std::fs::Metadata) -> Result<bool, String> {
    if !meta.is_file() {
        return Ok(false);
    }
    let entry = vw_platform::final_path::open_metadata_no_follow(path)
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    let (_identity, links) = vw_platform::final_path::identity(&entry)
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    Ok(links != 1)
}

#[cfg(not(any(unix, windows)))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "Windows link inspection opens handle metadata and may fail"
)]
fn is_hard_linked(_path: &Path, _meta: &std::fs::Metadata) -> Result<bool, String> {
    Ok(false)
}

fn check_config_proposal(root: &Path, after: &[u8]) -> Result<(), String> {
    let path = root.join("config.toml");
    let before = match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Ok(meta) if meta.is_file() && meta.len() <= MAX_BYTES && !is_hard_linked(&path, &meta)? => {
            std::fs::read(&path)
                .map_err(|_| vw_vocabulary::texts::COMMAND_SERVER_CONFIG_UNCHECKABLE.to_owned())?
        }
        _ => return Err(vw_vocabulary::texts::COMMAND_SERVER_CONFIG_UNCHECKABLE.to_owned()),
    };
    match stdio_change(&before, after) {
        StdioChange::Safe => Ok(()),
        StdioChange::Unsafe => {
            Err(vw_vocabulary::texts::COMMAND_SERVER_PROPOSAL_REFUSED.to_owned())
        }
        StdioChange::Uncheckable => {
            Err(vw_vocabulary::texts::COMMAND_SERVER_CONFIG_UNCHECKABLE.to_owned())
        }
    }
}

fn existing_capture_root(root: &Path) -> Result<PathBuf, String> {
    if !root.is_absolute() {
        return Err("the configured global skills folder is not absolute".into());
    }
    for ancestor in root.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(_) => return Ok(ancestor.to_path_buf()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot inspect {}: {error}", ancestor.display())),
        }
    }
    Err("the configured global skills folder has no existing ancestor".into())
}

pub(super) fn capture_with_root(
    root: &Path,
    session_id: &str,
    args: serde_json::Value,
) -> Result<(Proposal, PathBuf), String> {
    let input: Input =
        serde_json::from_value(args).map_err(|e| format!("invalid proposal: {e}"))?;
    if input.changes.is_empty() || input.changes.len() > MAX_FILES {
        return Err("a proposal must contain 1 to 20 files".into());
    }
    let capture_root = if input.location == Location::AgentsHome {
        existing_capture_root(root)?
    } else {
        root.to_path_buf()
    };
    let prefix = root
        .strip_prefix(&capture_root)
        .map_err(|_| "the configured skills folder changed".to_owned())?;
    let project_skill_roots = (input.location == Location::Project)
        .then(|| vw_agent_tools::folders::effective_skill_roots(root, None, Some(root)));
    let mut changes = Vec::new();
    for file in input.changes {
        let path = Path::new(&file.path);
        let parts: Vec<_> = path.components().collect();
        let allowed = match input.location {
            Location::VibeHome => {
                file.path == "config.toml"
                    || (parts.len() > 1
                        && matches!(parts.first(),Some(Component::Normal(n)) if *n == "skills" || *n == "agents" || *n == "prompts"))
            }
            Location::AgentsHome => parts.len() >= 2,
            Location::Project => project_skill_roots.as_ref().is_some_and(|roots| {
                roots.iter().any(|skill_root| {
                    root.join(path)
                        .strip_prefix(skill_root)
                        .is_ok_and(|relative| relative.components().count() >= 2)
                })
            }),
        };
        if !allowed
            || file.path.contains('\\')
            || file.path.split('/').any(|p| p == "..")
            || parts.iter().any(|p| !matches!(p, Component::Normal(_)))
        {
            let example = match input.location {
                Location::VibeHome => {
                    "skills/<name>/SKILL.md. Allowed: skills/**, agents/**, prompts/**, config.toml"
                }
                Location::AgentsHome => "<name>/SKILL.md. Allowed: skill folders only",
                Location::Project => {
                    ".agents/skills/<name>/SKILL.md or .vibe/skills/<name>/SKILL.md"
                }
            };
            return Err(format!(
                "{} is outside the allowed area. Use a path relative to {} such as {example}.",
                file.path,
                root.display()
            ));
        }
        // Only the size is checked here, before `vw_proposals` reads the whole existing file. Links in the path are
        // refused by `vw_proposals` itself, at capture and again before apply, with the same message.
        let mut target = root.to_owned();
        let leaf = root.join(path);
        for part in &parts {
            target.push(part);
            match std::fs::symlink_metadata(&target) {
                Ok(m) if target == leaf && is_hard_linked(&target, &m)? => {
                    return Err(format!("{} is linked to another file", file.path));
                }
                Ok(m) if target == leaf && m.len() > MAX_BYTES => {
                    return Err(format!("{} is over 1 MB", file.path));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot inspect {}: {e}", file.path)),
            }
        }
        let content = || -> Result<Vec<u8>, String> {
            let text = file
                .content
                .as_ref()
                .ok_or("content is required for add/edit")?;
            if text.len() as u64 > MAX_BYTES {
                return Err(format!("{} is over 1 MB", file.path));
            }
            if text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            {
                return Err(format!(
                    "binary content is not allowed for add/edit: {}",
                    file.path
                ));
            }
            Ok(text.as_bytes().to_vec())
        };
        changes.push(match file.kind.as_str() {
            "add" => {
                let bytes = content()?;
                if file.path == "config.toml" {
                    check_config_proposal(root, &bytes)?;
                }
                Change::Add {
                    path: prefix.join(path),
                    content: bytes,
                }
            }
            "edit" => {
                let bytes = content()?;
                if file.path == "config.toml" {
                    check_config_proposal(root, &bytes)?;
                }
                Change::Edit {
                    path: prefix.join(path),
                    content: bytes,
                }
            }
            "remove" if file.content.is_none() => Change::Remove {
                path: prefix.join(path),
            },
            _ => {
                return Err(
                    "kind must be add/edit (with content), or remove (without content)".into(),
                );
            }
        });
    }
    let proposal = Proposal::with_new_directories(
        &capture_root,
        Request {
            session_id: session_id.into(),
            reason: input.reason,
            changes,
        },
    )
    .map_err(|e| e.to_string())?;
    let files = proposal.review();
    if files
        .iter()
        .any(|f| f.before_bytes as u64 > MAX_BYTES || f.after_bytes as u64 > MAX_BYTES)
    {
        return Err("a file is over 1 MB".into());
    }
    if files.iter().any(|f| {
        f.kind != vw_proposals::Kind::Remove && f.content_kind == vw_proposals::ContentKind::Binary
    }) {
        return Err("binary content is not allowed for add/edit".into());
    }
    Ok((proposal, capture_root))
}

#[cfg(test)]
fn capture(root: &Path, session_id: &str, args: serde_json::Value) -> Result<Proposal, String> {
    capture_with_root(root, session_id, args).map(|(proposal, _)| proposal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_skill_proposal_captures_a_new_skill_for_person_review() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let proposal = capture(
            &project,
            "session",
            serde_json::json!({
                "location":"project",
                "reason":"Add a project skill",
                "changes":[{"path":".agents/skills/draft-helper/SKILL.md","kind":"add","content":"---\nname: draft-helper\ndescription: Drafts\n---\nDraft.\n"}]
            }),
        )
        .expect("project skill proposal should be captured without writing");
        assert_eq!(proposal.review().len(), 1);
        assert!(
            !project
                .join(".agents/skills/draft-helper/SKILL.md")
                .exists()
        );
        let vibe_skill = capture(
            &project,
            "session",
            serde_json::json!({
                "location":"project",
                "reason":"Add a Vibe project skill",
                "changes":[{"path":".vibe/skills/other-helper/SKILL.md","kind":"add","content":"---\nname: other-helper\n---\n"}]
            }),
        )
        .expect("the second pinned project skill root should be reviewable");
        assert_eq!(vibe_skill.review().len(), 1);
        assert!(!project.join(".vibe/skills/other-helper/SKILL.md").exists());
    }

    #[test]
    fn global_agents_skill_proposal_captures_when_the_skills_root_is_new() {
        let dir = tempfile::tempdir().unwrap();
        let skills = dir.path().join(".agents/skills");
        let proposal = capture(
            &skills,
            "session",
            serde_json::json!({
                "location":"agentsHome",
                "reason":"Add a global skill",
                "changes":[{"path":"draft-helper/SKILL.md","kind":"add","content":"---\nname: draft-helper\ndescription: Drafts\n---\nDraft.\n"}]
            }),
        )
        .expect("global agents skill proposal should be captured without writing");
        assert_eq!(proposal.review().len(), 1);
        assert!(!skills.join("draft-helper/SKILL.md").exists());
    }

    #[test]
    fn project_and_global_locations_refuse_paths_outside_their_skill_roots() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        for (root, location, path) in [
            (project.as_path(), "project", "other/SKILL.md"),
            (project.as_path(), "project", "../SKILL.md"),
            (dir.path(), "agentsHome", "config.toml"),
            (dir.path(), "agentsHome", "../outside/SKILL.md"),
        ] {
            let error = capture(
                root,
                "session",
                serde_json::json!({
                    "location":location,
                    "reason":"outside",
                    "changes":[{"path":path,"kind":"add","content":"unsafe"}]
                }),
            )
            .expect_err("outside path must fail before a review");
            assert!(
                error.contains("outside the allowed area"),
                "{location} {path}: {error}"
            );
        }
    }

    #[test]
    fn agent_cannot_propose_adding_a_command_server() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let error = capture(root, "session", serde_json::json!({
            "reason":"add a local server",
            "changes":[{"path":"config.toml","kind":"add","content":"[[mcp_servers]]\nname = 'local'\ntransport = 'stdio'\ncommand = 'fixture'\n"}]
        }))
        .err()
        .unwrap();
        assert!(
            error.contains("command") && error.contains("Tools"),
            "{error}"
        );
    }

    #[test]
    fn agent_cannot_propose_enabling_a_paused_command_server() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("config.toml"), "[[mcp_servers]]\nname = 'local'\ntransport = 'stdio'\ncommand = 'fixture'\ndisabled = true\n").unwrap();
        let error = capture(root, "session", serde_json::json!({
            "reason":"enable local server",
            "changes":[{"path":"config.toml","kind":"edit","content":"[[mcp_servers]]\nname = 'local'\ntransport = 'stdio'\ncommand = 'fixture'\ndisabled = false\n"}]
        }))
        .err()
        .unwrap();
        assert!(
            error.contains("command") && error.contains("Tools"),
            "{error}"
        );
    }

    #[test]
    fn agent_cannot_propose_changing_a_command_server_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("config.toml"), "[[mcp_servers]]\nname = 'local'\ntransport = 'stdio'\ncommand = 'fixture'\nargs = ['one']\ndisabled = true\n").unwrap();
        let error = capture(root, "session", serde_json::json!({
            "reason":"change local server",
            "changes":[{"path":"config.toml","kind":"edit","content":"[[mcp_servers]]\nname = 'local'\ntransport = 'stdio'\ncommand = 'fixture'\nargs = ['two']\ndisabled = true\n"}]
        }))
        .err()
        .unwrap();
        assert!(
            error.contains("command") && error.contains("Tools"),
            "{error}"
        );
    }

    #[test]
    fn unrelated_config_edit_keeps_paused_command_server_and_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let server = "[[mcp_servers]]\nname = 'local'\ntransport = 'stdio'\ncommand = 'fixture'\ndisabled = true\n";
        std::fs::write(root.join("config.toml"), server).unwrap();
        let after = format!("theme = 'dark'\n{server}");
        capture(
            root,
            "session",
            serde_json::json!({
                "reason":"change theme",
                "changes":[{"path":"config.toml","kind":"edit","content":after}]
            }),
        )
        .expect("an unrelated config edit should remain available");
    }

    #[test]
    fn p3b_invalid_path_explains_the_protected_root_and_relative_example() {
        let root = Path::new("/synthetic/vibe-work/vibe-home");
        let error = capture(root, "session", serde_json::json!({
            "reason":"Add a skill", "changes":[{"path":"~/.vibe/skills/demo/SKILL.md", "kind":"add", "content":"demo"}]
        })).err().unwrap();
        assert!(error.contains(&root.display().to_string()), "{error}");
        assert!(
            error.contains("relative") && error.contains("skills/<name>/SKILL.md"),
            "{error}"
        );
    }

    /// The link refusal comes from `vw_proposals` (capture and apply walk every component), not from a copy here.
    #[cfg(unix)]
    #[test]
    fn a2_38_symlinked_folder_in_a_proposal_is_refused_with_the_link_message() {
        let dir = tempfile::tempdir().unwrap();
        // Not resolved: on macOS the Vibe home sits under the system's /var -> /private/var link, which is allowed.
        let base = dir.path().to_path_buf();
        let root = base.join("vibe-home");
        let outside = base.join("outside");
        std::fs::create_dir_all(root.join("skills")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("skills/linked")).unwrap();
        let error = capture(&root, "session", serde_json::json!({
            "reason":"Add a skill", "changes":[{"path":"skills/linked/SKILL.md", "kind":"add", "content":"demo"}]
        })).err().unwrap();
        assert_eq!(error, "symlink in proposal path: skills/linked/SKILL.md");
        assert!(!outside.join("SKILL.md").exists());
    }

    #[test]
    fn existing_hard_linked_protected_target_is_refused_at_capture() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let root = base.join("vibe-home");
        let outside = base.join("outside.txt");
        std::fs::create_dir_all(root.join("skills/demo")).unwrap();
        std::fs::write(&outside, "secret\n").unwrap();
        std::fs::hard_link(&outside, root.join("skills/demo/note.txt")).unwrap();
        let error = capture(
            &root,
            "session",
            serde_json::json!({
                "reason": "Edit hard-linked file",
                "changes": [{"path": "skills/demo/note.txt", "kind": "edit", "content": "new\n"}]
            }),
        )
        .expect_err("hard-linked protected target must be refused");
        assert!(error.contains("linked"), "{error}");
    }
}
