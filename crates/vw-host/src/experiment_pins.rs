//! Pins unsupported experiments off in the app-owned Vibe config and migrates retired keys.
//! Depends on TOML parsing/editing; written by [`crate::startup_config`] in both launch paths before Vibe starts.
//! Registry skills and the model catalog default on. Separate app-owned markers record each first default so a later
//! personal choice survives Vibe config rewrites. Preserves access mode, comments and unrelated values. Invalid TOML
//! is left for Vibe to diagnose. The parsed result must match the intended migration before writing.

use std::path::{Path, PathBuf};

use crate::startup_config::{Draft, Staged, Written};

use toml::{Table, Value};
use toml_edit::{DocumentMut, value};

/// The keys pinned off (top level of Vibe's config).
pub const KEYS: [&str; vw_supervisor::EXPERIMENT_CONFIG_KEYS.len()] =
    vw_supervisor::EXPERIMENT_CONFIG_KEYS;

/// Stable features disabled until the app offers them through its own controls.
pub const STABLE_KEYS: [&str; 1] = vw_supervisor::STABLE_CONFIG_KEYS;

/// Registry skills have their own default; all unsupported experiments remain unavailable.
const NOTE: &str = "# Vibe Work: unsupported experimental features stay off.";
const PREVIOUS_NOTE: &str = "# Vibe Work: Mistral's experimental features stay off.";
const OLD_NOTE: &str =
    "# Vibe Work: Mistral's experiments do not switch these on (set one to true to opt in).";
const OLD_COW: &str = "experimental_worktree_copy_on_write";
const COW: &str = "worktree_copy_on_write";
const REGISTRY: &str = "experimental_enable_registry_skills";
const MODEL_CATALOG: &str = "enable_model_catalog";
const OLD_MODEL_CATALOG: &str = "experimental_enable_model_catalog";
// App-owned state in the managed home, outside the config Vibe rewrites; removed with that home.
const REGISTRY_MIGRATION: &str = ".vw-registry-skills-default-v1";
const CATALOG_MIGRATION: &str = ".vw-model-catalog-default-v1";

/// What [`ensure`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperimentPins {
    /// The keys added as `false`.
    pub added: Vec<&'static str>,
    /// Existing experimental keys reset to `false`.
    pub disabled: Vec<&'static str>,
    /// Why the file was left unchanged, when it was not valid TOML or the edit could not be verified.
    pub skipped: Option<String>,
}

impl ExperimentPins {
    fn skipped(why: &str) -> Self {
        Self {
            added: Vec::new(),
            disabled: Vec::new(),
            skipped: Some(why.to_owned()),
        }
    }
}

/// Returns the migrated config and pin outcome, or `None` if no values need changing. Pure.
#[must_use]
pub fn with_pins_off(existing: &str) -> (Option<String>, ExperimentPins) {
    edited(existing, false, true)
}

fn enable(doc: &mut DocumentMut, expected: &mut Table, key: &str) {
    let decor = doc
        .get(key)
        .and_then(toml_edit::Item::as_value)
        .map(|v| v.decor().clone());
    doc[key] = value(true);
    if let (Some(decor), Some(new)) = (decor, doc[key].as_value_mut()) {
        *new.decor_mut() = decor;
    }
    expected.insert(key.into(), Value::Boolean(true));
}

fn migrate_approval_policy(doc: &mut DocumentMut, expected: &mut Table) {
    // Vibe 3.1.4 separates the chosen agent from its approval policy. An older
    // config used default_agent for both; retain that person's access choice.
    let legacy_policy = expected
        .get("default_agent")
        .and_then(Value::as_str)
        .and_then(vw_gate::saved_policy)
        .map(str::to_owned);
    if let Some(policy) = legacy_policy {
        if !doc.contains_key("default_approval_policy") {
            doc["default_approval_policy"] = value(policy.as_str());
            expected.insert("default_approval_policy".into(), Value::String(policy));
        }
        // Retain the original key and value decorations, including personal comments.
        let decor = doc
            .get("default_agent")
            .and_then(toml_edit::Item::as_value)
            .map(|v| v.decor().clone());
        doc["default_agent"] = value("default");
        if let (Some(decor), Some(new)) = (decor, doc["default_agent"].as_value_mut()) {
            *new.decor_mut() = decor;
        }
        expected.insert("default_agent".into(), Value::String("default".into()));
    }
    if !doc.contains_key("default_agent") {
        doc["default_agent"] = value("default");
        expected.insert("default_agent".into(), Value::String("default".into()));
    }
    // Normalize an explicit retired or invalid scalar before launch too. Keep its personal
    // comments, and use the same saved-policy matrix as chat migration.
    let normalized = expected
        .get("default_approval_policy")
        .and_then(Value::as_str)
        .map(|policy| vw_gate::saved_policy(policy).unwrap_or("accept-edits"));
    if let Some(policy) = normalized
        && doc
            .get("default_approval_policy")
            .and_then(toml_edit::Item::as_str)
            != Some(policy)
    {
        let decor = doc
            .get("default_approval_policy")
            .and_then(toml_edit::Item::as_value)
            .map(|item| item.decor().clone());
        doc["default_approval_policy"] = value(policy);
        if let (Some(decor), Some(item)) = (decor, doc["default_approval_policy"].as_value_mut()) {
            *item.decor_mut() = decor;
        }
        expected.insert(
            "default_approval_policy".into(),
            Value::String(policy.into()),
        );
    }
    if !doc.contains_key("default_approval_policy") {
        doc["default_approval_policy"] = value("accept-edits");
        expected.insert(
            "default_approval_policy".into(),
            Value::String("accept-edits".into()),
        );
    }
}

/// Preserve a saved 3.1.4 catalog choice and its comments; the stable key wins if both exist.
fn migrate_model_catalog_key(doc: &mut DocumentMut, expected: &mut Table) {
    if let Some((old_key, old)) = doc.as_table_mut().remove_entry(OLD_MODEL_CATALOG)
        && !doc.contains_key(MODEL_CATALOG)
    {
        let mut key = toml_edit::Key::new(MODEL_CATALOG);
        *key.leaf_decor_mut() = old_key.leaf_decor().clone();
        *key.dotted_decor_mut() = old_key.dotted_decor().clone();
        doc.as_table_mut().insert_formatted(&key, old);
    }
    if let Some(old) = expected.remove(OLD_MODEL_CATALOG) {
        expected.entry(MODEL_CATALOG).or_insert(old);
    }
}

fn edited(
    existing: &str,
    migrate_registry: bool,
    migrate_catalog: bool,
) -> (Option<String>, ExperimentPins) {
    let Ok(mut expected) = existing.parse::<Table>() else {
        return (
            None,
            ExperimentPins::skipped("config.toml is not valid TOML; Vibe reports the error itself"),
        );
    };
    let Ok(mut doc) = existing.parse::<DocumentMut>() else {
        return (
            None,
            ExperimentPins::skipped("config.toml could not be edited"),
        );
    };
    let mut outcome = ExperimentPins {
        added: Vec::new(),
        disabled: Vec::new(),
        skipped: None,
    };
    // The stable replacement defaults on. Retired keys also fail strict config validation.
    // Carry the old monitoring line's comment to the replacement, then pin its value below.
    if let Some(old) = doc.remove("experimental_enable_pr_monitoring")
        && !doc.contains_key("enable_pr_monitoring")
    {
        doc["enable_pr_monitoring"] = old;
    }
    if let Some(old) = expected.remove("experimental_enable_pr_monitoring") {
        expected.entry("enable_pr_monitoring").or_insert(old);
    }
    doc.remove("experimental_enable_pr_discovery");
    expected.remove("experimental_enable_pr_discovery");
    doc.remove("smart_approve_default");
    expected.remove("smart_approve_default");
    if let Some(old) = doc.remove(OLD_COW)
        && !doc.contains_key(COW)
    {
        doc[COW] = old;
    }
    if let Some(old) = expected.remove(OLD_COW) {
        expected.entry(COW).or_insert(old);
    }
    migrate_approval_policy(&mut doc, &mut expected);
    // This key was removed in 3.1.4 and strict config validation rejects it.
    doc.remove("experimental_enable_local_projects");
    expected.remove("experimental_enable_local_projects");
    migrate_model_catalog_key(&mut doc, &mut expected);
    if !doc.contains_key(REGISTRY)
        || (migrate_registry && expected.get(REGISTRY).and_then(Value::as_bool) == Some(false))
    {
        enable(&mut doc, &mut expected, REGISTRY);
    }
    // Enable the catalog on a first launch only when no catalog choice was saved.
    // An explicit 3.1.4 false remains the person's choice even without our marker.
    if migrate_catalog && !expected.contains_key(MODEL_CATALOG) {
        enable(&mut doc, &mut expected, MODEL_CATALOG);
    }
    for key in KEYS.into_iter().chain(STABLE_KEYS) {
        match expected.get(key) {
            None => outcome.added.push(key),
            Some(Value::Boolean(false)) => continue,
            Some(_) => outcome.disabled.push(key),
        }
        let decor = doc
            .get(key)
            .and_then(toml_edit::Item::as_value)
            .map(|v| v.decor().clone());
        doc[key] = value(false);
        if let (Some(decor), Some(new)) = (decor, doc[key].as_value_mut()) {
            *new.decor_mut() = decor;
        }
        expected.insert(key.into(), Value::Boolean(false));
    }
    let values_changed = doc.to_string() != existing;
    let mut out = doc
        .to_string()
        .replace(OLD_NOTE, NOTE)
        .replace(PREVIOUS_NOTE, NOTE);
    if !out.contains(NOTE) {
        out = if values_changed {
            format!("{NOTE}\n{out}")
        } else {
            crate::config_comments::insert_missing(&out, None, REGISTRY, &[NOTE])
                .unwrap_or_else(|| format!("{NOTE}\n{out}"))
        };
    }
    if existing.contains("\r\n") {
        out = out.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    if !out.parse::<Table>().is_ok_and(|after| after == expected) {
        return (
            None,
            ExperimentPins::skipped("the edit could not be verified"),
        );
    }
    if out == existing {
        (None, outcome)
    } else {
        (Some(out), outcome)
    }
}

/// The experiment step staged in a [`Draft`]: its outcome and the registry-migration marker state.
pub(crate) struct Stage {
    marker: PathBuf,
    catalog_marker: PathBuf,
    /// Whether the registry migration ran before, or why the marker could not be checked.
    migrated: Result<bool, String>,
    catalog_migrated: Result<bool, String>,
    pins: Staged<ExperimentPins>,
}

impl Stage {
    /// Whether this is the first completed-attempt window for the catalog default and model cleanup.
    pub(crate) fn catalog_first_launch(&self) -> bool {
        self.catalog_migrated
            .as_ref()
            .is_ok_and(|recorded| !*recorded)
    }
}

/// Runs this step's edit over `draft` (the registry migration only while its marker is absent).
pub(crate) fn stage(draft: &mut Draft, vibe_home: &Path) -> Stage {
    let marker = vibe_home.join(REGISTRY_MIGRATION);
    let catalog_marker = vibe_home.join(CATALOG_MIGRATION);
    let migrated = marker
        .try_exists()
        .map_err(|e| format!("{}: {e}", marker.display()));
    let catalog_migrated = catalog_marker
        .try_exists()
        .map_err(|e| format!("{}: {e}", catalog_marker.display()));
    let pins = match (&migrated, &catalog_migrated) {
        (Ok(migrated), Ok(catalog_migrated)) => draft.apply(
            |text, _| {
                let (updated, outcome) = edited(text, !*migrated, !*catalog_migrated);
                if updated.is_none() && outcome.skipped.is_none() {
                    let notes = crate::config_comments::restored(text, None, REGISTRY, &[NOTE]);
                    return (notes, outcome);
                }
                (updated, outcome)
            },
            |why| ExperimentPins::skipped(&why),
        ),
        _ => Staged {
            outcome: ExperimentPins::skipped("a default migration marker could not be checked"),
            changed: false,
        },
    };
    Stage {
        marker,
        catalog_marker,
        migrated,
        catalog_migrated,
        pins,
    }
}

/// The step's outcome after the combined write. Records the registry migration only when the file holds every
/// startup edit (written, or nothing to write) and this step was not skipped: a refused, failed or invalid config
/// must not consume the migration.
///
/// # Errors
/// The marker could not be checked or written, or this step's edit was part of a failed write.
pub(crate) fn finish(stage: Stage, written: &Written) -> Result<ExperimentPins, String> {
    let migrated = stage.migrated?;
    let catalog_migrated = stage.catalog_migrated?;
    let pins = written.settle(stage.pins, |why| ExperimentPins::skipped(&why))?;
    if !migrated && pins.skipped.is_none() && written.landed() {
        std::fs::write(&stage.marker, b"1\n")
            .map_err(|e| format!("{}: {e}", stage.marker.display()))?;
    }
    if !catalog_migrated && pins.skipped.is_none() && written.landed() {
        std::fs::write(&stage.catalog_marker, b"1\n")
            .map_err(|e| format!("{}: {e}", stage.catalog_marker.display()))?;
    }
    Ok(pins)
}

/// Migrates `vibe_home/config.toml` and pins experiments off, through the guarded startup write
/// ([`crate::startup_config`]). A missing file is created.
///
/// # Errors
/// The I/O error text when the file cannot be read or written.
pub fn ensure(vibe_home: &Path) -> Result<ExperimentPins, String> {
    let mut draft = Draft::open(vibe_home)
        .map_err(|e| format!("{}: {e}", vibe_home.join("config.toml").display()))?;
    let stage = stage(&mut draft, vibe_home);
    let written = draft.commit();
    finish(stage, &written)
}

#[cfg(test)]
mod vibe_314_policy_tests {
    use super::with_pins_off;

    #[test]
    fn retired_explicit_defaults_are_normalized_before_launch() {
        for retired in ["ask", "plan", "vw-plan", "smart-approve"] {
            let input = format!(
                "default_agent = 'default'\ndefault_approval_policy = '{retired}' # personal\n"
            );
            let (updated, outcome) = with_pins_off(&input);
            assert!(outcome.skipped.is_none(), "{retired}: {outcome:?}");
            let updated = updated.unwrap();
            let parsed: toml::Table = updated.parse().unwrap();
            assert_eq!(
                parsed["default_approval_policy"].as_str(),
                Some("accept-edits")
            );
            assert!(updated.contains("# personal"), "{updated}");
        }
    }

    #[test]
    fn legacy_access_defaults_become_policies_without_losing_custom_agents() {
        for policy in ["ask", "accept-edits", "smart-approve", "auto-approve"] {
            let input = format!("default_agent = '{policy}'\n");
            let (updated, outcome) = with_pins_off(&input);
            assert!(outcome.skipped.is_none(), "{policy}: {outcome:?}");
            let updated = updated.expect("the old default must migrate");
            let parsed: toml::Table = updated.parse().expect("valid TOML");
            assert_eq!(parsed["default_agent"].as_str(), Some("default"));
            let expected = if policy == "auto-approve" {
                "auto-approve"
            } else {
                "accept-edits"
            };
            assert_eq!(parsed["default_approval_policy"].as_str(), Some(expected));
            assert!(!parsed.contains_key("experimental_enable_local_projects"));
        }

        let (updated, _) = with_pins_off("default_agent = 'my-agent'\n");
        let parsed: toml::Table = updated.unwrap().parse().unwrap();
        assert_eq!(parsed["default_agent"].as_str(), Some("my-agent"));
        assert_eq!(
            parsed["default_approval_policy"].as_str(),
            Some("accept-edits")
        );

        let (updated, _) =
            with_pins_off("default_agent = 'ask'\ndefault_approval_policy = 'smart-approve'\n");
        let parsed: toml::Table = updated.unwrap().parse().unwrap();
        assert_eq!(parsed["default_agent"].as_str(), Some("default"));
        assert_eq!(
            parsed["default_approval_policy"].as_str(),
            Some("accept-edits"),
            "an explicit policy must win over a legacy agent-name alias"
        );

        let (updated, _) = with_pins_off("default_agent = 'plan'\n");
        let parsed: toml::Table = updated.unwrap().parse().unwrap();
        assert_eq!(parsed["default_agent"].as_str(), Some("default"));
        assert_eq!(
            parsed["default_approval_policy"].as_str(),
            Some("accept-edits")
        );
    }

    #[test]
    fn migrating_a_legacy_access_default_preserves_personal_comments() {
        for explicit in [
            "",
            "default_approval_policy = 'smart-approve' # policy choice\n",
        ] {
            let input =
                format!("# personal access choice\ndefault_agent = 'ask' # chosen\n{explicit}");
            let (updated, outcome) = with_pins_off(&input);
            assert!(outcome.skipped.is_none());
            let updated = updated.expect("the legacy access default migrates");
            assert!(updated.contains("# personal access choice"), "{updated}");
            assert!(updated.contains("# chosen"), "{updated}");
            if !explicit.is_empty() {
                assert!(updated.contains("# policy choice"), "{updated}");
            }
            let parsed: toml::Table = updated.parse().unwrap();
            assert_eq!(parsed["default_agent"].as_str(), Some("default"));
            assert_eq!(
                parsed["default_approval_policy"].as_str(),
                Some("accept-edits")
            );
            assert!(with_pins_off(&updated).0.is_none());
        }
    }

    #[test]
    fn removed_vw_plan_agent_becomes_accept_edits_policy() {
        let (updated, outcome) = with_pins_off("default_agent = 'vw-plan'\n");
        assert!(outcome.skipped.is_none());
        let parsed: toml::Table = updated.unwrap().parse().unwrap();
        assert_eq!(parsed["default_agent"].as_str(), Some("default"));
        assert_eq!(
            parsed["default_approval_policy"].as_str(),
            Some("accept-edits")
        );

        let (updated, outcome) =
            with_pins_off("default_agent = 'vw-plan'\ndefault_approval_policy = 'auto-approve'\n");
        assert!(outcome.skipped.is_none());
        let parsed: toml::Table = updated.unwrap().parse().unwrap();
        assert_eq!(parsed["default_agent"].as_str(), Some("default"));
        assert_eq!(
            parsed["default_approval_policy"].as_str(),
            Some("auto-approve")
        );
    }

    #[test]
    fn retired_local_projects_key_is_removed_and_session_api_stays_off() {
        let (updated, outcome) = with_pins_off(
            "experimental_enable_local_projects = true\nexperimental_local_runtime_session_api = true\n",
        );
        assert!(outcome.skipped.is_none());
        let parsed: toml::Table = updated.unwrap().parse().unwrap();
        assert!(!parsed.contains_key("experimental_enable_local_projects"));
        assert_eq!(
            parsed["experimental_local_runtime_session_api"].as_bool(),
            Some(false)
        );
    }
}

#[cfg(test)]
mod vibe_315_catalog_tests {
    use super::edited;

    #[test]
    fn a_saved_stable_catalog_off_choice_survives_a_missing_default_marker() {
        let (updated, outcome) = super::with_pins_off("enable_model_catalog = false\n");
        assert!(outcome.skipped.is_none(), "{outcome:?}");
        let config: toml::Table = updated.unwrap().parse().unwrap();
        assert_eq!(config["enable_model_catalog"].as_bool(), Some(false));
    }

    #[test]
    fn stable_catalog_key_wins_over_a_leftover_314_key() {
        let input = "experimental_enable_model_catalog = true # old\nenable_model_catalog = false # person\nactive_model = 'my-model'\n";
        let (updated, outcome) = edited(input, false, false);
        assert!(outcome.skipped.is_none(), "{outcome:?}");
        let updated = updated.unwrap();
        let config: toml::Table = updated.parse().unwrap();
        assert!(!config.contains_key("experimental_enable_model_catalog"));
        assert_eq!(config["enable_model_catalog"].as_bool(), Some(false));
        assert_eq!(config["active_model"].as_str(), Some("my-model"));
        assert!(updated.contains("# person"));
    }
}
