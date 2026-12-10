//! The launcher's post-tool note guard (`vibe_post_tool_note.py`) carries the sentence of the allowed-note hook into a
//! native tool's structured result under the field the app's own tools use. The Python file cannot import the Rust
//! constants, so this test keeps the copies equal.

const GUARD: &str = include_str!("../src/vibe_post_tool_note.py");
const APPROVAL_NOTICE: &str = include_str!("../../vw-core-api/src/approval_notice.rs");
const RESERVED: &str = include_str!("../src/vibe_reserved_server.py");

#[test]
fn the_guard_carries_the_hooks_own_sentence() {
    let line = format!("ALLOWED_NOTE = \"{}\"", vw_agent_tools::hook::ALLOWED_NOTE);
    assert!(
        GUARD.lines().any(|candidate| candidate == line),
        "vibe_post_tool_note.py must hold the allowed-note hook's sentence: {line}"
    );
}

#[test]
fn the_guard_uses_the_field_the_app_tools_use() {
    assert!(
        GUARD
            .lines()
            .any(|candidate| candidate == "APPROVAL_FIELD = \"userApproval\"")
    );
    assert!(
        APPROVAL_NOTICE.contains("\"userApproval\".into()"),
        "vw-core-api approval_notice::result no longer names the field the guard copies"
    );
}

#[test]
fn the_guard_keeps_a_tools_own_field_under_a_name_that_is_not_the_platforms() {
    assert!(
        GUARD
            .lines()
            .any(|candidate| candidate == "TOOL_FIELD = \"toolUserApproval\"")
    );
    assert!(
        GUARD
            .lines()
            .any(|candidate| candidate == "OWN_TOOL_GROUP = \"mcp_vw\""),
        "the group of Vibe Work's own MCP server"
    );
    // The group name is the server name Vibe prefixes with `mcp_`.
    assert_eq!(
        format!("mcp_{}", vw_agent_tools::wire::SERVER_NAME),
        "mcp_vw"
    );
}

#[test]
fn the_adapter_embeds_the_guard_before_the_file_that_installs_it() {
    let at = vw_supervisor::CHILD_STOP_ADAPTER
        .find("def install_post_tool_note_guard()")
        .expect("the adapter embeds the post-tool note guard");
    let install = vw_supervisor::CHILD_STOP_ADAPTER
        .find("    install_post_tool_note_guard()")
        .expect("install() calls the guard");
    assert!(at < install);
}

#[test]
fn the_reserved_server_name_is_the_one_the_app_injects_its_server_under() {
    assert!(
        RESERVED.lines().any(|candidate| candidate
            == format!(
                "RESERVED_SERVER_NAME = \"{}\"",
                vw_agent_tools::wire::SERVER_NAME
            )),
        "vibe_reserved_server.py must reserve the name the app's own server is injected under"
    );
    // The approval-note guard trusts the group Vibe derives from that name.
    assert_eq!(
        format!("mcp_{}", vw_agent_tools::wire::SERVER_NAME),
        "mcp_vw"
    );
}
