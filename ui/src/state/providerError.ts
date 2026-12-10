/**
 * Turns the text Vibe puts on a failed turn into a plain line or the provider's own details (controlled by the Settings switch "Show the provider's own error text").
 * Depends on: shared vocabulary. Called by: features/transcript/rows (SmallRows), errorDetail.
 * Invariants:
 * - A reserved relay type selects an app sentence only after the core validates its one-use receipt.
 *   Unverified relay envelopes use a generic failure sentence, including while verification is pending.
 *   Otherwise model-provider failures use ordinary upstream status wording. Unrecognised text (a tool
 *   failure, a limit, an unknown message) is shown as Vibe wrote it: hiding it would hide the problem.
 * - Legacy details never include the endpoint (it is this computer's own proxy address), the request
 *   payload summary or the body excerpt; they show the status code, Vibe's/the provider's message, the
 *   model and the request id, which is what support asks for. Vibe 3 SDK errors carry a status and body;
 *   their details preserve that body after the core view has scrubbed stored secrets.
 * - A provider error with no status code (`status: N/A`) says "The model provider returned an error:" and the
 *   provider's own message trimmed to one plain line of about 160 characters; with no readable message (none, raw
 *   JSON without a message, an internal name) it says only "The model provider returned an error.".
 * - Vibe's texts are the ones in `vibe/core/llm/exceptions.py` (`BackendError._fmt`): a one-line
 *   invalid-key text, a one-line rate-limit text, an invalid-model text, and the generic block
 *   `LLM backend error [provider]` with `key: value` lines.
 */
import { TEXT, term } from "../vocabulary";

/** What was recognised in a provider failure. */
export interface ProviderFailure {
  /** HTTP status, or `null` for a network failure or when none is given. */
  status: number | null;
  /** The status with its phrase ("401 Unauthorized"), or `null`. */
  statusLabel: string | null;
  /** Vibe's or the provider's message. */
  message: string;
  model: string | null;
  requestId: string | null;
}

/** The setting: a plain line, or the provider's status and message. */
export type ErrorDetailMode = "plain" | "details";

const GENERIC = /^LLM backend error \[([^\]]*)\]/;

function field(lines: string[], key: string): string | null {
  const prefix = `${key}:`;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith(prefix)) {
      const value = trimmed.slice(prefix.length).trim();
      return value === "" || value === "N/A" ? null : value;
    }
  }
  return null;
}

/** Recognises a provider failure in Vibe's error text; `null` for anything else. */
export function parseProviderError(raw: string): ProviderFailure | null {
  const text = raw.trim();
  // mistralai/client/errors/sdkerror.py (Vibe 3): Content-Type is included for non-JSON responses.
  const sdk =
    /^(?:API error occurred|Unexpected response received): Status (\d{3})(?: Content-Type [^\r\n]*?)?\. Body: ([\s\S]*)$/.exec(
      text,
    );
  if (sdk !== null) {
    return {
      status: Number(sdk[1]),
      statusLabel: sdk[1] ?? null,
      message: sdk[2] ?? "",
      model: null,
      requestId: null,
    };
  }
  if (text.startsWith("Invalid API key")) {
    return {
      status: 401,
      statusLabel: "401 Unauthorized",
      message: text,
      model: null,
      requestId: null,
    };
  }
  if (text.startsWith("Rate limit exceeded")) {
    return {
      status: 429,
      statusLabel: "429 Too Many Requests",
      message: text,
      model: null,
      requestId: null,
    };
  }
  const model = /^Model '([^']+)' is not available on /.exec(text);
  if (model !== null) {
    const detail = /Provider message: (.*)$/m.exec(text);
    return {
      status: 400,
      statusLabel: "400 Bad Request",
      message: detail?.[1] ?? text.split("\n")[0] ?? text,
      model: model[1] ?? null,
      requestId: null,
    };
  }
  if (!GENERIC.test(text)) return null;
  const lines = text.split("\n");
  const statusLabel = field(lines, "status");
  const code = statusLabel === null ? null : Number.parseInt(statusLabel, 10);
  return {
    status: code !== null && Number.isFinite(code) ? code : null,
    statusLabel,
    message: field(lines, "provider_message") ?? field(lines, "reason") ?? "no message",
    model: field(lines, "model"),
    requestId: field(lines, "request_id"),
  };
}

/** Exact error types emitted by vw-keyproxy. The upstream body never supplies the plain sentence. */
export const RELAY_ERROR_LINES: ReadonlyMap<string, string> = new Map([
  [
    "vibe_work_network_settings_rejected",
    "Vibe Work could not verify the saved network settings. Your saved messages are kept. Open Settings > Network, save the settings again, then try again.",
  ],
  [
    "vibe_work_proxy_token",
    "Vibe Work refused this request before sending it to Mistral. Your saved messages are kept. Try again. If it keeps happening, restart Vibe Work.",
  ],
  [
    "vibe_work_proxy_path",
    "Vibe Work could not send this request to Mistral. Your saved messages are kept. Try a different request, or update Vibe Work.",
  ],
  [
    "vibe_work_proxy_stopping",
    "Vibe Work is closing, so this request was not sent. Your saved messages are kept. Start Vibe Work again, then try again.",
  ],
  [
    "vibe_work_key_unavailable",
    "Vibe Work could not use a key for this request. Your saved messages are kept. Unlock your vault or check the key in Settings, then try again.",
  ],
  [
    "vibe_work_compaction_timeout",
    "Context compaction took too long. Your saved messages are kept. Send your next message, or compact again.",
  ],
  [
    "vibe_work_attachment_timeout",
    "The attachment request took too long. Your saved messages are kept. Send your next message to try again.",
  ],
  [
    "vibe_work_chat_too_large",
    "The request to Mistral is too large to send. Your saved messages are kept. Remove some attachments, or start a new chat.",
  ],
  [
    "vibe_work_chat_input_interrupted",
    "Vibe Work could not read this request. Your saved messages are kept. Try again.",
  ],
  [
    "vibe_work_local_request_timeout",
    "Vibe Work took too long to read this request. Your saved messages are kept. Try again.",
  ],
  [
    "vibe_work_request_interrupted",
    "Vibe Work could not complete this request. Your saved messages are kept. Try again. If it keeps happening, check your network and Settings > Network.",
  ],
  [
    "vibe_work_response_interrupted",
    "Vibe Work could not read the complete reply. Your saved messages are kept. Try again.",
  ],
  [
    "vibe_work_chat_upload_timeout",
    "Vibe Work took too long to read this request. Your saved messages are kept. Try again.",
  ],
  [
    "vibe_work_attachment_upstream_unreachable",
    "The attachment or compaction request could not reach Mistral. Your saved messages are kept. Check your network, then try again.",
  ],
  [
    "vibe_work_upstream_unreachable",
    "Vibe Work could not pass on a complete answer. Your saved messages are kept. Check the connection and try again.",
  ],
  ["vibe_work_model_timeout", TEXT.modelResponseTimedOut],
  [
    "vibe_work_proxy_unreachable",
    "Vibe Work could not reach the proxy. Your saved messages are kept. Check the proxy address and its port in Settings > Network, and that this computer is on the company network or VPN. Then try again.",
  ],
  [
    "vibe_work_proxy_lookup_failed",
    "The proxy did not answer. Your saved messages are kept. Turn the proxy off in Settings or retry in the app window.",
  ],
  [
    "vibe_work_manual_proxy_invalid",
    "The proxy address in Settings > Network is not valid. Your saved messages are kept. Correct the address, then try again.",
  ],
  [
    "vibe_work_proxy_route_failed",
    "The connection through the proxy failed. Your saved messages are kept. The proxy may be down, its address may be wrong, or it may have refused the request. Check Settings > Network, then try again.",
  ],
  [
    "vibe_work_upstream_protocol",
    "Mistral sent a reply Vibe Work could not read. Your saved messages are kept. Try again.",
  ],
  [
    "vibe_work_upstream_too_large",
    "Mistral sent part of a reply that is too large for Vibe Work to read, so this reply stopped. Your saved messages are kept. Try the turn again.",
  ],
  [
    "vibe_work_route_changed",
    "The route to Mistral changed while it was answering, so this reply stopped. Your saved messages are kept. Try the turn again. If it keeps happening, check Settings > Network.",
  ],
  [
    "vibe_work_model_upstream_refused",
    "Mistral refused the attachment or compaction request. Your saved messages are kept. Try again later.",
  ],
  [
    "vibe_work_resume_hold",
    "Vibe Work is still finishing the earlier turn, so it did not start this one. Your saved messages are kept. Try again in a moment.",
  ],
  [
    "vibe_work_connector_request",
    "Vibe Work refused a request from this connector. Your saved messages are kept. To see why, turn on “Show the provider's own error text” in Settings > General, then try again.",
  ],
  [
    "vibe_work_mcp_unknown",
    "Vibe Work could not use this MCP address. Your saved messages are kept. Check the server in Tools.",
  ],
  [
    "vibe_work_mcp_not_allowed",
    "This MCP server's key is not allowed now. Your saved messages are kept. Open Tools and choose Allow key.",
  ],
  [
    "vibe_work_mcp_permissions_unreadable",
    "Vibe Work could not read the permissions of this MCP server's key. Your saved messages are kept. Check the vault in Vibe Work, then try again.",
  ],
  [
    "vibe_work_agent_vault_locked",
    `Agent access to the vault is paused, so this request was not sent. Your saved messages are kept. Choose ${term("locks", "agentResume").name} in Vibe Work, then try again.`,
  ],
  [
    "vibe_work_mcp_secret_missing",
    "This MCP server's key is missing or invalid. Your saved messages are kept. Add the server again in Tools.",
  ],
  [
    "vibe_work_debug_token_requires_chat",
    "This request needs an active chat. Start a chat and try again.",
  ],
  [
    "vibe_work_mcp_token",
    "Vibe Work refused this MCP request before sending it. Your saved messages are kept. Try the request again. If it keeps happening, restart Vibe Work.",
  ],
  [
    "vibe_work_mcp_query",
    "This MCP request used an address with extra text. Your saved messages are kept. Try the request again. If it keeps happening, contact support.",
  ],
  [
    "vibe_work_mcp_not_ready",
    "Vibe Work is still starting. Your saved messages are kept. Refresh the server in a moment.",
  ],
  [
    "vibe_work_mcp_redirect",
    "This MCP server answered with a redirect. Your saved messages are kept. Add the server again with its final address.",
  ],
  [
    "vibe_work_mcp_encoded",
    "This MCP server sent a compressed answer. Your saved messages are kept. Turn compression off for this server.",
  ],
  [
    "vibe_work_mcp_header_key",
    "A header in this MCP server's answer matched the key, so Vibe Work did not pass the answer on. Your saved messages are kept. Check the server in Tools.",
  ],
  [
    "vibe_work_mcp_key_rejected",
    "This MCP server rejected its key. Your saved messages are kept. Check the key in Tools.",
  ],
  [
    "vibe_work_upstream_certificate",
    "This MCP server's certificate is not trusted. Your saved messages are kept. Check the company certificate in Settings > Network, then try again.",
  ],
  [
    "vibe_work_upstream_timeout",
    "This MCP server did not answer in time. Your saved messages are kept. Check its address in Tools, then try again.",
  ],
]);

/** A claimed relay receipt is untrusted until the core consumes and verifies it. */
export interface RelayErrorClaim {
  receipt: string;
  errorType: string;
}

// Vibe 3.1.5 includes a short invalid SSE data string verbatim in this validation error.
// A longer marker is truncated by Pydantic, so the relay uses one-letter codes: p an event the relay does not
// accept, s an event over its size limit, r the route changed mid-reply. Each has its own kind; the core still
// checks the receipt it issued for exactly that kind before any of these sentences is shown.
const SSE_RELAY_KINDS: Readonly<Record<string, string>> = {
  p: "vibe_work_upstream_protocol",
  s: "vibe_work_upstream_too_large",
  r: "vibe_work_route_changed",
};
const SSE_RELAY_RECEIPT =
  /^Response validation failed: 1 validation error for Unmarshaller\r?\nbody\.data\r?\n {2}Input should be a valid dictionary or instance of CompletionChunk \[type=model_type, input_value='([rps]):([0-9a-f]{32})', input_type=str\](?:\r?\n|$)/;
// Receipt issuance can fail. This broader match only hides metadata; it grants no trusted reason.
const SSE_RELAY_METADATA =
  /^Response validation failed: 1 validation error for Unmarshaller\r?\nbody\.data\r?\n {2}Input should be a valid dictionary or instance of CompletionChunk \[type=model_type, input_value='[rps](?::[^'\r\n]*)?', input_type=str\](?:\r?\n|$)/;

/** Finds a receipt in Vibe's SDK body or a bare HTTP validation body. */
export function relayErrorClaim(raw: string): RelayErrorClaim | null {
  const stream = SSE_RELAY_RECEIPT.exec(raw);
  if (stream !== null) {
    return {
      receipt: stream[2] ?? "",
      errorType: SSE_RELAY_KINDS[stream[1] ?? ""] ?? "",
    };
  }
  try {
    const body = parseProviderError(raw)?.message ?? raw;
    const parsed: unknown = JSON.parse(body);
    if (typeof parsed !== "object" || parsed === null || !("error" in parsed)) return null;
    const error = parsed.error;
    if (typeof error !== "object" || error === null) return null;
    if (!("type" in error) || !("vibe_work_receipt" in error)) return null;
    if (typeof error.type !== "string" || typeof error.vibe_work_receipt !== "string") return null;
    if (!RELAY_ERROR_LINES.has(error.type) || !/^[0-9a-f]{32}$/.test(error.vibe_work_receipt))
      return null;
    return { receipt: error.vibe_work_receipt, errorType: error.type };
  } catch {
    return null;
  }
}

/** Only the core's consumed receipt can authorize a fixed app sentence. */
function relayLine(raw: string, verified: RelayErrorClaim | null): string | null {
  if (verified === null) return null;
  const claim = relayErrorClaim(raw);
  if (claim?.receipt !== verified.receipt || claim.errorType !== verified.errorType) return null;
  return RELAY_ERROR_LINES.get(claim.errorType) ?? null;
}

/** Recognizes transport metadata for hiding, never for trusting its type or message. */
function hasRelayEnvelope(raw: string): boolean {
  if (SSE_RELAY_METADATA.test(raw)) return true;
  try {
    const parsed: unknown = JSON.parse(parseProviderError(raw)?.message ?? raw);
    if (typeof parsed !== "object" || parsed === null || !("error" in parsed)) return false;
    const error = parsed.error;
    return (
      typeof error === "object" &&
      error !== null &&
      ("vibe_work_receipt" in error ||
        ("type" in error && typeof error.type === "string" && error.type.startsWith("vibe_work_")))
    );
  } catch {
    return false;
  }
}

/** How a provider error that carries no status code starts. */
const NO_STATUS = "The model provider returned an error";
/** About how long the provider's own message may be in that line. */
const MESSAGE_LIMIT = 160;

/** A plain sentence from the text of a JSON error body (`error.message`, `message`, `detail`), else `null`. */
function jsonMessage(value: unknown, depth = 0): string | null {
  if (typeof value === "string") return value;
  if (typeof value !== "object" || value === null || depth > 3) return null;
  for (const key of ["message", "detail", "error"]) {
    const found = jsonMessage((value as Record<string, unknown>)[key], depth + 1);
    if (found !== null) return found;
  }
  return null;
}

/**
 * The provider's own message as one plain line of about 160 characters, or `null` when it has none a person can
 * read: raw JSON is reduced to its message text, and anything that still looks like JSON or carries one of this
 * app's internal names is dropped.
 */
function plainMessage(message: string): string | null {
  let text = message.trim();
  if (text.startsWith("{") || text.startsWith("[")) {
    try {
      text = jsonMessage(JSON.parse(text))?.trim() ?? "";
    } catch {
      return null;
    }
  }
  text = text.replace(/\s+/g, " ");
  if (text === "" || text === "no message") return null;
  if (/[{}]|":|\bvibe_work_|\bLLM backend error\b/.test(text)) return null;
  if (text.length <= MESSAGE_LIMIT) return text;
  const cut = text.slice(0, MESSAGE_LIMIT);
  return `${cut.slice(0, Math.max(cut.lastIndexOf(" "), MESSAGE_LIMIT / 2)).trimEnd()}…`;
}

/** The line for a provider error without a status code: the provider's own message when it has a readable one. */
function noStatusLine(message: string): string {
  const line = plainMessage(message);
  return line === null ? `${NO_STATUS}.` : `${NO_STATUS}: ${line}`;
}

/** The plain line for a failure: what happened and what to do, without codes. */
export function plainLine(failure: ProviderFailure): string {
  const status = failure.status;
  if (status === 401 || status === 403)
    return "Mistral did not accept the API key. Your saved messages are kept. Check the key in Settings, then try again.";
  if (status === 429)
    return "Mistral is limiting requests right now. Your saved messages are kept. Wait a moment and try again.";
  if (status === 490 || status === 491)
    return "The request failed. Your saved messages are kept. Check your network, or your proxy in Settings > Network, then try again.";
  if (status !== null && status >= 500)
    return "Mistral had a problem on its side. Your saved messages are kept. Try again in a moment.";
  if (status === null) return noStatusLine(failure.message);
  if (status === 400 || status === 404 || status === 422)
    return "Mistral could not accept this request. Your saved messages are kept. To see its message, turn on “Show the provider's own error text” in Settings > General.";
  return "The request to Mistral failed. Your saved messages are kept. Try again.";
}

/** The details line: the status code and the provider's message, then model and request id. */
export function detailLine(failure: ProviderFailure): string {
  const head = failure.statusLabel ?? "No status";
  const parts = [`${head}: ${failure.message}`];
  if (failure.model !== null) parts.push(`model ${failure.model}`);
  if (failure.requestId !== null) parts.push(`request ${failure.requestId}`);
  return parts.join(" · ");
}

/** What to show for Vibe's error `raw` in `mode`. */
export function errorText(
  raw: string,
  mode: ErrorDetailMode,
  verified: RelayErrorClaim | null = null,
): string {
  const relayEnvelope = hasRelayEnvelope(raw);
  if (mode === "plain" || relayEnvelope) {
    const relay = relayLine(raw, verified);
    if (relay !== null) return relay;
  }
  // An absent, expired, replayed or rejected receipt must not expose the wire envelope.
  // This sentence asserts no relay-specific cause, so forged claims gain no authority.
  if (relayEnvelope && mode === "details")
    return "The request failed. Your saved messages are kept. Try again.";
  if (!relayEnvelope && mode === "plain" && raw.startsWith("Response validation failed:"))
    return "Mistral sent a reply Vibe Work could not read. Your saved messages are kept. Try the turn again.";
  const failure = parseProviderError(raw);
  if (failure === null)
    return relayEnvelope ? "The request failed. Your saved messages are kept. Try again." : raw;
  return mode === "details" ? detailLine(failure) : plainLine(failure);
}
