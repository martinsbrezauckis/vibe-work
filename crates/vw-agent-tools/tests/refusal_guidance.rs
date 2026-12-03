//! The app skill must not infer that nothing ran merely from a prefix. Explicit starts remain visible, and
//! unknown or post-effect failures direct the agent to check state before retrying.
use serde_json::{Value, json};
use std::collections::BTreeSet;
use vw_agent_tools::{mcp, wire};

const SKILL: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../app/plugin/vw/skills/app/SKILL.md"
);

fn section() -> String {
    let Ok(text) = std::fs::read_to_string(SKILL) else {
        panic!("the app skill is not readable: {SKILL}");
    };
    let Some((_, after)) = text.split_once("## Calls that did not finish") else {
        panic!("the app skill has no section 'Calls that did not finish'");
    };
    after.split("\n## ").next().unwrap_or_default().to_owned()
}

fn set(starts: &[&str]) -> BTreeSet<String> {
    starts.iter().map(|start| (*start).to_owned()).collect()
}

#[test]
fn the_skill_checks_state_instead_of_inferring_nonexecution_from_a_prefix() {
    let skill = section();
    for start in wire::NOT_DONE_STARTS
        .iter()
        .chain(wire::MAY_HAVE_RUN_STARTS.iter())
    {
        assert!(skill.contains(&format!("`{start}`")), "missing {start}");
    }
    assert!(skill.contains("prefix alone is not proof"));
    assert!(skill.contains("check the current state first"));
    assert!(skill.contains("`pending: true` may still run"));
    assert!(skill.contains("`Error:`"));
    assert!(
        set(&wire::NOT_DONE_STARTS).is_disjoint(&set(&wire::MAY_HAVE_RUN_STARTS)),
        "a start belongs to exactly one group"
    );
}

#[test]
fn the_adapter_leaves_a_text_with_a_listed_start_as_it_is_and_prefixes_any_other() {
    for start in wire::NOT_DONE_STARTS
        .iter()
        .chain(wire::MAY_HAVE_RUN_STARTS.iter())
    {
        let reason = format!("{start} the reason.");
        assert_eq!(text_of(Err(reason.clone())), reason, "{start}");
    }
    assert_eq!(
        text_of(Err("Not renamed: the title looks like a secret.".into())),
        "Error: Not renamed: the title looks like a secret."
    );
}

fn text_of(outcome: Result<Value, String>) -> String {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"session_status","arguments":{}}});
    let mut output = Vec::new();
    let Ok(()) = mcp::serve(
        std::io::Cursor::new(format!("{request}\n")),
        &mut output,
        move |_: &str, _: Value| outcome.clone(),
    ) else {
        panic!("fixture MCP server could not write its reply");
    };
    let Ok(reply) = serde_json::from_slice::<Value>(&output) else {
        panic!("fixture MCP reply is not JSON");
    };
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}
