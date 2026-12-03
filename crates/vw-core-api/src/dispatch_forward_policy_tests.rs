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

/// An empty agent config (`null`) is one request in both access modes: the start sees an empty object, and neither
/// mode gains a right from it. Under Accept edits it gets the explicit Accept edits policy (as before); under a
/// configured Full default it stays empty, exactly like an absent or `{}` config, and names no policy.
#[test]
fn a_null_agent_config_is_an_empty_object_in_both_access_modes() {
    let accept = tempfile::tempdir().unwrap();
    let full = tempfile::tempdir().unwrap();
    std::fs::write(
        full.path().join("config.toml"),
        "default_approval_policy = 'auto-approve'\n",
    )
    .unwrap();

    let mut under_accept = json!({"agentConfig": null});
    explicit_start_policy(accept.path(), &mut under_accept);
    assert_eq!(
        under_accept,
        json!({"agentConfig":{"approvalPolicy":"accept-edits"}})
    );

    let mut under_full = json!({"agentConfig": null});
    explicit_start_policy(full.path(), &mut under_full);
    assert_eq!(
        under_full,
        json!({"agentConfig":{}}),
        "an object, no policy named"
    );
    let mut empty_object = json!({"agentConfig":{}});
    explicit_start_policy(full.path(), &mut empty_object);
    assert_eq!(
        under_full, empty_object,
        "the same request as an empty object"
    );

    // Controls: nothing else changes. A named policy stays as it is in both modes, an absent config stays
    // absent under Full access, and a config that is not an object is left for the gate to refuse.
    for home in [accept.path(), full.path()] {
        let mut named = json!({"agentConfig":{"approvalPolicy":"ask"}});
        explicit_start_policy(home, &mut named);
        assert_eq!(named, json!({"agentConfig":{"approvalPolicy":"ask"}}));
        let mut odd = json!({"agentConfig":"full"});
        explicit_start_policy(home, &mut odd);
        assert_eq!(odd, json!({"agentConfig":"full"}));
    }
    let mut absent = json!({});
    explicit_start_policy(full.path(), &mut absent);
    assert_eq!(absent, json!({}));
}
