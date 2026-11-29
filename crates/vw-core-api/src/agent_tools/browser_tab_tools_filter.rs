//! Preserve app-generated built-in tab identifiers through the agent's page-secret filter.
//! Called only for an authenticated `inspect_tabs` request, after the stored-secret scrub.
use serde_json::Value;

fn tab_id(value: &Value) -> bool {
    value
        .as_str()
        .and_then(|s| s.strip_prefix("web-page-"))
        .is_some_and(|suffix| {
            suffix.len() == 22
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

fn hold(value: &mut Value, path: String, saved: &mut Vec<(String, Value)>) {
    if tab_id(value) {
        saved.push((path, value.take()));
    }
}

fn shield(value: &mut Value, prefix: &str, saved: &mut Vec<(String, Value)>) {
    if value["action"] == "inspect_tabs" {
        if let Some(rows) = value["results"].as_array_mut() {
            for (i, row) in rows.iter_mut().enumerate() {
                if let Some(tab) = row.get_mut("tab") {
                    hold(tab, format!("{prefix}/results/{i}/tab"), saved);
                }
                if let Some(id) = row.pointer_mut("/details/id") {
                    hold(id, format!("{prefix}/results/{i}/details/id"), saved);
                }
            }
        }
        if let Some(rows) = value
            .pointer_mut("/untrustedPageContent/tabs")
            .and_then(Value::as_array_mut)
        {
            for (i, row) in rows.iter_mut().enumerate() {
                if let Some(tab) = row.get_mut("tab") {
                    hold(
                        tab,
                        format!("{prefix}/untrustedPageContent/tabs/{i}/tab"),
                        saved,
                    );
                }
            }
        }
    }
    if let Some(steps) = value["steps"].as_array_mut() {
        for (i, step) in steps.iter_mut().enumerate() {
            if let Some(result) = step.get_mut("result") {
                shield(result, &format!("{prefix}/steps/{i}/result"), saved);
            }
        }
    }
}

pub(super) fn filter(value: &mut Value) {
    let mut saved = Vec::new();
    shield(value, "", &mut saved);
    vw_browser::filter_agent_output(value);
    for (path, id) in saved {
        if let Some(slot) = value.pointer_mut(&path) {
            *slot = id;
        }
    }
}
