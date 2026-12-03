//! The relay's own wire sentence for each model-route kind that the window also has a line for.
//! One text per kind in both layers: the window's lines (`ui/src/state/providerError.ts`) and these are the same
//! words, and a test reads that file and requires each one to appear in it. The kind and the status of an answer
//! decide behaviour; only the words live here.

pub(super) const NETWORK_SETTINGS_REJECTED: &str = "Vibe Work could not verify the saved network settings. Your saved messages are kept. Open Settings > Network, save the settings again, then try again.";
pub(super) const PROXY_TOKEN: &str = "Vibe Work refused this request before sending it to Mistral. Your saved messages are kept. Try again. If it keeps happening, restart Vibe Work.";
pub(super) const PROXY_PATH: &str = "Vibe Work could not send this request to Mistral. Your saved messages are kept. Try a different request, or update Vibe Work.";
pub(super) const PROXY_STOPPING: &str = "Vibe Work is closing, so this request was not sent. Your saved messages are kept. Start Vibe Work again, then try again.";
pub(super) const KEY_UNAVAILABLE: &str = "Vibe Work could not use a key for this request. Your saved messages are kept. Unlock your vault or check the key in Settings, then try again.";
pub(super) const COMPACTION_TIMEOUT: &str = "Context compaction took too long. Your saved messages are kept. Send your next message, or compact again.";
pub(super) const ATTACHMENT_TIMEOUT: &str = "The attachment request took too long. Your saved messages are kept. Send your next message to try again.";
pub(super) const CHAT_TOO_LARGE: &str = "The request to Mistral is too large to send. Your saved messages are kept. Remove some attachments, or start a new chat.";
pub(super) const LOCAL_REQUEST_TIMEOUT: &str =
    "Vibe Work took too long to read this request. Your saved messages are kept. Try again.";
pub(super) const CHAT_INPUT_INTERRUPTED: &str =
    "Vibe Work could not read this request. Your saved messages are kept. Try again.";
pub(super) const REQUEST_INTERRUPTED: &str = "Vibe Work could not complete this request. Your saved messages are kept. Try again. If it keeps happening, check your network and Settings > Network.";
pub(super) const RESPONSE_INTERRUPTED: &str =
    "Vibe Work could not read the complete reply. Your saved messages are kept. Try again.";
pub(super) const ATTACHMENT_UPSTREAM_UNREACHABLE: &str = "The attachment or compaction request could not reach Mistral. Your saved messages are kept. Check your network, then try again.";
pub(crate) const UPSTREAM_UNREACHABLE: &str = "Vibe Work could not pass on a complete answer. Your saved messages are kept. Check the connection and try again.";
pub(super) const UPSTREAM_PROTOCOL: &str =
    "Mistral sent a reply Vibe Work could not read. Your saved messages are kept. Try again.";
pub(super) const ROUTE_CHANGED: &str = "The route to Mistral changed while it was answering, so this reply stopped. Your saved messages are kept. Try the turn again. If it keeps happening, check Settings > Network.";
pub(super) const MANUAL_PROXY_INVALID: &str = "The proxy address in Settings > Network is not valid. Your saved messages are kept. Correct the address, then try again.";
pub(super) const PROXY_LOOKUP_FAILED: &str = "Vibe Work could not read this computer's proxy setup. Your saved messages are kept. Check the system proxy or PAC settings, or enter a proxy in Settings > Network. Then try again.";
pub(super) const PROXY_UNREACHABLE: &str = "Vibe Work could not reach the proxy. Your saved messages are kept. Check the proxy address and its port in Settings > Network, and that this computer is on the company network or VPN. Then try again.";
pub(super) const PROXY_ROUTE_FAILED: &str = "The connection through the proxy failed. Your saved messages are kept. The proxy may be down, its address may be wrong, or it may have refused the request. Check Settings > Network, then try again.";

/// Every kind with its sentence, for the test that compares them with the window's lines.
#[cfg(test)]
pub(super) const ALL: [(&str, &str); 20] = [
    (
        "vibe_work_network_settings_rejected",
        NETWORK_SETTINGS_REJECTED,
    ),
    ("vibe_work_proxy_token", PROXY_TOKEN),
    ("vibe_work_proxy_path", PROXY_PATH),
    ("vibe_work_proxy_stopping", PROXY_STOPPING),
    ("vibe_work_key_unavailable", KEY_UNAVAILABLE),
    ("vibe_work_compaction_timeout", COMPACTION_TIMEOUT),
    ("vibe_work_attachment_timeout", ATTACHMENT_TIMEOUT),
    ("vibe_work_chat_too_large", CHAT_TOO_LARGE),
    ("vibe_work_local_request_timeout", LOCAL_REQUEST_TIMEOUT),
    ("vibe_work_chat_input_interrupted", CHAT_INPUT_INTERRUPTED),
    ("vibe_work_request_interrupted", REQUEST_INTERRUPTED),
    ("vibe_work_response_interrupted", RESPONSE_INTERRUPTED),
    (
        "vibe_work_attachment_upstream_unreachable",
        ATTACHMENT_UPSTREAM_UNREACHABLE,
    ),
    ("vibe_work_upstream_unreachable", UPSTREAM_UNREACHABLE),
    ("vibe_work_upstream_protocol", UPSTREAM_PROTOCOL),
    ("vibe_work_route_changed", ROUTE_CHANGED),
    ("vibe_work_manual_proxy_invalid", MANUAL_PROXY_INVALID),
    ("vibe_work_proxy_lookup_failed", PROXY_LOOKUP_FAILED),
    ("vibe_work_proxy_unreachable", PROXY_UNREACHABLE),
    ("vibe_work_proxy_route_failed", PROXY_ROUTE_FAILED),
];
