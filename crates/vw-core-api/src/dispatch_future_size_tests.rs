//! Keeps command futures small enough to leave room on default worker stacks (2 MiB: Tokio workers and the
//! test harness's threads). A debug poll frame holds every arm's child-future temporaries, so one large
//! leaf future that many handlers await inline multiplies into frames of hundreds of KiB.
//! Depends on the offline core fixture; called by the dispatch unit-test module.

use super::*;

const COMMAND_FUTURE_BUDGET: usize = 3 * 1024;
/// The shared forwarding leaf: its sequence of authority checks stays behind a box.
const FORWARD_FUTURE_BUDGET: usize = 1024;
/// The MCP key request path below the dispatcher (window `addKeyServer`, the Tools view refresh).
const MCP_KEY_PATH_BUDGET: usize = 6 * 1024;
/// The dispatcher's routing futures, which hold the largest state of all their commands.
const ROUTING_FUTURE_BUDGET: usize = 16 * 1024;

#[tokio::test]
async fn mcp_key_command_futures_fit_the_worker_stack_budget() {
    let core = crate::offline_core::start("mcp-key-future-size").await;
    let sizes = mcp_key_future_sizes(&core);
    core.shutdown().await;
    let oversized: Vec<_> = sizes
        .iter()
        .filter(|(_, bytes, budget)| bytes > budget)
        .collect();
    assert!(
        oversized.is_empty(),
        "MCP key path futures over budget (name, bytes, budget): {oversized:?}"
    );
}

/// Measured without polling: a future's size is its type's, whichever request it carries. Kept out of
/// the async test so the constructions do not sit in the test's own state.
fn mcp_key_future_sizes(core: &Core) -> Vec<(&'static str, usize, usize)> {
    let mut sizes = Vec::new();
    macro_rules! measure {
        ($name:literal, $budget:expr, $future:expr) => {{
            let future = $future;
            let bytes = std::mem::size_of_val(&future);
            println!(
                "MCP key path future: {}={bytes} (budget {})",
                $name, $budget
            );
            sizes.push(($name, bytes, $budget));
            drop(future);
        }};
    }
    let request = || crate::connectors_view::ConnectorsRequest::AddKeyServer {
        url: "https://mcp.example.test/a".to_owned(),
        name: Some("gh".to_owned()),
        secret_id: Some("secret".to_owned()),
        new_secret: None,
        header: None,
    };
    let command = || Command::Connectors { request: request() };
    measure!(
        "execute",
        COMMAND_FUTURE_BUDGET,
        core.execute(Origin::Ui, command())
    );
    measure!(
        "dispatch",
        MCP_KEY_PATH_BUDGET,
        core.dispatch(Origin::Ui, command(), None)
    );
    measure!(
        "local",
        ROUTING_FUTURE_BUDGET,
        core.local(Origin::Ui, command())
    );
    measure!(
        "feature",
        ROUTING_FUTURE_BUDGET,
        core.feature(Origin::Ui, command())
    );
    measure!(
        "connectors",
        MCP_KEY_PATH_BUDGET,
        core.connectors(Origin::Ui, request())
    );
    measure!(
        "connectors_view",
        MCP_KEY_PATH_BUDGET,
        core.connectors_view(Origin::Ui, None)
    );
    measure!(
        "mcp_keys::add",
        MCP_KEY_PATH_BUDGET,
        crate::mcp_keys::add(
            &core.shared,
            Origin::Ui,
            crate::mcp_keys::AddKeyServer {
                url: String::new(),
                name: None,
                secret_id: None,
                new_secret: None,
                header: None,
            }
        )
    );
    measure!(
        "forward",
        FORWARD_FUTURE_BUDGET,
        core.forward(Origin::Ui, "mcp_catalog/read", Value::Null, None)
    );
    sizes
}

#[tokio::test]
async fn command_futures_fit_the_worker_stack_budget() {
    let core = crate::offline_core::start_with("command-future-size", |_, _| {}).await;
    let command = Command::ReadStatus {};
    let execute = core.execute(Origin::Ui, command.clone());
    let execute_once = core.execute_once(Origin::Ui, command, None);
    let execute_bytes = std::mem::size_of_val(&execute);
    let execute_once_bytes = std::mem::size_of_val(&execute_once);
    println!(
        "Core command future sizes: execute={execute_bytes}, execute_once={execute_once_bytes}"
    );
    drop(execute);
    drop(execute_once);
    core.shutdown().await;
    assert!(
        execute_bytes <= COMMAND_FUTURE_BUDGET,
        "Core::execute future is {execute_bytes} bytes; budget is {COMMAND_FUTURE_BUDGET}"
    );
    assert!(
        execute_once_bytes <= COMMAND_FUTURE_BUDGET,
        "Core::execute_once future is {execute_once_bytes} bytes; budget is {COMMAND_FUTURE_BUDGET}"
    );
}
