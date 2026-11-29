//! New-chat default access policy after dispatcher admission on the merged integration source.
use serde_json::json;

use super::explicit_start_policy;

#[test]
fn absent_default_injects_accept_edits_without_overriding_an_explicit_mode() {
    let home = tempfile::tempdir().unwrap();
    let mut implicit = json!({});
    explicit_start_policy(home.path(), &mut implicit);
    assert_eq!(implicit["agentConfig"]["approvalPolicy"], "accept-edits");

    let mut full = json!({"agentConfig":{"approvalPolicy":"auto-approve"}});
    explicit_start_policy(home.path(), &mut full);
    assert_eq!(full["agentConfig"]["approvalPolicy"], "auto-approve");
}

#[test]
fn configured_full_access_keeps_vibe_startup_policy_unmodified() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        "default_approval_policy = 'auto-approve'\n",
    )
    .unwrap();
    let mut implicit = json!({});
    explicit_start_policy(home.path(), &mut implicit);
    assert_eq!(implicit, json!({}));
}
