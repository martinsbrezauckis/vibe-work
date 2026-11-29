//! The person's persisted tool permissions, independent of Vibe's access-mode overrides.
//! The authenticated hook and app-owned MCP receipt share this per-core cache. It is invalidated when a chat
//! reloads or writes configuration; an ordinary tool call never reparses config files.
use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use std::time::{Duration, Instant};
use vw_agent_tools::wire::{SERVER_NAME, tools as names};

/// If Vibe has not reported a policy yet, examine both supported policy layers conservatively.
pub(super) const UNKNOWN_POLICY: &str = "__unknown__";

/// Config keys that govern this tool. App search and panel reads also honor the person's native read rules.
pub(super) fn governing(tool: &str) -> Vec<String> {
    let leaf = tool.rsplit('.').next().unwrap_or(tool);
    let mut list = if tool.starts_with("mcp_vw.") {
        vec![format!("{SERVER_NAME}_{leaf}")]
    } else {
        vec![leaf.to_owned()]
    };
    match leaf {
        names::SEARCH => list.extend(["read_file".to_owned(), "grep".to_owned()]),
        names::PANEL_READ | names::HANDBOOK_CHECK | names::HANDBOOK_ANSWERS => {
            list.push("read_file".to_owned());
        }
        _ => {}
    }
    list
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Rule {
    #[default]
    Unset,
    Ask,
    Never,
}

impl Rule {
    pub(super) fn stricter(self, other: Self) -> Self {
        match (self, other) {
            (Self::Never, _) | (_, Self::Never) => Self::Never,
            (Self::Ask, _) | (_, Self::Ask) => Self::Ask,
            _ => Self::Unset,
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Rules {
    entries: BTreeMap<String, Rule>,
    mcp_servers: BTreeSet<String>,
}

impl Rules {
    pub(super) fn for_names(&self, names: &[String]) -> Rule {
        names.iter().fold(Rule::Unset, |decision, name| {
            decision.stricter(self.entries.get(name).copied().unwrap_or_default())
        })
    }

    pub(super) fn for_server(&self, server: &str) -> Rule {
        let prefix = format!("{server}_");
        self.entries
            .iter()
            .filter(|(name, _)| name.starts_with(&prefix))
            .fold(Rule::Unset, |decision, (_, rule)| decision.stricter(*rule))
    }

    pub(super) fn for_any_mcp(&self) -> Rule {
        let known = self
            .mcp_servers
            .iter()
            .fold(Rule::Unset, |decision, server| {
                decision.stricter(self.for_server(server))
            });
        self.entries
            .iter()
            .filter(|(name, _)| name.starts_with("connector_"))
            .fold(known, |decision, (_, rule)| decision.stricter(*rule))
    }

    fn parse(&mut self, text: &str, path: &Path) -> Result<(), String> {
        let parsed: toml::Table = match text.parse() {
            Ok(table) => table,
            Err(_) if !text.contains("[tools") && !text.contains("disabled_tools") => {
                return Ok(());
            }
            Err(_) => return Err(problem(path)),
        };
        if let Some(settings) = parsed.get("tools") {
            let tools = settings.as_table().ok_or_else(|| problem(path))?;
            for (name, setting) in tools {
                let setting = setting.as_table().ok_or_else(|| problem(path))?;
                let Some(permission) = setting.get("permission") else {
                    continue;
                };
                let rule = match permission.as_str() {
                    Some("ask") => Rule::Ask,
                    Some("never") => Rule::Never,
                    Some("always") => Rule::Unset,
                    _ => return Err(problem(path)),
                };
                let old = self.entries.get(name).copied().unwrap_or_default();
                if old.stricter(rule) != Rule::Unset {
                    self.entries.insert(name.to_owned(), old.stricter(rule));
                }
            }
        }
        if let Some(disabled) = parsed.get("disabled_tools") {
            for name in disabled.as_array().ok_or_else(|| problem(path))? {
                let name = name.as_str().ok_or_else(|| problem(path))?;
                self.entries.insert(name.to_owned(), Rule::Never);
            }
        }
        if let Some(servers) = parsed.get("mcp_servers").and_then(toml::Value::as_array) {
            for server in servers {
                let name = server
                    .get("name")
                    .and_then(toml::Value::as_str)
                    .ok_or_else(|| problem(path))?;
                self.mcp_servers.insert(name.to_owned());
                if let Some(disabled) = server.get("disabled_tools") {
                    for tool in disabled.as_array().ok_or_else(|| problem(path))? {
                        let tool = tool.as_str().ok_or_else(|| problem(path))?;
                        self.entries.insert(format!("{name}_{tool}"), Rule::Never);
                    }
                }
            }
        }
        Ok(())
    }
}

fn problem(path: &Path) -> String {
    format!(
        "Not run: cannot check tool rules in {}. Open this config file and fix the rule.",
        path.display()
    )
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Context {
    pub source: String,
    pub home: PathBuf,
    pub roots: Vec<PathBuf>,
    pub mode: String,
    pub agent: Option<String>,
}

#[derive(Default)]
pub(super) struct Cache {
    entries: BTreeMap<Context, Entry>,
}

struct Entry {
    rules: Result<Rules, String>,
    stamps: Vec<Option<Stamp>>,
}

/// File metadata catches an agent's config edit before its next call without reparsing unchanged files.
#[derive(Eq, PartialEq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    readonly: bool,
    readable: bool,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(Stamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        created: meta.created().ok(),
        readonly: meta.permissions().readonly(),
        readable: std::fs::File::open(path).is_ok(),
        #[cfg(unix)]
        dev: meta.dev(),
        #[cfg(unix)]
        ino: meta.ino(),
        #[cfg(unix)]
        ctime: meta.ctime(),
        #[cfg(unix)]
        ctime_nsec: meta.ctime_nsec(),
    })
}

impl Cache {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(super) fn rules(&mut self, context: &Context) -> Result<Rules, String> {
        if self.entries.len() >= 512 {
            self.clear();
        }
        let stamps: Vec<_> = config_paths(context)?
            .iter()
            .map(|path| stamp(path))
            .collect();
        if self
            .entries
            .get(context)
            .is_none_or(|entry| entry.stamps != stamps)
        {
            self.entries.insert(
                context.clone(),
                Entry {
                    rules: load(context),
                    stamps,
                },
            );
        }
        self.entries.get(context).map_or_else(
            || Err("Not run: cannot check this chat's tool rules.".to_owned()),
            |entry| entry.rules.clone(),
        )
    }
}

fn valid_profile(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\']) && !matches!(name, "." | "..")
}

fn config_paths(context: &Context) -> Result<Vec<PathBuf>, String> {
    vw_agent_tools::folders::rule_sources::config_paths(
        &context.home,
        &context.roots,
        &context.mode,
        context.agent.as_deref(),
        UNKNOWN_POLICY,
    )
    .map_err(|_| "Not run: cannot check this chat's tool rules.".to_owned())
}

fn load(context: &Context) -> Result<Rules, String> {
    if !valid_profile(&context.mode)
        || context
            .agent
            .as_deref()
            .is_some_and(|agent| !valid_profile(agent))
    {
        return Err("Not run: cannot check this chat's tool rules.".into());
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut paths = config_paths(context)?;
    let cache = paths
        .pop()
        .ok_or_else(|| "Not run: cannot check this chat's tool rules.".to_owned())?;
    let mut rules = Rules::default();
    for path in paths {
        if Instant::now() >= deadline {
            return Err("Not run: checking tool rules took too long.".into());
        }
        if let Some(text) = crate::search_read_rules::read(&path).map_err(|_| problem(&path))? {
            rules.parse(&text, &path)?;
        }
    }
    if let Some(text) = crate::search_read_rules::read(&cache).map_err(|_| problem(&cache))? {
        let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|_| problem(&cache))?;
        for payload in parsed.as_object().into_iter().flat_map(|m| m.values()) {
            if let Some(text) = payload["payload"].as_str() {
                rules.parse(text, &cache)?;
            }
        }
    }
    if let Ok(text) = std::env::var("VIBE_TOOLS") {
        let tools: toml::Table = serde_json::from_str(&text)
            .map_err(|_| "Not run: cannot check VIBE_TOOLS tool rules.".to_owned())?;
        let mut table = toml::Table::new();
        table.insert("tools".into(), toml::Value::Table(tools));
        rules.parse(
            &toml::to_string(&table).map_err(|_| "Cannot check tool rules.")?,
            Path::new("VIBE_TOOLS"),
        )?;
    }
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_call_sees_a_config_change_without_reload() {
        let home = std::env::temp_dir().join(format!(
            "vw-tool-rules-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        let file = home.join("config.toml");
        std::fs::write(&file, "[tools.write_file]\npermission='ask'\n").unwrap();
        let context = Context {
            source: "chat".into(),
            home: home.clone(),
            roots: Vec::new(),
            mode: "accept-edits".into(),
            agent: None,
        };
        let mut cache = Cache::default();
        assert_eq!(
            cache
                .rules(&context)
                .unwrap()
                .for_names(&["write_file".into()]),
            Rule::Ask
        );
        std::fs::write(&file, "[tools.write_file]\npermission='never'\n").unwrap();
        assert_eq!(
            cache
                .rules(&context)
                .unwrap()
                .for_names(&["write_file".into()]),
            Rule::Never
        );
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn linked_home_and_project_ancestors_load_the_persons_rules() {
        use std::os::unix::fs::symlink;

        for linked in ["home", "project"] {
            let temp = tempfile::tempdir().unwrap();
            let home_real = temp.path().join("home-real");
            let project_real = temp.path().join("project-real");
            std::fs::create_dir_all(&home_real).unwrap();
            std::fs::create_dir_all(project_real.join(".vibe")).unwrap();
            std::fs::write(
                home_real.join("config.toml"),
                "[tools.bash]\npermission='never'\n",
            )
            .unwrap();
            std::fs::write(
                project_real.join(".vibe/config.toml"),
                "[tools.write_file]\npermission='ask'\n",
            )
            .unwrap();
            let home = if linked == "home" {
                let alias = temp.path().join("home-link");
                symlink(&home_real, &alias).unwrap();
                alias
            } else {
                home_real
            };
            let project = if linked == "project" {
                let alias = temp.path().join("project-link");
                symlink(&project_real, &alias).unwrap();
                alias
            } else {
                project_real
            };
            let context = Context {
                source: "chat".into(),
                home,
                roots: vec![project],
                mode: "auto-approve".into(),
                agent: None,
            };
            let rules = Cache::default()
                .rules(&context)
                .unwrap_or_else(|error| panic!("{linked}: {error}"));
            assert_eq!(rules.for_names(&["bash".into()]), Rule::Never, "{linked}");
            assert_eq!(
                rules.for_names(&["write_file".into()]),
                Rule::Ask,
                "{linked}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn linked_config_file_follows_the_pinned_vibe_rule_source() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let target = temp.path().join("person-rules.toml");
        std::fs::write(&target, "[tools.write_file]\npermission='ask'\n").unwrap();
        symlink(&target, home.join("config.toml")).unwrap();
        let context = Context {
            source: "chat".into(),
            home,
            roots: Vec::new(),
            mode: "auto-approve".into(),
            agent: None,
        };
        let mut cache = Cache::default();
        assert_eq!(
            cache
                .rules(&context)
                .unwrap()
                .for_names(&["write_file".into()]),
            Rule::Ask
        );
        std::fs::write(&target, "[tools.write_file]\npermission='never'\n").unwrap();
        assert_eq!(
            cache
                .rules(&context)
                .unwrap()
                .for_names(&["write_file".into()]),
            Rule::Never
        );
    }

    #[test]
    fn explicit_rules_are_strict_and_unrelated_bad_config_is_ignored() {
        let mut rules = Rules::default();
        let path = Path::new("/tmp/config.toml");
        rules
            .parse("[tools.write_file]\npermission='ask'", path)
            .unwrap();
        rules
            .parse("[tools.write_file]\npermission='always'", path)
            .unwrap();
        assert_eq!(rules.for_names(&["write_file".into()]), Rule::Ask);
        rules
            .parse("[tools.write_file]\npermission='never'", path)
            .unwrap();
        assert_eq!(rules.for_names(&["write_file".into()]), Rule::Never);
        assert_eq!(rules.parse("broken = [", path), Ok(()));
        assert!(
            rules
                .parse("[tools.bash]\npermission='maybe'", path)
                .is_err()
        );
        assert_eq!(
            rules.for_any_mcp(),
            Rule::Unset,
            "a native rule cannot add a card to an unmapped MCP call"
        );
        rules
            .parse(
                "[tools.fixture_good]\npermission='never'\n[[mcp_servers]]\nname='fixture'",
                path,
            )
            .unwrap();
        assert_eq!(rules.for_any_mcp(), Rule::Never);
    }

    #[test]
    fn wrong_person_rule_is_reported_until_the_person_fixes_it() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("config.toml");
        let context = Context {
            source: "chat".into(),
            home: temp.path().to_path_buf(),
            roots: Vec::new(),
            mode: "auto-approve".into(),
            agent: None,
        };
        let mut cache = Cache::default();
        for invalid in [
            "[tools.write_file]\npermission='sometimes'\n",
            "[tools\npermission='ask'\n",
            "tools = 'ask'\n",
        ] {
            std::fs::write(&file, invalid).unwrap();
            let physical = std::fs::canonicalize(&file).unwrap();
            assert_eq!(cache.rules(&context).err(), Some(problem(&physical)));
        }
        std::fs::write(&file, "unrelated = [").unwrap();
        assert_eq!(
            cache
                .rules(&context)
                .unwrap()
                .for_names(&["write_file".into()]),
            Rule::Unset
        );
        std::fs::write(&file, "[tools.write_file]\npermission='always'\n").unwrap();
        assert_eq!(
            cache
                .rules(&context)
                .unwrap()
                .for_names(&["write_file".into()]),
            Rule::Unset
        );
    }
}
