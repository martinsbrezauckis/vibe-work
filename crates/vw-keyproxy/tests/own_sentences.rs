//! The relay's own refusals say what happened and what to do, in the sentences the window shows for the
//! same kinds. The refusals happen before anything is forwarded, so no upstream is contacted.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use std::sync::Arc;
use vw_keyproxy::{
    KeyCell, KeyNeed, KeyState, McpFuture, McpRefusal, McpResolver, ProxyConfig, ProxyHandle,
    TokenSlot,
};

struct NoBinding;
impl McpResolver for NoBinding {
    fn resolve<'a>(&'a self, _id: &'a str) -> McpFuture<'a> {
        Box::pin(async { Err(McpRefusal::Unknown) })
    }
}

async fn started() -> (ProxyHandle, String) {
    let tokens = Arc::new(TokenSlot::default());
    let token = tokens.rotate().unwrap().to_string();
    let proxy = ProxyHandle::start(
        ProxyConfig::default(),
        tokens,
        KeyCell::new(KeyState::Missing(KeyNeed::Unlock)),
    )
    .await
    .unwrap();
    (proxy, token)
}

async fn refusal(request: reqwest::RequestBuilder, status: u16) -> (String, String) {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), status);
    let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    (
        body["error"]["type"].as_str().unwrap().to_owned(),
        body["error"]["message"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn the_model_proxy_refusals_name_what_is_kept_and_the_next_step() {
    let (proxy, token) = started().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = proxy.base_url();
    let (kind, message) = refusal(
        client
            .post(format!("{base}/v1/chat/completions"))
            .body("{}"),
        401,
    )
    .await;
    assert_eq!(kind, "vibe_work_proxy_token");
    assert_eq!(
        message,
        "Vibe Work refused this request before sending it to Mistral. Your saved messages are kept. Try again. If it keeps happening, restart Vibe Work."
    );
    let (kind, message) = refusal(
        client
            .get(format!("{base}/v1/not-a-route"))
            .bearer_auth(&token),
        403,
    )
    .await;
    assert_eq!(kind, "vibe_work_proxy_path");
    assert_eq!(
        message,
        "Vibe Work could not send this request to Mistral. Your saved messages are kept. Try a different request, or update Vibe Work."
    );
    proxy.shutdown().await;
}

#[tokio::test]
async fn the_mcp_forwarder_refuses_a_missing_token_and_an_unknown_address_in_the_agent_form() {
    let (proxy, token) = started().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = proxy.base_url();
    // A kind of its own: the window's line for the model proxy's token refusal says "to Mistral".
    let (kind, message) = refusal(client.get(format!("{base}/vw-mcp/valid")), 401).await;
    assert_eq!(kind, "vibe_work_mcp_token");
    assert_eq!(
        message,
        "Vibe Work refused this MCP request before sending it. Try the request again. If it keeps happening, ask the user to restart Vibe Work."
    );
    let (kind, message) = refusal(
        client
            .get(format!("{base}/vw-mcp/valid/"))
            .bearer_auth(&token),
        404,
    )
    .await;
    assert_eq!(kind, "vibe_work_mcp_unknown");
    assert_eq!(
        message,
        "This MCP address is not valid, so Vibe Work did not send the request. Ask the user to check the server in Tools."
    );
    proxy.shutdown().await;
}

#[tokio::test]
async fn an_unbound_mcp_address_asks_the_user_to_check_the_server() {
    let tokens = Arc::new(TokenSlot::default());
    let token = tokens.rotate().unwrap().to_string();
    let config = ProxyConfig::default();
    *config.mcp.write().unwrap() = Some(Arc::new(NoBinding));
    let proxy = ProxyHandle::start(
        config,
        tokens,
        KeyCell::new(KeyState::Missing(KeyNeed::Unlock)),
    )
    .await
    .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let (kind, message) = refusal(
        client
            .get(format!("{}/vw-mcp/unknown", proxy.base_url()))
            .bearer_auth(&token),
        404,
    )
    .await;
    assert_eq!(kind, "vibe_work_mcp_unknown");
    assert_eq!(
        message,
        "Vibe Work does not know this MCP server, so it did not send the request. Ask the user to check the server in Tools."
    );
    proxy.shutdown().await;
}

#[tokio::test]
async fn an_mcp_request_with_a_query_is_refused_with_the_agent_form() {
    let (proxy, token) = started().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let (kind, message) = refusal(
        client
            .get(format!("{}/vw-mcp/valid?x=1", proxy.base_url()))
            .bearer_auth(&token),
        400,
    )
    .await;
    assert_eq!(kind, "vibe_work_mcp_query");
    assert_eq!(
        message,
        "This MCP request used an address with extra text, so Vibe Work did not send it. Try the request again. If it keeps happening, ask the user to add the server again in Tools."
    );
    proxy.shutdown().await;
}
