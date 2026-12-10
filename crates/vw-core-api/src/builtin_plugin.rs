//! The app's own built-in plugin must be in a chat. Vibe drops the whole plugin, without an error, from a chat that
//! starts while one of its files is held open by another program (a virus scanner opening a file it just saw written,
//! for example; Windows, Vibe 3.2.1: "Failed to digest plugin contents: Permission denied" or "No supported plugin
//! manifest was found", seen only in `plugins/local/list` issues; the chat's start still answers because the launcher's
//! plugin guard refuses a missing plugin only when its files are readable or another plugin took the name). The chat then runs
//! without the app's skills while the launch-time note (`working_note`) names them.
//!
//! After a chat starts, the core asks Vibe which skills the chat has. When none of the app's plugin is among them it
//! re-pins the chat through the existing reload path (`refresh_plugins_held`) every [`BuiltinPlugin::every`] for at
//! most [`BuiltinPlugin::budget`], which brings the plugin back once the file is free (a re-pin of the same chat after
//! the other program let go restored all of its skills). The shared AGENTS.md note stays as it was written at launch;
//! one chat's result cannot change another chat's instructions. When the budget ends without the plugin, Vibe's issue text (the
//! file name) is logged once; nothing else is shown and nothing stays pending, so the chat keeps working and later sends
//! are not refused.
//!
//! The plugin's trust is unchanged: only the folder the launch gave Vibe (`vw_host::agent_tools`), never a path from Vibe.
//! Depends on: the core's channels and the plugin refresh lock and re-pin (`plugin_refresh`).
//! Called by: `plugin_refresh::plugins_after_open` (after a `session/start` answered).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tracing::{debug, info, warn};
use vw_rpc::RpcError;

use crate::core::Core;
use crate::error::CoreError;

/// The plugin's manifest name.
const NAME: &str = crate::plugin_switches::BUNDLED_PLUGIN;

/// The folder the launch hands to Vibe as `--additional-builtin-plugin-root` (the plugin itself is its `vw` folder) and
/// how long a repair may take.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct BuiltinPlugin {
    /// The plugin root given to Vibe.
    pub root: PathBuf,
    /// How long, in all, a chat that lost the plugin is re-pinned again and again.
    pub budget: Duration,
    /// The wait between two re-pins.
    pub every: Duration,
}

impl BuiltinPlugin {
    /// The plugin root `root`, with the production timing (about 12 s in all, a re-pin every 2 s).
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            budget: Duration::from_secs(12),
            every: Duration::from_secs(2),
        }
    }
}

/// Whether a chat has the plugin's skills, and what Vibe said was wrong with the plugin's folder.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Reading {
    pub(crate) loaded: bool,
    pub(crate) issues: Vec<String>,
}

/// A session skill belongs to the bundled plugin only when its session pin names that installed root and its
/// active skill file lies in that pin. `skills/list` has no path in Vibe 3.2.1; `skills/installed` does.
pub(crate) fn reading(
    skills: &Value,
    installed: &Value,
    catalog: &Value,
    plugins: Option<&Value>,
    folder: &Path,
) -> Reading {
    let prefix = format!("{NAME}:");
    let loaded = catalog
        .pointer("/plugins/plugins")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|pin| {
            pin["name"] == NAME
                && pin["scope"] == "builtin"
                && pin["installedRoot"]
                    .as_str()
                    .is_some_and(|root| same_place(root, &folder.to_string_lossy()))
        })
        .filter_map(|pin| pin["pinnedRoot"].as_str())
        .any(|pinned| {
            skills["skills"].as_array().is_some_and(|all| {
                all.iter().any(|skill| {
                    let Some(slug) = skill["name"].as_str().and_then(|n| n.strip_prefix(&prefix))
                    else {
                        return false;
                    };
                    if slug.is_empty()
                        || !slug
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                        || skill["source"] != "plugin"
                        || skill["scope"] != "builtin"
                        || skill["active"] == false
                    {
                        return false;
                    }
                    let expected = Path::new(pinned).join("skills").join(slug).join("SKILL.md");
                    installed["skills"].as_array().is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["name"] == skill["name"]
                                && row["source"] == "plugin"
                                && row["scope"] == "builtin"
                                && row["active"] == true
                                && row["enabled"] != false
                                && row["path"].as_str().is_some_and(|path| {
                                    same_place(path, &expected.to_string_lossy())
                                })
                        })
                    })
                })
            })
        });
    let here = place(&folder.to_string_lossy());
    let issues = plugins
        .and_then(|list| list["issues"].as_array())
        .into_iter()
        .flatten()
        .filter(|issue| {
            issue["file"]
                .as_str()
                .is_some_and(|file| place(file).starts_with(&here))
        })
        .map(|issue| {
            // Only where and how bad, never Vibe's message: it can quote the plugin's own manifest text.
            let file = issue["file"].as_str().unwrap_or_default();
            // `place` only folds case and separators, so the folder prefix has the same length in the original.
            let relative = file
                .get(here.len()..)
                .unwrap_or_default()
                .trim_matches(['/', '\\']);
            let kind = issue["severity"].as_str().or(issue["code"].as_str());
            format!(
                "{} ({})",
                safe(relative, "plugin folder"),
                safe(kind.unwrap_or_default(), "issue")
            )
        })
        .collect();
    Reading { loaded, issues }
}

/// A short, single-line token for a log: letters, digits and path characters only, `empty` when nothing is left.
fn safe(text: &str, empty: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':'))
        .take(80)
        .collect();
    if kept.is_empty() {
        empty.to_owned()
    } else {
        kept
    }
}

/// What a failed request says about itself for a log line: the method and a bounded kind or code, never the
/// server's own message text (it can quote files, prompts or manifests).
pub(crate) fn failure(error: &RpcError) -> String {
    match error {
        RpcError::Timeout { method, .. } => format!("{method}: timed out"),
        RpcError::ServerDead(_) => "the server is dead".to_owned(),
        RpcError::Remote { method, error } => {
            format!("{method}: the server answered with {}", error.code.as_str())
        }
        RpcError::Encode { method, .. } | RpcError::Decode { method, .. } => {
            format!("{method}: the request or its answer could not be coded")
        }
        RpcError::Local { method, .. } => format!("{method}: the host could not send it"),
    }
}

/// The same for a core error (`refresh_plugins_held`): the method, the error code and the server's own short code
/// word, never the message.
pub(crate) fn core_failure(error: &CoreError) -> String {
    format!(
        "{}: {} {}",
        safe(error.method.as_deref().unwrap_or_default(), "plugin/reload"),
        error.code.as_str(),
        safe(error.server_code.as_deref().unwrap_or_default(), "-")
    )
}

/// A path as text for comparing places: one separator, no case.
fn place(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

fn same_place(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        place(a) == place(b)
    } else {
        a == b
    }
}

fn plugin_roots(catalog: &Value) -> BTreeSet<String> {
    catalog
        .pointer("/plugins/plugins")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|pin| [pin["installedRoot"].as_str(), pin["pinnedRoot"].as_str()])
        .flatten()
        .filter(|root| !root.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Core {
    /// After `session/start` answered `id`: checks, in the background, that the chat has the app's plugin and repairs it.
    pub(crate) fn check_builtin_plugin(&self, id: &str) {
        let Some(plugin) = self.shared.config.builtin_plugin.clone() else {
            return;
        };
        let (core, id) = (self.clone(), id.to_owned());
        tokio::spawn(async move { core.repair_builtin_plugin(&plugin, &id).await });
    }

    async fn read_builtin_plugin(&self, folder: &Path, id: &str) -> Option<Reading> {
        let skills = match self
            .shared
            .channels
            .request("skills/list", json!({"sessionId": id}))
            .await
        {
            Ok(answer) => answer,
            Err(error) => {
                warn!(session_id = id, failure = %failure(&error), "built-in plugin: the chat's skills could not be read; the app's plugin was not checked");
                return None;
            }
        };
        let installed = match self
            .shared
            .channels
            .request("skills/installed", json!({"sessionId": id}))
            .await
        {
            Ok(answer) => answer,
            Err(error) => {
                warn!(session_id = id, failure = %failure(&error), "built-in plugin: installed skills could not be read; the app's plugin was not checked");
                return None;
            }
        };
        let catalog = match self
            .shared
            .channels
            .request("plugin_catalog/read", json!({"sessionId": id}))
            .await
        {
            Ok(answer) => answer,
            Err(error) => {
                warn!(session_id = id, failure = %failure(&error), "built-in plugin: session plugin roots could not be read; the app's plugin was not checked");
                return None;
            }
        };
        let loaded = reading(&skills, &installed, &catalog, None, folder).loaded;
        // The issues only explain a plugin that is not there.
        let plugins = if loaded {
            None
        } else {
            self.shared
                .channels
                .request("plugins/local/list", json!({}))
                .await
                .ok()
        };
        Some(reading(
            &skills,
            &installed,
            &catalog,
            plugins.as_ref(),
            folder,
        ))
    }

    async fn session_plugin_roots(&self, id: &str) -> Option<BTreeSet<String>> {
        match self
            .shared
            .channels
            .request("plugin_catalog/read", json!({"sessionId": id}))
            .await
        {
            Ok(catalog) => Some(plugin_roots(&catalog)),
            Err(error) => {
                warn!(session_id = id, failure = %failure(&error), "built-in plugin: session plugin roots could not be recorded; the repair was not started");
                None
            }
        }
    }

    async fn repair_builtin_plugin(&self, plugin: &BuiltinPlugin, id: &str) {
        let started = tokio::time::Instant::now();
        let folder = plugin.root.join(NAME);
        let mut repins = 0_u32;
        let mut roots_before = None;
        let mut reported_roots = BTreeSet::new();
        loop {
            let Some(now) = self.read_builtin_plugin(&folder, id).await else {
                return;
            };
            if now.loaded {
                if repins > 0 {
                    info!(
                        session_id = id,
                        repins, "built-in plugin: back in the chat after re-pinning it"
                    );
                }
                return;
            }
            // The fixed launch note may still name skills this degraded chat lacks.
            if roots_before.is_none() {
                warn!(
                    session_id = id,
                    issue_count = now.issues.len(),
                    issues = ?now.issues,
                    "built-in plugin: Vibe Work's own plugin is missing from this chat (a file of it may be held open by another program); re-pinning"
                );
                roots_before = self.session_plugin_roots(id).await;
                if roots_before.is_none() {
                    return;
                }
            }
            if started.elapsed() + plugin.every > plugin.budget {
                warn!(
                    session_id = id,
                    repins,
                    issues = ?now.issues,
                    "built-in plugin: Vibe did not load Vibe Work's own plugin in this chat (a file of it may be held open by another program); given up"
                );
                return;
            }
            tokio::time::sleep(plugin.every).await;
            let _held = self.shared.plugin_refresh.lock(id).await;
            if !self.shared.channels.has_channel(id) {
                return;
            }
            if crate::recovery::working(&self.shared, id) {
                continue;
            }
            match self.refresh_plugins_held(id).await {
                Ok(()) => repins += 1,
                Err(error) => {
                    debug!(session_id = id, failure = %core_failure(&error), "built-in plugin: the re-pin did not finish");
                }
            }
            if let Some(before) = roots_before.as_ref() {
                let Some(after) = self.session_plugin_roots(id).await else {
                    warn!(
                        session_id = id,
                        "built-in plugin: plugin root audit failed after reload"
                    );
                    continue;
                };
                for root in after.difference(before) {
                    if reported_roots.insert(root.clone()) {
                        warn!(session_id = id, root = %root, "plugin root added by repair");
                    }
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
#[path = "builtin_plugin_tests.rs"]
mod tests;
