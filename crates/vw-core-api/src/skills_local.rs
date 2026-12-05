//! Local-skill editor commands through the gate's narrow Vibe methods.
//! Depends on known project folders, the session helper for merged names, and the existing
//! channel reload rules. Called only by `Command::SkillsLocal`; raw local calls are denied.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::command::{Command, Origin};
use crate::core::Core;
use crate::error::{CoreError, ErrorCode};
use crate::skills_local_view::{
    LocalSkillSummary, LocalSkillView, SkillsLocalApplied, SkillsLocalRequest, SkillsLocalResult,
};

#[path = "skills_local_files.rs"]
mod files;
#[path = "skills_local_write_guard.rs"]
mod write_guard;

const LIST: &str = "skills/local/list";
const READ: &str = "skills/local/read";
const WRITE: &str = "skills/local/write";
const TOGGLE: &str = "skills/local/setEnabled";
const DELETE: &str = "skills/local/delete";

type LocalScope = (Option<PathBuf>, Vec<PathBuf>, Vec<PathBuf>);

pub(crate) fn raw_local_skill_refusal(command: &Command) -> Option<CoreError> {
    matches!(command,
        Command::Call { method, .. } | Command::RequestConfirmation { method, .. }
            if method.starts_with("skills/local/"))
    .then(|| {
        CoreError::new(
            ErrorCode::Denied,
            "Use the skillsLocal editor command for personal and project skills.",
        )
    })
}

fn denied(reason: &'static str) -> CoreError {
    CoreError::new(ErrorCode::Denied, reason)
}

fn stale() -> CoreError {
    CoreError::new(
        ErrorCode::Stale,
        "The skill changed after you opened it. Load the file again; your text stays in the editor.",
    )
}

fn canonical(path: &Path) -> Option<PathBuf> {
    path.canonicalize()
        .ok()
        .filter(|resolved| resolved.is_dir())
}

fn exact_child(path: &Path, root: &Path) -> bool {
    let Some(parent) = path.parent().and_then(canonical) else {
        return false;
    };
    parent == root
}

fn skill_view(value: Value, method: &str) -> Result<LocalSkillView, CoreError> {
    let generated: vw_protocol::LocalSkillView =
        serde_json::from_value(value).map_err(|_| CoreError::bad_result(method, "skill"))?;
    Ok(LocalSkillView {
        name: generated.name,
        skill_name: generated.skill_name,
        description: generated.description,
        body: generated.body,
        assets: generated.assets,
        skipped_paths: generated.skipped_paths,
        path: generated.path,
        version: generated.version,
        enabled: generated.enabled,
        locked: generated.locked,
    })
}

fn scope_path(view: &LocalSkillView, roots: &[PathBuf]) -> Result<PathBuf, CoreError> {
    let path = PathBuf::from(&view.path);
    if !roots.iter().any(|root| exact_child(&path, root)) {
        return Err(denied(
            "The skill is outside this personal or project skill folder.",
        ));
    }
    Ok(path)
}

fn installed_identity(
    skill: &LocalSkillView,
    rows: impl IntoIterator<Item = vw_protocol::SkillSummary>,
) -> Option<bool> {
    let expected = canonical(Path::new(&skill.path))?;
    let mut another_active_copy = false;
    for row in rows {
        if row.name != skill.skill_name {
            continue;
        }
        let path = row
            .path
            .as_option()
            .and_then(|path| Path::new(path).parent())
            .and_then(canonical);
        if path.as_ref() == Some(&expected) {
            return row.active;
        }
        if path.is_some() && row.active == Some(true) {
            another_active_copy = true;
        }
    }
    another_active_copy.then_some(false)
}

impl Core {
    fn local_scope(&self, requested: Option<String>) -> Result<LocalScope, CoreError> {
        let mut app_roots: BTreeSet<_> = crate::projects_filing::main_folders(&self.shared)
            .into_iter()
            .filter_map(|folder| canonical(Path::new(&folder)))
            .collect();
        for open in self.shared.channels.open_channels() {
            if let Some(folder) = self
                .shared
                .names
                .cwd_of(&self.shared.store, &open.session_id)
                && let Some(root) = canonical(Path::new(&folder))
            {
                app_roots.insert(root);
            }
        }
        self.shared
            .gate
            .set_local_skill_project_roots(&app_roots.iter().cloned().collect::<Vec<_>>())
            .map_err(|_| denied("The known project folders changed. Open this project again."))?;
        let mut known = app_roots;
        known.extend(
            self.shared
                .gate
                .picked_roots()
                .into_iter()
                .filter_map(|path| canonical(&path)),
        );
        let known: Vec<_> = known.into_iter().collect();
        if let Some(requested) = requested {
            let path = PathBuf::from(requested);
            let root = canonical(&path).ok_or_else(|| {
                denied("Select a known project folder before changing its skills.")
            })?;
            if !known.contains(&root) {
                return Err(denied(
                    "Select a known project folder before changing its skills.",
                ));
            }
            let mut roots = vw_agent_tools::folders::effective_skill_roots(
                &self.shared.instructions.own_home,
                self.shared.agents_skills_root.as_deref(),
                Some(&root),
            );
            // Vibe reads `.vibe` first, but new project skills are written to `.agents`.
            roots.swap(0, 1);
            return Ok((Some(root), roots, known));
        }
        let own = &self.shared.instructions.own_home;
        if own.as_os_str().is_empty() {
            return Err(denied("This run has no Vibe Work skills folder."));
        }
        let own = canonical(own).unwrap_or_else(|| own.clone());
        let roots = vw_agent_tools::folders::effective_skill_roots(
            &own,
            self.shared.agents_skills_root.as_deref(),
            None,
        );
        Ok((None, roots, known))
    }

    async fn local_list(
        &self,
        origin: Origin,
        root: Option<&Path>,
        roots: &[PathBuf],
    ) -> Result<Vec<LocalSkillSummary>, CoreError> {
        let response = self
            .forward(origin, LIST, json!({"projectRoot": root}), None)
            .await?;
        let generated: vw_protocol::SkillsLocalListResponse =
            serde_json::from_value(response.result)
                .map_err(|_| CoreError::bad_result(LIST, "skills"))?;
        Ok(generated
            .skills
            .into_iter()
            .filter_map(|row| {
                let path = Path::new(&row.path);
                if !roots.iter().any(|root| exact_child(path, root)) {
                    return None;
                }
                Some(LocalSkillSummary {
                    name: row.name,
                    skill_name: row.skill_name,
                    description: row.description,
                    path: row.path,
                    enabled: row.enabled,
                    locked: row.locked,
                })
            })
            .collect())
    }

    async fn local_read(
        &self,
        origin: Origin,
        name: &str,
        root: Option<&Path>,
        roots: &[PathBuf],
    ) -> Result<LocalSkillView, CoreError> {
        let response = self
            .forward(
                origin,
                READ,
                json!({"name": name, "projectRoot": root}),
                None,
            )
            .await?;
        let skill = skill_view(
            response
                .result
                .get("skill")
                .cloned()
                .ok_or_else(|| CoreError::bad_result(READ, "skill"))?,
            READ,
        )?;
        scope_path(&skill, roots)?;
        Ok(skill)
    }

    async fn merged_names(&self, origin: Origin, folder: &Path) -> Result<Vec<String>, CoreError> {
        let id = self
            .start_helper_chat_in(origin, "Skills were not changed", folder)
            .await?;
        let reply = self
            .forward(origin, "skills/list", json!({"sessionId": id}), None)
            .await;
        if !self.end_helper_chat(&id).await {
            tracing::warn!(
                session_id = id,
                "own-skills helper remains temporary until shutdown"
            );
        }
        let response: vw_protocol::SkillsListResponse = serde_json::from_value(reply?.result)
            .map_err(|_| CoreError::bad_result("skills/list", "skills"))?;
        Ok(response
            .skills
            .into_iter()
            .map(|skill| skill.name)
            .collect())
    }

    async fn loaded_copy(
        &self,
        origin: Origin,
        folder: &Path,
        skill: &LocalSkillView,
    ) -> Result<Option<bool>, CoreError> {
        if !skill.enabled {
            return Ok(None);
        }
        let id = self
            .start_helper_chat_in(origin, "The skill was saved", folder)
            .await?;
        let reply = self
            .forward(origin, "skills/installed", json!({"sessionId": id}), None)
            .await;
        if !self.end_helper_chat(&id).await {
            tracing::warn!(
                session_id = id,
                "own-skills helper remains temporary until shutdown"
            );
        }
        let response: vw_protocol::SkillsInstalledResponse = serde_json::from_value(reply?.result)
            .map_err(|_| CoreError::bad_result("skills/installed", "skills"))?;
        Ok(installed_identity(skill, response.skills))
    }

    /// Runs one window or Debug API operation. Local methods are never exposed as agent tools.
    #[allow(
        clippy::too_many_lines,
        reason = "the ordered skill preflight, mutation and apply checks stay together"
    )]
    pub(crate) async fn skills_local(
        &self,
        origin: Origin,
        request: SkillsLocalRequest,
    ) -> Result<SkillsLocalResult, CoreError> {
        let _guard = self.shared.skills_lock.lock().await;
        let requested = match &request {
            SkillsLocalRequest::List { project_root }
            | SkillsLocalRequest::Read { project_root, .. }
            | SkillsLocalRequest::Write { project_root, .. }
            | SkillsLocalRequest::SetEnabled { project_root, .. }
            | SkillsLocalRequest::Delete { project_root, .. } => project_root.clone(),
        };
        let (root, roots, known) = self.local_scope(requested)?;
        let folder = root
            .as_deref()
            .unwrap_or(&self.shared.supervisor.work_dir())
            .to_path_buf();
        match request {
            SkillsLocalRequest::List { .. } => {
                let skills = self.local_list(origin, root.as_deref(), &roots).await?;
                let mut reserved: BTreeSet<_> = self
                    .merged_names(origin, &folder)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect();
                reserved.extend(skills.iter().map(|skill| skill.skill_name.clone()));
                Ok(SkillsLocalResult::List {
                    skills,
                    reserved_names: reserved.into_iter().collect(),
                })
            }
            SkillsLocalRequest::Read { name, .. } => {
                if files::single_segment(&name) {
                    let read_roots: Vec<&PathBuf> = if root.is_some() && roots.len() >= 2 {
                        vec![&roots[1], &roots[0]]
                    } else {
                        roots.iter().collect()
                    };
                    if let Some(candidate) = read_roots
                        .into_iter()
                        .map(|dir| dir.join(&name))
                        .find(|candidate| files::skill_candidate(candidate))
                    {
                        files::read_review(&candidate)?;
                    }
                }
                let skill = self
                    .local_read(origin, &name, root.as_deref(), &roots)
                    .await?;
                files::read_review(Path::new(&skill.path))?;
                Ok(SkillsLocalResult::Skill {
                    skill,
                    applied: None,
                    loaded: None,
                    load_note: None,
                })
            }
            SkillsLocalRequest::Write {
                name,
                description,
                body,
                assets,
                expected_version,
                ..
            } => {
                let edit_path = if let Some(expected) = &expected_version {
                    let current = self
                        .local_read(origin, &name, root.as_deref(), &roots)
                        .await?;
                    if &current.version != expected {
                        return Err(stale());
                    }
                    if current.body.len() > 256 * 1024 {
                        return Err(denied(
                            "This skill's body is too large for the editor. Edit it in its folder.",
                        ));
                    }
                    if !current.skipped_paths.is_empty() {
                        return Err(denied(
                            "This skill has files the editor cannot show. Edit it in its folder.",
                        ));
                    }
                    if current.assets.keys().any(|path| path.trim() != path) {
                        return Err(denied(
                            "Some file names in this skill cannot be kept unchanged here. Edit it in its folder.",
                        ));
                    }
                    if current.assets != assets {
                        return Err(denied(
                            "The files in this skill changed. Load the skill again before saving.",
                        ));
                    }
                    files::ordinary_skill_folder(Path::new(&current.path))?;
                    Some(PathBuf::from(&current.path))
                } else if self.merged_names(origin, &folder).await?.contains(&name) {
                    return Err(denied(
                        "A skill with this name already exists. Choose another name.",
                    ));
                } else {
                    None
                };
                let write_root = if let Some(path) = &edit_path {
                    path.parent().ok_or_else(|| {
                        denied("This skill folder is no longer available. Load it again.")
                    })?
                } else {
                    roots.first().ok_or_else(|| {
                        denied("This run has no personal or project skill folder.")
                    })?
                };
                write_guard::check(write_root, edit_path.as_deref())?;
                let response = self.forward(origin, WRITE, json!({
                    "name": name, "description": description, "body": body,
                    "assets": assets, "expectedVersion": expected_version, "projectRoot": root.as_deref(),
                }), None).await?;
                let skill = skill_view(
                    response
                        .result
                        .get("skill")
                        .cloned()
                        .ok_or_else(|| CoreError::bad_result(WRITE, "skill"))?,
                    WRITE,
                )?;
                scope_path(&skill, &roots)?;
                let applied = self.apply_local_skills(origin, root.as_deref()).await;
                let (loaded, load_note) = if root.is_none() {
                    match self.loaded_copy(origin, &folder, &skill).await {
                        Ok(Some(loaded)) => (Some(loaded), None),
                        Ok(None) if skill.enabled => (None, Some("Saved, but Vibe could not check whether this skill is offered. Open a chat to check it.".to_owned())),
                        Ok(None) => (None, None),
                        Err(_) => (None, Some("Saved, but Vibe could not check whether this skill is offered. Open a chat to check it.".to_owned())),
                    }
                } else {
                    (None, None)
                };
                Ok(SkillsLocalResult::Skill {
                    skill,
                    applied: Some(applied),
                    loaded,
                    load_note,
                })
            }
            SkillsLocalRequest::SetEnabled { name, enabled, .. } => {
                let before = self
                    .local_read(origin, &name, root.as_deref(), &roots)
                    .await?;
                self.forward(
                    origin,
                    TOGGLE,
                    json!({"name": &name, "enabled": enabled, "projectRoot": root.as_deref()}),
                    None,
                )
                .await?;
                let skill = self
                    .local_read(origin, &name, root.as_deref(), &roots)
                    .await?;
                if before.name != skill.name {
                    return Err(CoreError::bad_result(TOGGLE, "same skill"));
                }
                let applied = self.apply_local_skills(origin, root.as_deref()).await;
                Ok(SkillsLocalResult::Skill {
                    skill,
                    applied: Some(applied),
                    loaded: None,
                    load_note: None,
                })
            }
            SkillsLocalRequest::Delete { name, .. } => {
                let before = self
                    .local_read(origin, &name, root.as_deref(), &roots)
                    .await?;
                let path = PathBuf::from(&before.path);
                let review = files::delete_review(&path, root.is_none())?;
                let other_roots: Vec<_> = known
                    .iter()
                    .filter(|candidate| Some(candidate.as_path()) != root.as_deref())
                    .cloned()
                    .collect();
                if other_roots.len() > 32 {
                    return Err(denied(
                        "Too many known project folders to preserve other skills' settings. Close unused projects and try again.",
                    ));
                }
                let params = json!({"name": &name, "projectRoot": root.as_deref(), "otherProjectRoots": other_roots});
                let disclosure = vw_gate::LocalSkillDeleteDisclosure {
                    name: name.clone(),
                    folder: path.to_string_lossy().into_owned(),
                    other_files: review.other_files(),
                    linked_target: review.linked_target(),
                };
                let token = self
                    .shared
                    .gate
                    .request_local_skill_delete_confirmation(
                        &params,
                        crate::command::requester(origin),
                        &disclosure,
                    )
                    .await
                    .map_err(|error| CoreError::from_gate(DELETE, &error))?;
                let (current_root, current_roots, current_known) = self.local_scope(
                    root.as_ref()
                        .map(|path| path.to_string_lossy().into_owned()),
                )?;
                if current_root != root || current_roots != roots || current_known != known {
                    return Err(stale());
                }
                if files::delete_review(&path, root.is_none()).map_err(|_| stale())? != review {
                    return Err(stale());
                }
                let current = self
                    .local_read(origin, &name, root.as_deref(), &roots)
                    .await?;
                if before.version != current.version || before.path != current.path {
                    return Err(stale());
                }
                // `local_read` awaited the provider after the first review. Recheck the exact
                // folder identity and files at the last app-controlled point before deletion.
                if files::delete_review(&path, root.is_none()).map_err(|_| stale())? != review {
                    return Err(stale());
                }
                self.forward(origin, DELETE, params, Some(token.as_str().to_owned()))
                    .await?;
                let applied = self.apply_local_skills(origin, root.as_deref()).await;
                Ok(SkillsLocalResult::Deleted { name, applied })
            }
        }
    }

    async fn apply_local_skills(&self, origin: Origin, root: Option<&Path>) -> SkillsLocalApplied {
        let (mut reopened, mut waiting) = (0_u32, 0_u32);
        for open in self.shared.channels.open_channels() {
            let id = open.session_id;
            if let Some(root) = root {
                let same = self
                    .shared
                    .names
                    .cwd_of(&self.shared.store, &id)
                    .as_deref()
                    .and_then(|cwd| canonical(Path::new(cwd)))
                    .is_some_and(|cwd| cwd == root);
                if !same {
                    continue;
                }
            }
            if files::never_used(&self.shared, &id) {
                let params = json!({"sessionId": id, "reloadRuntime": true});
                if self
                    .forward(origin, "config/reload", params, None)
                    .await
                    .is_ok()
                {
                    reopened += 1;
                }
            } else if crate::recovery::quiet(&self.shared, &id) {
                if self.shared.channels.close(&id).await {
                    reopened += 1;
                }
            } else {
                self.shared.channels.close_when_quiet(&id);
                waiting += 1;
            }
        }
        SkillsLocalApplied { reopened, waiting }
    }
}

#[cfg(test)]
mod tests {
    use super::{LocalSkillView, installed_identity};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::path::Path;

    fn view(path: &Path) -> LocalSkillView {
        LocalSkillView {
            name: "own-folder".to_owned(),
            skill_name: "same-skill".to_owned(),
            description: String::new(),
            body: String::new(),
            assets: BTreeMap::new(),
            skipped_paths: Vec::new(),
            path: path.to_string_lossy().into_owned(),
            version: String::new(),
            enabled: true,
            locked: false,
        }
    }

    fn row(path: Option<&Path>, active: bool) -> vw_protocol::SkillSummary {
        let mut value = json!({
            "name":"same-skill", "description":"", "prompt":"", "active":active,
        });
        value["path"] = path.map_or(serde_json::Value::Null, |path| json!(path.join("SKILL.md")));
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn loaded_status_requires_canonical_saved_folder_identity() {
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("own-folder");
        let other = dir.path().join("other-folder");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(
            installed_identity(&view(&own), [row(Some(&own), true)]),
            Some(true)
        );
        assert_eq!(
            installed_identity(&view(&own), [row(Some(&other), true)]),
            Some(false),
            "another active same-name folder means this saved folder was skipped"
        );
        let missing = dir.path().join("missing-folder");
        assert_eq!(
            installed_identity(&view(&missing), [row(Some(&missing), true)]),
            None,
            "two unresolved paths must not match as identities"
        );
        assert_eq!(
            installed_identity(&view(&own), [row(None, true)]),
            None,
            "a stripped installed path cannot identify the saved folder"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_guard_refuses_linked_skill_root() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().canonicalize().unwrap().join("project");
        let landing = project.join("landing");
        std::fs::create_dir_all(project.join(".agents")).unwrap();
        std::fs::create_dir_all(&landing).unwrap();
        let root = project.join(".agents/skills");
        std::os::unix::fs::symlink(landing, &root).unwrap();
        assert!(super::write_guard::check(&root, None).is_err());
    }

    #[test]
    fn write_guard_refuses_hardlinked_skill_file() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("skills");
        let skill = root.join("shared");
        std::fs::create_dir_all(&skill).unwrap();
        let file = skill.join("SKILL.md");
        std::fs::write(&file, "# shared\n").unwrap();
        std::fs::hard_link(&file, base.join("outside.md")).unwrap();
        assert!(super::write_guard::check(&root, Some(&skill)).is_err());
    }

    #[test]
    fn write_guard_allows_first_skill_in_missing_root() {
        let dir = tempfile::tempdir().unwrap();
        // Editor callers resolve the existing home or project before adding the skill area.
        let root = dir.path().canonicalize().unwrap().join("new-home/skills");
        assert!(super::write_guard::check(&root, None).is_ok());
    }
}
