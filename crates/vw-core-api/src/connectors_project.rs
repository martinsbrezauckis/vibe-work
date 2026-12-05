//! Turns Vibe's connector and MCP replies into the views of `connectors_view`.
//!
//! Depends on: `serde_json`, `connectors_view`, `connectors_config::public_address`. Called by:
//! `connectors`.
//! Response shapes from Vibe's `app_server/protocol.py`:
//! - `connector_catalog/read` -> `{catalog: {disposition, catalogRevision, connectors: [{alias, displayName,
//!   readiness, authAction, tools: [{name, description}], diagnostic}]}, selections: [{alias, disabled,
//!   disabledTools, state}], session: {sources: [{alias, displayName, status, tools: [{name, description,
//!   enabled}], error}]} | null, manageUrl}`;
//! - `mcp_catalog/read` -> `{mcp: {sources: [{name, displayName, kind: server|connector, transport, status,
//!   tools: [{name, description, enabled}], error, pluginName}], ...}}`.
//!
//! Invariant: unknown or missing fields give empty values, never a failure (a newer Vibe may add fields); an
//! address is reduced to scheme + host + port + path.

use serde_json::Value;

use crate::connectors_config::public_address;
use crate::connectors_view::{CatalogLoad, ConnectorView, ServerView, ToolView};

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn tools(value: &Value) -> Vec<ToolView> {
    list(value, "tools")
        .iter()
        .filter_map(|tool| {
            Some(ToolView {
                name: text(tool, "name")?,
                description: text(tool, "description").filter(|d| !d.is_empty()),
                enabled: tool.get("enabled").and_then(Value::as_bool),
            })
        })
        .collect()
}

/// Mistral's console, where a connector's account link is managed.
const CONSOLE: &str = "https://console.mistral.ai";

/// The "manage connectors" link Vibe built, made openable in a browser, or `None`.
///
/// Vibe builds it from `console_base_url` (`connector_catalog.py:1527-1559`), which Vibe Work points at its
/// own key proxy (`http://127.0.0.1:<port>/console`): taken as is, the browser would open the
/// proxy, which refuses it. A loopback address whose path starts with
/// `/console/` is mapped back to the console; an `https://console.mistral.ai` link is kept; anything
/// else is dropped (the page then says where to go instead of offering a link).
pub(crate) fn manage_link(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    let tail = |path: &str| {
        let query = url.query().map(|q| format!("?{q}")).unwrap_or_default();
        format!("{CONSOLE}{path}{query}")
    };
    if loopback && url.scheme() == "http" {
        return url
            .path()
            .strip_prefix("/console")
            .filter(|p| p.starts_with('/'))
            .map(tail);
    }
    if url.scheme() == "https" && url.host_str() == Some("console.mistral.ai") {
        return Some(url.as_str().to_owned());
    }
    None
}

/// The catalog's freshness from Vibe's `disposition`.
pub(crate) fn catalog_load(read: &Value) -> CatalogLoad {
    match read.pointer("/catalog/disposition").and_then(Value::as_str) {
        Some("memory") => CatalogLoad::Fresh,
        Some("fresh_cache") => CatalogLoad::Cached,
        _ => CatalogLoad::NotLoaded,
    }
}

/// The connectors of a `connector_catalog/read` result, with the off flags of its selections.
pub(crate) fn connectors(read: &Value) -> Vec<ConnectorView> {
    let off = |alias: &str| {
        list(read, "selections").iter().any(|s| {
            s.get("alias").and_then(Value::as_str) == Some(alias)
                && s.get("disabled").and_then(Value::as_bool) == Some(true)
        })
    };
    let Some(catalog) = read.get("catalog") else {
        return Vec::new();
    };
    list(catalog, "connectors")
        .iter()
        .filter_map(|entry| {
            let alias = text(entry, "alias")?;
            Some(ConnectorView {
                display_name: text(entry, "displayName").unwrap_or_else(|| alias.clone()),
                readiness: text(entry, "readiness").unwrap_or_else(|| "unavailable".to_owned()),
                auth_action: text(entry, "authAction").unwrap_or_else(|| "unknown".to_owned()),
                off: off(&alias),
                tools: tools(entry),
                diagnostic: text(entry, "diagnostic").filter(|d| !d.is_empty()),
                session_status: None,
                alias,
            })
        })
        .collect()
}

/// Folds a session's view of the connectors (`session.sources` of a session-targeted read) into
/// `connectors`: status, and the session's tool list when it knows more tools.
pub(crate) fn merge_session_connectors(connectors: &mut [ConnectorView], read: &Value) {
    let Some(session) = read.get("session") else {
        return;
    };
    for source in list(session, "sources") {
        let Some(alias) = source.get("alias").and_then(Value::as_str) else {
            continue;
        };
        if let Some(connector) = connectors.iter_mut().find(|c| c.alias == alias) {
            connector.session_status = text(source, "status");
            let live = tools(source);
            if live.len() >= connector.tools.len() {
                connector.tools = live;
            }
            if connector.diagnostic.is_none() {
                connector.diagnostic = text(source, "error").filter(|e| !e.is_empty());
            }
        }
    }
}

/// Folds a session's `mcp_catalog/read` into `servers` (the configured ones): status, tools and errors
/// for known names; servers only the session knows (plugins, trusted project configs) are appended.
pub(crate) fn merge_session_servers(servers: &mut Vec<ServerView>, read: &Value) {
    let Some(mcp) = read.get("mcp") else {
        return;
    };
    for source in list(mcp, "sources") {
        if source.get("kind").and_then(Value::as_str) == Some("connector") {
            continue;
        }
        let Some(name) = text(source, "name") else {
            continue;
        };
        let status = text(source, "status");
        // Vibe 3.x reports a failed connection in `mcp.discoveryErrors` (keyed by name); an older read puts it on
        // the source.
        let raw_error = text(source, "error")
            .filter(|e| !e.is_empty())
            .or_else(|| text(&mcp["discoveryErrors"], &name));
        let plugin = text(source, "pluginName");
        if let Some(server) = servers.iter_mut().find(|s| s.name == name) {
            let (error, kind) = crate::connectors_errors::for_server(
                raw_error.as_deref(),
                status.as_deref(),
                &server.sign_in,
            );
            server.status = status;
            server.tools = tools(source);
            server.error = error;
            server.error_kind = kind.map(str::to_owned);
            server.plugin = plugin;
            if let Some(display) = text(source, "displayName").filter(|d| !d.is_empty()) {
                server.display_name = display;
            }
            continue;
        }
        servers.push(ServerView {
            display_name: text(source, "displayName")
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| name.clone()),
            transport: text(source, "transport").unwrap_or_else(|| "unknown".to_owned()),
            address: text(source, "url").and_then(|u| public_address(&u)),
            sign_in: "unknown".to_owned(),
            off: false,
            status,
            tools: tools(source),
            error: raw_error.filter(|e| e != crate::connectors_errors::NOT_ACTIVE),
            error_kind: None,
            plugin,
            source: None,
            configured: false,
            key: None,
            command_config: None,
            name,
        });
    }
}

/// Attaches the pinned plugin's origin, never inferring it from a server or plugin name.
pub(crate) fn merge_plugin_sources(servers: &mut [ServerView], read: &Value) {
    for server in servers {
        server.source = server.plugin.as_ref().and_then(|name| {
            read.pointer("/plugins/plugins")?
                .as_array()?
                .iter()
                .find(|plugin| plugin["name"].as_str() == Some(name))
                .and_then(|plugin| text(plugin, "scope"))
        });
    }
}

/// Marks the app tools only after the core confirms their live session registration.
pub(crate) fn mark_app_tools(shared: &crate::core::Shared, id: &str, servers: &mut [ServerView]) {
    if shared
        .agent_tools
        .as_ref()
        .is_some_and(|tools| tools.table.has_session(id))
    {
        mark_injected_server(servers);
    }
}

/// Marks the checked Cut connection only with a live adapter attachment for this chat.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) async fn mark_verified_cut(
    shared: &crate::core::Shared,
    id: &str,
    servers: &mut [ServerView],
) {
    if let Some(cut) = &shared.cut_connector
        && cut.attached(id).await
    {
        for server in servers {
            if crate::cut_connector::cut_name(&server.name)
                && !server.configured
                && server.command_config.is_none()
                && server.plugin.is_none()
            {
                server.source = Some("verified-cut".to_owned());
            }
        }
    }
}

/// Marks only the app's injected stdio server, after the core confirms its session registration.
pub(crate) fn mark_injected_server(servers: &mut [ServerView]) {
    for server in servers {
        if !server.configured
            && server.plugin.is_none()
            && server.name == vw_agent_tools::wire::SERVER_NAME
            && server.transport == "stdio"
        {
            server.source = Some("builtin".to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn server_origin_comes_from_its_pinned_plugin() {
        for scope in [Some("builtin"), Some("global"), Some("project"), None] {
            let mut servers = Vec::new();
            merge_session_servers(
                &mut servers,
                &json!({"mcp": {"sources": [
                    {"name": "vw", "pluginName": "vw"}, {"name": "personal"}
                ]}}),
            );
            merge_plugin_sources(
                &mut servers,
                &json!({"plugins": {"plugins": [
                    {"name": "vw", "scope": scope}
                ]}}),
            );
            assert_eq!(servers[0].source.as_deref(), scope);
            assert_eq!(servers[1].source, None);
            assert_eq!(servers[0].name, "vw");
        }
    }
    #[test]
    fn injected_origin_does_not_label_a_configured_or_plugin_namesake() {
        let mut servers = Vec::new();
        merge_session_servers(
            &mut servers,
            &json!({"mcp": {"sources": [
                {"name": "vw", "transport": "stdio"},
                {"name": "personal", "transport": "stdio"},
                {"name": "from-plugin", "transport": "stdio", "pluginName": "vw"}
            ]}}),
        );
        mark_injected_server(&mut servers);
        assert_eq!(servers[0].source.as_deref(), Some("builtin"));
        assert_eq!(servers[1].source, None);
        assert_eq!(servers[2].source, None);
        servers[0].configured = true;
        servers[0].source = None;
        mark_injected_server(&mut servers);
        assert_eq!(servers[0].source, None);
    }
}
