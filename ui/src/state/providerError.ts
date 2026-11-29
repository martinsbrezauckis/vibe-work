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
 * - Vibe's texts are the ones in `vibe/core/llm/exceptions.py` (`BackendError._fmt`): a one-line
 *   invalid-key text, a one-line rate-limit text, an invalid-model text, and the generic block
 *   `LLM backend error [provider]` with `key: value` lines.
 */
import { TEXT } from "../vocabulary";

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
    "The saved Network settings could not be verified. Open Network settings and save them again.",
  ],
  ["vibe_work_proxy_token", "Vibe Work's model proxy refused this request. Try the turn again."],
  [
    "vibe_work_proxy_path",
    "Vibe Work could not send this request to Mistral. Your saved messages are kept. Try a different request, or update Vibe Work.",
  ],
  ["vibe_work_proxy_stopping", "Vibe Work is closing. Try again after restart."],
  [
    "vibe_work_key_unavailable",
    "Vibe Work could not use a key. Unlock the vault or check the key in Settings.",
  ],
  [
    "vibe_work_compaction_timeout",
    "Context compaction took too long. Try your next message or compact again.",
  ],
  ["vibe_work_attachment_timeout", "The attachment request took too long. Try your next message."],
  [
    "vibe_work_chat_too_large",
    "The model request is too large; remove some attachments or start a new chat.",
  ],
  [
    "vibe_work_chat_upload_timeout",
    "The model request upload took too long; try again with fewer attachments.",
  ],
  [
    "vibe_work_attachment_upstream_unreachable",
    "The attachment or compaction request could not reach Mistral. Try again later.",
  ],
  [
    "vibe_work_upstream_unreachable",
    "Vibe Work could not reach Mistral. Check the network or proxy settings.",
  ],
  ["vibe_work_model_timeout", TEXT.modelResponseTimedOut],
  [
    "vibe_work_proxy_unreachable",
    "The proxy could not be reached. Check its address and try again.",
  ],
  [
    "vibe_work_proxy_lookup_failed",
    "The system proxy could not be resolved. Check the system proxy settings.",
  ],
  [
    "vibe_work_manual_proxy_invalid",
    "The manual proxy address is not valid. Check Network settings.",
  ],
  [
    "vibe_work_proxy_route_failed",
    "The connection through the proxy failed. The proxy may be unreachable, its address could not be resolved, or it may have refused the request. Check the proxy settings and try again.",
  ],
  ["vibe_work_upstream_protocol", "Mistral sent an unexpected reply. Try again."],
  [
    "vibe_work_model_upstream_refused",
    "Mistral refused the attachment or compaction request. Try again later.",
  ],
  [
    "vibe_work_resume_hold",
    "Vibe Work is waiting for the earlier turn to finish. Try again in a moment.",
  ],
  [
    "vibe_work_connector_request",
    "Vibe Work's model proxy refused this connector request. Check its details.",
  ],
  [
    "vibe_work_mcp_unknown",
    "Vibe Work has no MCP server with a key at this address. Add it again in Tools.",
  ],
  [
    "vibe_work_mcp_not_allowed",
    "This MCP server's key is not allowed now. Open Tools and choose Allow key.",
  ],
  [
    "vibe_work_mcp_permissions_unreadable",
    "The secret's permissions could not be read. Check the vault in Vibe Work.",
  ],
  [
    "vibe_work_agent_vault_locked",
    "Agent access to the vault is paused. Check the vault in Vibe Work.",
  ],
  [
    "vibe_work_mcp_secret_missing",
    "This MCP server's key is missing or invalid. Add the server again in Tools.",
  ],
  [
    "vibe_work_debug_token_requires_chat",
    "This request needs an active chat. Start a chat and try again.",
  ],
  [
    "vibe_work_mcp_query",
    "This MCP request used an address with extra text. Your saved messages are kept. Try the request again. If it keeps happening, contact support.",
  ],
  ["vibe_work_mcp_not_ready", "Vibe Work is still starting. Refresh the server in a moment."],
  [
    "vibe_work_mcp_redirect",
    "This MCP server answered with a redirect. Add it again with its final address.",
  ],
  [
    "vibe_work_mcp_encoded",
    "This MCP server sent a compressed answer. Turn compression off for this server.",
  ],
  [
    "vibe_work_mcp_header_key",
    "This MCP server put your key in its answer. Vibe Work did not show the answer; your saved messages are kept. Ask the server owner to remove the key from its answer.",
  ],
  ["vibe_work_mcp_key_rejected", "This MCP server rejected its key. Check the key in Tools."],
  [
    "vibe_work_upstream_certificate",
    "This MCP server's certificate is not trusted. Check Network settings.",
  ],
  [
    "vibe_work_upstream_timeout",
    "This MCP server did not answer in time. Check its address and try again.",
  ],
]);

/** A claimed relay receipt is untrusted until the core consumes and verifies it. */
export interface RelayErrorClaim {
  receipt: string;
  errorType: string;
}

// Vibe 3.1.5 includes a short invalid SSE data string verbatim in this validation error.
// A longer marker is truncated by Pydantic, so the relay uses one-letter kinds.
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
      errorType:
        stream[1] === "p" ? "vibe_work_upstream_protocol" : "vibe_work_upstream_unreachable",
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

/** The plain line for a failure: what happened and what to do, without codes. */
export function plainLine(failure: ProviderFailure): string {
  const status = failure.status;
  if (status === 401 || status === 403)
    return "Mistral did not accept the API key. Check the key in Settings.";
  if (status === 429) return "Mistral is limiting requests right now. Wait a moment and try again.";
  if (status === 490 || status === 491)
    return "The request failed. Check your network and proxy settings, then try again.";
  if (status !== null && status >= 500)
    return "Mistral had a problem on its side. Try again in a moment.";
  if (status === null)
    return "Vibe Work could not reach Mistral. Check the connection and try again.";
  if (status === 400 || status === 404 || status === 422)
    return "Mistral could not accept this request. The details switch in Settings shows its message.";
  return "The request to Mistral failed.";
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
  if (relayEnvelope && mode === "details") return "The request failed. Try again.";
  const failure = parseProviderError(raw);
  if (failure === null) return relayEnvelope ? "The request failed. Try again." : raw;
  return mode === "details" ? detailLine(failure) : plainLine(failure);
}
