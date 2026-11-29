//! Projects saved-model notices while the Mistral catalog is unavailable and
//! the retired app seed's stale missing-pin warning after its bound choice runs.
//! Called by settled runtime publications and raw events; never changes Vibe's config, pins or other warnings.
use super::records::Record;
use crate::core::Shared;
use crate::model_check::{OWN_ALIAS, catalog_large_4};
use serde_json::{Value, json};

pub(super) fn project(shared: &Shared, id: &str, runtime: &mut Value) {
    let Some(root) = runtime.as_object_mut() else {
        return;
    };
    root.remove("modelChoiceUnconfirmed");
    if let Some((alias, effort, label)) = unconfirmed(shared, id, runtime) {
        let mut choice = json!({"alias":alias,"provider":"mistral"});
        if !effort.is_empty() {
            choice["effort"] = json!(effort);
        }
        if !label.is_empty() {
            choice["displayName"] = json!(label);
        }
        runtime["modelChoiceUnconfirmed"] = choice;
        if let Some(warnings) = runtime
            .pointer_mut("/config/validationWarnings")
            .and_then(Value::as_array_mut)
        {
            warnings.retain(|warning| {
                !warning
                    .as_str()
                    .is_some_and(|text| unavailable_warning(text, &alias))
            });
        }
    }
    if !runtime
        .pointer("/config/validationWarnings")
        .and_then(Value::as_array)
        .is_some_and(|warnings| {
            warnings
                .iter()
                .any(|warning| warning.as_str().is_some_and(stale_seed_warning))
        })
    {
        return;
    }
    let record = shared.model_choices.records.get(id);
    if super::settled::key_usable(shared)
        && !record
            .expected()
            .is_some_and(|choice| shared.model_choices.cold_replay_matches(id, &choice))
    {
        // Raw events are marked pending by settled::pending_runtime while restoring. A certified
        // final publication can already be checked before the resume guard releases its channel.
        clear_resolved(&record, runtime);
    }
}

/// An absent account row cannot retire the saved chat choice or the new-chat default.
/// Prefer the saved label or a reported model row; the known Medium alias has the
/// release's Medium 3.5 label for a new chat without a saved choice record yet.
fn unconfirmed(shared: &Shared, id: &str, runtime: &Value) -> Option<(String, String, String)> {
    if !crate::model_check::account_models_unavailable(shared, &runtime["config"]) {
        return None;
    }
    let record = shared.model_choices.records.get(id);
    let choice = record.expected();
    let (alias, effort, saved_label) = if let Some(choice) = choice {
        if record.fallback.is_some()
            || choice.provider != "mistral"
            || choice.provider_key.is_empty()
            || choice.name != choice.alias
            || !catalog_medium(shared, &choice.alias)
            || super::restore::offered(runtime, &choice)
        {
            return None;
        }
        (choice.alias, choice.effort, choice.display_name)
    } else {
        if runtime["config"]["activeModelPinned"] != false {
            return None;
        }
        let alias = crate::default_model::saved_alias(shared)?;
        if !catalog_medium(shared, &alias) {
            return None;
        }
        (alias, String::new(), String::new())
    };
    // A project row can reuse the saved catalog alias for another backend.
    if runtime["config"]["models"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row["alias"] == alias))
    {
        return None;
    }
    let label = if saved_label.is_empty() {
        runtime["config"]["models"]
            .as_array()
            .and_then(|models| models.iter().find(|model| model["alias"] == alias))
            .and_then(|model| model["displayName"].as_str())
            .filter(|name| !name.is_empty())
            .map_or_else(|| "Mistral Medium 3.5".to_owned(), str::to_owned)
    } else {
        saved_label
    };
    Some((alias, effort, label))
}

/// The known Mistral catalog choice in this installed finding. A person-owned row
/// under the same alias must keep its own fallback warning.
fn catalog_medium(shared: &Shared, alias: &str) -> bool {
    if alias != "mistral-medium-latest" {
        return false;
    }
    let path = shared.instructions.own_home.join("config.toml");
    let Some(config) = crate::default_model::read(&path)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
    else {
        return false;
    };
    !config
        .get("models")
        .and_then(toml::Value::as_array)
        .is_some_and(|models| {
            models.iter().any(|model| {
                ["alias", "name"]
                    .into_iter()
                    .any(|field| model.get(field).and_then(toml::Value::as_str) == Some(alias))
            })
        })
}

fn unavailable_warning(warning: &str, alias: &str) -> bool {
    warning
        .strip_prefix(&format!("Model '{alias}' is not available — running '"))
        .and_then(|text| text.strip_suffix("'. Pick another model to stop this notice."))
        .is_some_and(|fallback| !fallback.is_empty())
}

fn clear_resolved(record: &Record, runtime: &mut Value) {
    if record.fallback.is_some() || runtime["modelChoiceRestore"] == "pending" {
        return;
    }
    let Some(choice) = record.expected() else {
        return;
    };
    let Some(seed) = record
        .retired_seed
        .as_ref()
        .filter(|seed| !seed.provider_key.is_empty())
    else {
        return;
    };
    if super::retired::resolve(runtime, seed).is_none_or(|resolved| !resolved.same_model(&choice)) {
        return;
    }
    // The saved route was verified by restore or an accepted pick. An alias alone, a legacy record,
    // or a different backend cannot prove that this is the retired app seed's catalog replacement.
    if choice.provider != "mistral" || choice.provider_key.is_empty() || choice.name.is_empty() {
        return;
    }
    let config = &runtime["config"];
    let Some(models) = config["models"].as_array() else {
        return;
    };
    if models.iter().any(|row| row["alias"] == OWN_ALIAS) {
        return;
    }
    let Some(row) = catalog_large_4(config) else {
        return;
    };
    let active = &config["activeModel"];
    if row["alias"] != choice.alias
        || row["name"] != choice.name
        || active["alias"] != choice.alias
        || active["name"] != choice.name
        || active["thinking"] != choice.effort
        || active["source"] != "catalog"
        || row
            .get("provider")
            .is_some_and(|provider| provider != "mistral")
        || active
            .get("provider")
            .is_some_and(|provider| provider != "mistral")
    {
        return;
    }
    if let Some(warnings) = runtime
        .pointer_mut("/config/validationWarnings")
        .and_then(Value::as_array_mut)
    {
        warnings.retain(|warning| !warning.as_str().is_some_and(stale_seed_warning));
    }
}

fn stale_seed_warning(warning: &str) -> bool {
    warning
        .strip_prefix("Model 'large-4' is not available — running '")
        .and_then(|rest| rest.strip_suffix("'. Pick another model to stop this notice."))
        .is_some_and(|label| !label.is_empty() && !label.chars().any(char::is_control))
}

#[cfg(test)]
mod tests {
    use super::super::Choice;
    use super::*;
    use serde_json::json;

    const STALE: &str = "Model 'large-4' is not available — running 'Mistral Large 4'. Pick another model to stop this notice.";

    fn record() -> Record {
        Record {
            remembered: Some(Choice {
                alias: "mistral-large-4-0".into(),
                name: "mistral-large-4-0".into(),
                display_name: "Mistral Large 4".into(),
                provider: "mistral".into(),
                provider_key: "bound-route".into(),
                effort: "medium".into(),
            }),
            ..Record::default()
        }
    }

    fn runtime() -> Value {
        let row = json!({"alias":"mistral-large-4-0","name":"mistral-large-4-0",
            "displayName":"Mistral Large 4","source":"catalog","thinking":"medium"});
        json!({"modelChoiceRestore":"checked","config":{"activeModel":row,"models":[row],
            "validationWarnings":[STALE,"Keep this config warning",null]}})
    }

    fn migrated_record() -> Record {
        let mut saved = record();
        let mut seed = saved.remembered.clone().unwrap();
        seed.alias = "large-4".into();
        seed.name = "mistral-large-4".into();
        saved.retired_seed = Some(seed);
        saved
    }

    #[test]
    fn only_the_resolved_seed_warning_leaves_a_bound_catalog_choice() {
        let mut view = runtime();
        clear_resolved(&migrated_record(), &mut view);
        assert_eq!(
            view["config"]["validationWarnings"],
            json!(["Keep this config warning", null])
        );
        println!("RESOLVED_SEED_WARNING removed; unrelated and malformed warnings retained");
        clear_resolved(&migrated_record(), &mut view);
        assert_eq!(
            view["config"]["validationWarnings"],
            json!(["Keep this config warning", null])
        );
    }

    #[test]
    fn a_direct_catalog_pick_keeps_a_separate_personal_alias_warning() {
        let mut view = runtime();
        let before = view.clone();
        clear_resolved(&record(), &mut view);
        assert_eq!(
            view, before,
            "a direct catalog pick does not prove app-seed retirement"
        );
    }

    #[test]
    fn unresolved_and_unrelated_warnings_are_preserved() {
        for case in 0..34 {
            let mut saved = migrated_record();
            let mut view = runtime();
            match case {
                0 => saved = Record::default(),
                1 => saved.fallback = saved.remembered.clone(),
                2 => saved.remembered.as_mut().unwrap().provider.clear(),
                3 => saved.remembered.as_mut().unwrap().provider = "private".into(),
                4 => saved.remembered.as_mut().unwrap().provider_key.clear(),
                5 => saved.remembered.as_mut().unwrap().name = "private-model".into(),
                6 => view["config"]["activeModel"]["alias"] = json!("medium"),
                7 => view["config"]["activeModel"]["name"] = json!("private-model"),
                8 => view["config"]["activeModel"]["thinking"] = json!("high"),
                9 => view["config"]["models"][0]["source"] = json!("local"),
                10 => {
                    let second = view["config"]["models"][0].clone();
                    view["config"]["models"]
                        .as_array_mut()
                        .unwrap()
                        .push(second);
                }
                11 => view["config"]["models"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"alias":"large-4"})),
                12 => view["config"]["models"] = json!([]),
                13 => view["config"]["models"] = json!(null),
                14 => {
                    view["config"]
                        .as_object_mut()
                        .unwrap()
                        .remove("activeModel");
                }
                15 => view["modelChoiceRestore"] = json!("pending"),
                16 => view = json!({}),
                17 => view = json!(null),
                18 => {
                    view["config"]["validationWarnings"] = json!([
                        "Model 'large-4' is not available: provider 'private' is not configured — running 'Mistral Large 4'. Pick another model to stop this notice."
                    ]);
                }
                19 => {
                    view["config"]["validationWarnings"] = json!([
                        "Model 'other' is not available — running 'Mistral Large 4'. Pick another model to stop this notice.",
                        "Settings for model 'large-4' are ignored: no such model is available."
                    ]);
                }
                20 => view["config"]["models"][0]["provider"] = json!("private"),
                21 => view["config"]["activeModel"]["provider"] = json!("private"),
                22 => {
                    view["config"]["validationWarnings"] = json!([
                        "Model 'large-4' is not available — running ''. Pick another model to stop this notice."
                    ]);
                }
                23 => {
                    view["config"]["validationWarnings"] = json!([
                        "Model 'large-4' is not available — running 'broken\nlabel'. Pick another model to stop this notice."
                    ]);
                }
                24 => view["config"]["validationWarnings"] = json!(null),
                25 => view["config"]["activeModel"]["source"] = json!("local"),
                26 => {
                    view["config"]
                        .as_object_mut()
                        .unwrap()
                        .remove("validationWarnings");
                }
                27 => saved.retired_seed = None,
                28 => saved.retired_seed.as_mut().unwrap().alias = "personal-alias".into(),
                29 => saved.retired_seed.as_mut().unwrap().name = "person-owned-large-model".into(),
                30 => saved.retired_seed.as_mut().unwrap().provider = "private".into(),
                31 => saved.retired_seed.as_mut().unwrap().provider_key.clear(),
                32 => saved.retired_seed.as_mut().unwrap().provider_key = "different-route".into(),
                33 => {
                    saved.pending = Some(Choice {
                        alias: "another-pick".into(),
                        ..saved.remembered.clone().unwrap()
                    });
                }
                _ => unreachable!(),
            }
            let before = view.clone();
            clear_resolved(&saved, &mut view);
            assert_eq!(view, before, "warning guard case {case}");
            println!("RETIRED_WARNING_GUARD case={case} preserved");
        }
    }

    #[test]
    fn seed_provenance_survives_restart_and_copy_without_attaching_to_other_picks() {
        let dir = tempfile::tempdir().unwrap();
        let records = super::super::records::Records::load(Some(dir.path()));
        let migrated = migrated_record();
        records
            .update("migrated", |record| *record = migrated.clone())
            .unwrap();
        records.update("direct", |saved| *saved = record()).unwrap();
        records.copy("migrated", "copy").unwrap();
        drop(records);
        let records = super::super::records::Records::load(Some(dir.path()));
        for id in ["migrated", "copy"] {
            let mut view = runtime();
            clear_resolved(&records.get(id), &mut view);
            assert_eq!(
                view["config"]["validationWarnings"],
                json!(["Keep this config warning", null])
            );
        }
        let direct = records.get("direct");
        assert!(direct.retired_seed.is_none());
        assert!(direct.awaiting_pin().is_none());
        assert!(records.get("migrated").awaiting_pin().is_some());
        let mut view = runtime();
        let before = view.clone();
        clear_resolved(&direct, &mut view);
        assert_eq!(view, before);
        let mut saved = records.get("migrated");
        let mut same = saved.expected().unwrap();
        same.effort = "high".into();
        saved.accepted(same);
        assert!(saved.retired_seed == migrated.retired_seed);
        let mut other = saved.expected().unwrap();
        other.alias = "another-model".into();
        saved.accepted(other);
        assert!(saved.retired_seed.is_none());
        let mut fallback = migrated_record();
        fallback.replaced(fallback.expected().unwrap());
        assert!(fallback.retired_seed.is_none());
        println!(
            "RETIRED_SEED_PROVENANCE restart/copy/same-model preserved; direct/other-model/fallback isolated"
        );
    }
}
