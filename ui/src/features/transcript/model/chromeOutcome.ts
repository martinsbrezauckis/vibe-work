/**
 * What a finished Chrome Control step actually did, in one plain line, as far as Chrome Control's answer says it.
 * Chrome Control often answers "queued" and
 * reports the end later; the line then says that it has not reported yet, never "done". A failure whose reason did
 * not reach Vibe Work (Vibe passes only "The MCP tool returned an error") says so plainly.
 * The step that turns the headless browser on for the chat gets one line too:
 * they turn on when the reply ends and Vibe continues by itself, they are already on, or it was refused.
 * Pure. Depends on: entries. Called by: StepItem.
 * Fixed outcomes require the core's projection of the exact app-produced result. History entries
 * without that projection still show their ordinary tool details.
 * Receipt-owned error reasons use a short sanitised line. From the untrusted page envelope only the error code is
 * normally read as a key into a closed list. Safari's extension-copy line also checks one exact, closed cause value;
 * page messages, URLs and arbitrary details never become an outcome line.
 */
import { OWN_TOOLS, TEXT, term } from "../../../vocabulary";
import { type Obj, obj, str } from "./entries";
import type { JsonValue } from "../../../protocol/core";
import { chromeErrorReason } from "./chromeErrorReason";
import { SAFARI_EXTENSION_CONFLICT_NOTICE } from "../../settings/chrome/safariConflict";

const CHROME_TOOL = /^mcp_vw\.chrome_(status|session|execute)$/i;
const LIVE_STATUSES = new Set(["pending", "running", "blocked"]);

function own(record: Obj | null | undefined, key: string): JsonValue | undefined {
  return record !== null && record !== undefined && Object.hasOwn(record, key)
    ? record[key]
    : undefined;
}

function ownObj(record: Obj | null | undefined, key: string): Obj | null {
  return obj(own(record, key));
}

function ownStr(record: Obj | null | undefined, key: string): string | null {
  return str(own(record, key));
}

function ownDetail(entry: Obj): Obj | null {
  return ownObj(entry, "detail");
}

function ownState(entry: Obj): Obj | null {
  return ownObj(entry, "state");
}

function ownInput(entry: Obj): Obj | null {
  return ownObj(ownDetail(entry), "input");
}

function ownOutput(entry: Obj): Obj | null {
  return ownObj(ownState(entry), "output");
}

function ownOutputText(entry: Obj): string {
  return ownStr(ownState(entry), "outputText") ?? "";
}

function ownToolName(entry: Obj): string {
  return ownStr(ownDetail(entry), "toolName") ?? "";
}

function ownPersonRefusal(value: JsonValue | undefined): boolean {
  const outcome = obj(value);
  const by = ownStr(outcome, "by") ?? "";
  return (
    own(outcome, "type") === "refused" && (by === "person" || by === "voice" || by === "debugApi")
  );
}

function ownEffectState(
  entry: Obj,
  tool: string,
): { live: boolean; skipped: boolean; declined: boolean } {
  const state = ownState(entry);
  const rawStatus = ownStr(state, "status") ?? "";
  const live =
    LIVE_STATUSES.has(rawStatus) ||
    (rawStatus === "" && own(entry, "generationStatus") === "in_progress");
  const skipped = rawStatus === "skipped" || own(state, "decision") === "skip";
  const meta = ownObj(ownObj(state, "output"), "_meta");
  const outcome = tool.startsWith("mcp_vw.") ? own(meta, "vwAskOutcome") : undefined;
  const declined =
    ownPersonRefusal(outcome) ||
    (skipped && own(state, "approvalType") === "ask" && own(state, "approvalSource") === "user") ||
    (rawStatus === "cancelled" && own(state, "reason") === "approval cancel_turn");
  return { live, skipped, declined };
}

const HEADLESS_TURN_ON = "mcp_vw.use_headless_browser";
// Keep this exact answer in sync with ToolSet::not_there in the core's on_demand.rs.
const HEADLESS_PLUGIN_MISSING =
  "The headless browser plugin is not installed. It is a developer tool from Tools > Marketplace; do not suggest it unless the user asks for it. Use Vibe Work's own browser.";
// approval_notice::result appends a newline and hook::ALLOWED_NOTE after an Ask Allow.
const HEADLESS_PLUGIN_MISSING_AFTER_APPROVAL = `${HEADLESS_PLUGIN_MISSING}\nThe user approved this action in Vibe Work.`;

/** The receipted answer for a failed headless activation. */
function headlessFailureText(entry: Obj): string | null {
  if (ownToolName(entry) !== HEADLESS_TURN_ON || own(entry, "vwBrowserReceipt") !== "text-error")
    return null;
  const state = ownState(entry);
  const effect = ownEffectState(entry, HEADLESS_TURN_ON);
  if (
    own(state, "status") !== "failed" ||
    own(ownObj(state, "error"), "code") !== "mcp_tool_error" ||
    effect.skipped ||
    effect.declined
  )
    return null;
  const output = ownOutput(entry);
  // The core takes text from the content blocks, or outputText when there is no output object.
  if (
    output !== null &&
    (ownObj(output, "structured_content") !== null ||
      ownObj(output, "structuredContent") !== null ||
      !Array.isArray(own(output, "content")))
  )
    return null;
  return answerText(entry) || null;
}

function missingPluginLine(answer: string | null): string | null {
  return answer === HEADLESS_PLUGIN_MISSING ||
    answer === `Error: ${HEADLESS_PLUGIN_MISSING}` ||
    answer === HEADLESS_PLUGIN_MISSING_AFTER_APPROVAL ||
    answer === `Error: ${HEADLESS_PLUGIN_MISSING_AFTER_APPROVAL}`
    ? "The background browser needs its plugin. Open Tools > Marketplace and find “Headless browser”."
    : null;
}

/** The person-facing recovery for the core's exact missing-plugin failure. */
export function headlessPluginRefusal(entry: Obj): string | null {
  return missingPluginLine(headlessFailureText(entry));
}

/** The line for a structured success from the headless activation tool. */
function turnOnLine(entry: Obj): string | null {
  const state = ownEffectState(entry, HEADLESS_TURN_ON);
  if (state.live || state.skipped || state.declined) return null;
  switch (field(answerOf(entry), "status")) {
    case "turningOn":
      return "The background browser will turn on for this chat.";
    case "alreadyOn":
      return "The background browser is already on in this chat.";
    default:
      return null;
  }
}

/** `text` as a JSON object, or `null`. */
function jsonObject(text: string): Obj | null {
  const trimmed = text.trim();
  if (!trimmed.startsWith("{")) return null;
  try {
    return obj(JSON.parse(trimmed) as never);
  } catch {
    return null;
  }
}

/**
 * The step's answer as an object. Vibe 2.26.1 stores a tool's result as an envelope: its structured part, else the JSON in its text content. An output that is no
 * envelope is the answer itself; with no output, the step's text when that is JSON.
 */
function answerOf(entry: Obj): Obj | null {
  const output = ownOutput(entry);
  if (output !== null) {
    const structured = ownObj(output, "structured_content") ?? ownObj(output, "structuredContent");
    if (structured !== null) return structured;
    const content = own(output, "content");
    if (Array.isArray(content)) {
      return jsonObject(answerText(entry));
    }
    return output;
  }
  return jsonObject(ownOutputText(entry));
}

/** Browser words use the host receipt or requested profile, never the untrusted page payload. */
function browserWords(entry: Obj, text: string, answer = answerOf(entry)): string {
  const input = ownInput(entry);
  const requested =
    ownToolName(entry) === "mcp_vw.chrome_session" && own(input, "action") === "open"
      ? ownStr(input, "profileId")
      : null;
  const profile = ownStr(answer, "profileId") ?? requested ?? "";
  const browser = profile.startsWith("edge:")
    ? "Edge"
    : profile.startsWith("firefox:")
      ? "Firefox"
      : profile.startsWith("chrome:") || /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(profile)
        ? "Chrome"
        : null;
  if (browser !== null) return text.replace(/\bChrome\b/g, browser);
  if (text === term("builtinSkills", "vw:chrome").name) return "Your browser";
  if (text === NO_CHROME) return "Not done: your browser is not connected to Vibe Work right now.";
  return text
    .replace(/\bYour Chrome\b/g, "Your browser")
    .replace(/\bChrome\b/g, "your browser")
    .replace(/^your browser\b/, "Your browser");
}

/** Localizes only built-in browser labels; page titles and other free text stay unchanged. */
export function chromeStepLabel(entry: Obj, text: string): string {
  const tool = ownToolName(entry);
  return CHROME_TOOL.test(tool) &&
    [term("builtinSkills", "vw:chrome").name, OWN_TOOLS.chrome_status].includes(text)
    ? browserWords(entry, text)
    : text;
}

/** A field of the answer, or of its `operation`, `result` or `error` object. */
function field(answer: Obj | null, name: string): string | null {
  if (answer === null) return null;
  for (const holder of [
    answer,
    ownObj(answer, "operation"),
    ownObj(answer, "result"),
    ownObj(answer, "error"),
  ]) {
    const value = ownStr(holder, name);
    if (value !== null && value !== "") return value;
  }
  return null;
}

const REFUSED = "Not done: Chrome refused it.";
const NO_CHROME = "Not done: no Chrome is connected to Vibe Work right now.";
const DISCONNECTED = "Not done: Chrome was disconnected.";
/** The chat's browser session was not active when the call arrived (`CONTROL_SUSPENDED`): never "Paused". */
const NOT_RUNNING = TEXT.browserNotRunningCall;
/** The helper refused the call because the person paused that tab (`PERSON_PAUSED`): it did not run, nothing waits. */
const PAUSED_TAB = TEXT.browserPausedTabCall;
/** The core's refusal of an agent call after the person's Stop in the browser (person_stop.rs `refusal`). */
const STOPPED_BY_PERSON =
  /^Not run: the user pressed Stop in (?:Your )?(Chrome|Edge|Firefox|Safari)\. /u;

function answerText(entry: Obj): string {
  const content = own(ownOutput(entry), "content");
  return Array.isArray(content)
    ? content.map((part) => ownStr(obj(part), "text") ?? "").join("")
    : ownOutputText(entry);
}

/** The person's line for the core's plain-text Stop refusal, in the browser it names; else `null`. */
function stoppedByPerson(entry: Obj): string | null {
  const browser = STOPPED_BY_PERSON.exec(answerText(entry).trim())?.[1];
  return browser === undefined ? null : TEXT.browserStoppedCall.replace(/\bChrome\b/gu, browser);
}
const FIREFOX_CONTROL_LOST = "FIREFOX_CONTROL_LOST_WINDOW_CLOSED";
const FIREFOX_CONTROL_LOST_LINE = "Not done: Firefox lost its connection and its window closed.";
const LOST = TEXT.chromeLost;
const LATE = TEXT.chromeLate;
const UNKNOWN = TEXT.chromeUnknown;
const PAIR = "Waiting for you to pair in Chrome.";
const OTHER_APP = "Chrome is paired with another Vibe Work. Pair again in Chrome.";
const STOPPED = "Not done: the task was stopped in Chrome.";
const EXPIRED = "Not done: the request ran out in Chrome.";
const TAB_CLOSED = "Not done: the tab was closed.";
const CHANGED = "Not done: the page changed.";
const BUSY = "Not done: Chrome is busy.";
/** The line for a failure whose code is not in {@link BY_CODE}, or whose reason did not reach Vibe Work. */
const ANY_PROBLEM = TEXT.chromeProblem;

/** Each line and the codes that give it. */
const LINES: readonly (readonly [string, readonly string[]])[] = [
  // The tool's missing-target diagnosis and recovery, without protocol names or page-controlled words.
  ["Not done: No tab selected. Choose a tab or create one first.", ["TARGET_REQUIRED"]],
  [
    REFUSED,
    // Helper (broker) and extension refusals; DENIED is the helper's code for a "denied" status.
    ["FORBIDDEN", "forbidden", "DENIED", "CAPABILITY_REQUIRED", "OWNERSHIP_MISMATCH"],
  ],
  [
    REFUSED,
    [
      "not_owned",
      "out_of_scope",
      "LOCAL_NETWORK",
      "ADDRESS_REFUSED",
      "HTTPS_REQUIRED",
      "SOCKET_GUARD",
    ],
  ],
  [NO_CHROME, ["ADAPTER_UNAVAILABLE", "OWNER_REQUIRED"]],
  [DISCONNECTED, ["ADAPTER_DISCONNECTED", "disconnected"]],
  [NOT_RUNNING, ["CONTROL_SUSPENDED"]],
  [PAUSED_TAB, ["PERSON_PAUSED"]],
  [LOST, ["TRANSPORT_LOST", "EMPTY_RESPONSE"]],
  [LATE, ["ACTION_TIMEOUT", "timeout", "operation_timeout", "page_tool_timeout"]],
  [
    UNKNOWN,
    [
      "OUTCOME_UNKNOWN",
      "OUTCOME_UNREPORTED",
      "UNKNOWN",
      "RESULT_REFUSED",
      "dialog_outcome_unknown",
    ],
  ],
  [PAIR, ["OWNER_APPROVAL_REQUIRED"]],
  [OTHER_APP, ["OWNER_IDENTITY_MISMATCH", "OWNER_CONFLICT"]],
  [STOPPED, ["STOP_REQUESTED", "CANCEL_REQUESTED", "CANCELLED", "cancelled"]],
  [EXPIRED, ["LEASE_EXPIRED", "CONTEXT_EXPIRED", "request_expired"]],
  [TAB_CLOSED, ["TARGET_CLOSED", "window_closed"]],
  [
    CHANGED,
    [
      "DOCUMENT_CHANGED",
      "SESSION_CHANGED",
      "STALE_REF",
      "STALE_REFERENCE",
      "stale_ref",
      "stale_document",
      "stale_frame",
    ],
  ],
  [BUSY, ["BUSY", "TAB_BUSY", "OPERATION_BUSY", "busy"]],
];

/**
 * The closed list of codes the window knows: Chrome Control's helper and extension codes  and
 * the core's own (`OWNER_REQUIRED`, `TRANSPORT_LOST`, `BUSY`). Inside the page envelope any other code gives
 * {@link ANY_PROBLEM}.
 */
const BY_CODE: ReadonlyMap<string, string> = new Map(
  LINES.flatMap(([line, codes]) => codes.map((code) => [code, line] as const)),
);

/**
 * The failure line of an answer, or `null`. A helper answer is wrapped by the core (`untrustedPageContent`,
 * content.rs): there only `error.code` is read, never its message or details, which can carry page text, and a code
 * not in the list gives {@link ANY_PROBLEM}. Receipt-owned codes take precedence; their own messages are handled
 * separately by chromeErrorReason. A status of "unknown" never says "Not done" (the effect may have happened).
 */
function failureLine(answer: Obj | null, status: string | null): string | null {
  const page = ownObj(answer, "untrustedPageContent");
  const code =
    ownStr(ownObj(answer, "error"), "code") ??
    (page === null ? field(answer, "code") : ownStr(ownObj(page, "error"), "code"));
  if (code === null || code === "") return null;
  const line = BY_CODE.get(code) ?? (page === null ? null : ANY_PROBLEM);
  if (line === null) return null;
  return status === "unknown" && !line.startsWith("Not known:") ? UNKNOWN : line;
}

/** The core's Firefox connection-loss refusal requires its bound profile, never a page-envelope code. */
function firefoxControlLost(
  answer: Obj | null,
  batch: Obj | null,
  status: string | null,
): string | null {
  if (own(ownObj(answer, "error"), "code") !== FIREFOX_CONTROL_LOST) return null;
  const hasAnswerProfile = answer !== null && Object.hasOwn(answer, "profileId");
  const hasBatchProfile = batch !== null && Object.hasOwn(batch, "profileId");
  const fallback = status === "unknown" ? UNKNOWN : ANY_PROBLEM;
  if (!hasAnswerProfile && !hasBatchProfile) return fallback;
  if (hasAnswerProfile && answer["profileId"] !== "firefox:agent") return fallback;
  if (hasBatchProfile && batch["profileId"] !== "firefox:agent") return fallback;
  return status === "unknown" ? UNKNOWN : FIREFOX_CONTROL_LOST_LINE;
}

/** The helper's exact Safari world-mismatch code and cause, without its free text or page data. */
function safariExtensionConflict(answer: Obj | null, status: string | null): string | null {
  if (!ownStr(answer, "profileId")?.startsWith("safari:")) return null;
  const error = ownObj(ownObj(answer, "untrustedPageContent"), "error");
  const code = ownStr(error, "code");
  const cause = ownStr(ownObj(error, "details"), "cause");
  if (cause !== "extension_world_mismatch") return null;
  if (status === "failed" && code === "SAFARI_EXTENSION_CONFLICT")
    return SAFARI_EXTENSION_CONFLICT_NOTICE;
  if (status === "unknown" && code === "OUTCOME_UNKNOWN")
    return `Outcome unknown. ${SAFARI_EXTENSION_CONFLICT_NOTICE}`;
  return null;
}

const BY_STATUS: Readonly<Record<string, string>> = {
  queued: TEXT.chromeQueued,
  pending: TEXT.chromeQueued,
  dispatched: TEXT.chromeQueued,
  approval_required: "Waiting for you in Chrome.",
  awaiting_user: "Waiting for you in Chrome.",
  completed: "Done in Chrome.",
  succeeded: "Done in Chrome.",
  cancelled: "Stopped in Chrome.",
  stopped: "Stopped in Chrome.",
  paused: "Paused in Chrome. Vibe waits until you press Resume.",
  denied: "Not done: Chrome refused it.",
  expired: "Not done: the request ran out in Chrome.",
};

/** Why a tab was not inspected, as far as the app's own receipts say. */
type TabReason =
  | "closed"
  | "unavailable"
  | "disconnected"
  | "paused"
  | "unknown"
  | "stopped"
  | "busy"
  | "notRunning"
  | "other";

/**
 * The reasons the app knows, by the typed value that names them: the core's own kinds for a tab it could not inspect
 * (gateway_inspect.rs `reason`) and the helper's codes for the same facts, the closed list this window already
 * reads ({@link LINES}). The core maps a helper code to a kind the same way, but a row without a kind (a helper's
 * own batch row) carries the code. A code not here, and any sentence, gives no reason: the general text. `CONTROL_SUSPENDED`
 * says the chat's browser session was not active (Stop pressed, or its start not confirmed), which is not a paused tab.
 */
const TAB_REASON: ReadonlyMap<string, TabReason> = new Map<string, TabReason>([
  ["TARGET_CLOSED", "closed"],
  ["window_closed", "closed"],
  ["UNAVAILABLE", "unavailable"],
  ["DISCONNECTED", "disconnected"],
  ["ADAPTER_DISCONNECTED", "disconnected"],
  ["ADAPTER_UNAVAILABLE", "disconnected"],
  ["OWNER_REQUIRED", "disconnected"],
  ["TRANSPORT_LOST", "disconnected"],
  ["disconnected", "disconnected"],
  ["PAUSED", "paused"],
  ["PERSON_PAUSED", "paused"],
  ["NOT_RUNNING", "notRunning"],
  ["CONTROL_SUSPENDED", "notRunning"],
  ["UNKNOWN", "unknown"],
  ["OUTCOME_UNKNOWN", "unknown"],
  ["OUTCOME_UNREPORTED", "unknown"],
  ["ACTION_TIMEOUT", "unknown"],
  ["timeout", "unknown"],
  ["STOPPED", "stopped"],
  ["STOP_REQUESTED", "stopped"],
  ["CANCEL_REQUESTED", "stopped"],
  ["CANCELLED", "stopped"],
  ["cancelled", "stopped"],
  ["BUSY", "busy"],
  ["TAB_BUSY", "busy"],
  ["OPERATION_BUSY", "busy"],
  ["busy", "busy"],
]);

/** The single-step line's own words for a chat whose browser work was not running ({@link NOT_RUNNING}), as a clause. */
const NOT_RUNNING_CLAUSE = NOT_RUNNING.replace(/^Not run: /u, "").replace(/\.$/u, "");

/** The clause of each reason, for one tab and for several (present tense, except for a closed tab). */
const TAB_CLAUSES: Readonly<Record<TabReason, readonly [string, string]>> = {
  closed: ["it was closed", "they were closed"],
  unavailable: [
    "it is unavailable or outside this chat",
    "they are unavailable or outside this chat",
  ],
  disconnected: ["the browser connection is unavailable", "the browser connection is unavailable"],
  paused: ["browser control is paused", "browser control is paused"],
  unknown: [
    "it is not known whether it was inspected",
    "it is not known whether they were inspected",
  ],
  stopped: ["the inspection stopped first", "the inspection stopped first"],
  busy: ["it is busy", "they are busy"],
  notRunning: [NOT_RUNNING_CLAUSE, NOT_RUNNING_CLAUSE],
  other: ["it could not be inspected", "they could not be inspected"],
};

/** The reason of one row: its typed values only (status, the core's kind, a code of the closed list), never a sentence. */
function tabReason(status: string, kind: string | null, code: string | null): TabReason {
  if (status === "unknown") return "unknown";
  const ofKind = kind === null ? undefined : TAB_REASON.get(kind);
  // The core's catch-all kind (UNAVAILABLE) is refined by the helper's own code; its other kinds stand.
  if (ofKind !== undefined && ofKind !== "unavailable") return ofKind;
  const ofCode = code === null ? undefined : TAB_REASON.get(code);
  if (ofCode !== undefined) return ofCode;
  if (ofKind !== undefined || status === "unavailable") return "unavailable";
  return status === "not_run" ? "stopped" : "other";
}

/** Per-tab failures are app receipts; group only typed reasons and never show tab IDs or page text. */
function inspectFailures(answer: Obj | null): string | null {
  const rows = own(answer, "results");
  if (!Array.isArray(rows)) return null;
  const counts = new Map<TabReason, number>();
  for (const raw of rows) {
    const row = obj(raw);
    const result = ownObj(row, "result");
    const status = ownStr(result, "status") ?? ownStr(row, "status");
    if (status === null || status === "completed") continue;
    // A tab is counted whether or not its id is usable: the line never shows the id.
    const reason = tabReason(
      status,
      ownStr(result, "reason") ?? ownStr(row, "reason"),
      ownStr(ownObj(result, "error"), "code") ??
        ownStr(ownObj(ownObj(result, "untrustedPageContent"), "error"), "code"),
    );
    counts.set(reason, (counts.get(reason) ?? 0) + 1);
  }
  const lines = [...counts].map(
    ([reason, count]) =>
      `${String(count)} ${count === 1 ? "tab was" : "tabs were"} not inspected: ${TAB_CLAUSES[reason][count === 1 ? 0 : 1]}.`,
  );
  return lines.length === 0 ? null : lines.join(" ");
}

/** The outcome line of a finished Chrome Control step, or `null`. */
export function chromeOutcome(entry: Obj): string | null {
  const proof = own(entry, "vwBrowserReceipt");
  const structured = proof === "structured" || proof === "structured-error";
  const text = proof === "text" || proof === "text-error";
  if (!structured && !text) return null;
  const tool = ownToolName(entry);
  if (tool === HEADLESS_TURN_ON) {
    if (proof === "structured") return turnOnLine(entry);
    const failure = headlessFailureText(entry);
    if (failure === null) return null;
    return (
      missingPluginLine(failure) ??
      "The background browser did not turn on. Open this step to see why."
    );
  }
  const batch = structured ? answerOf(entry) : null;
  const steps = own(batch, "steps");
  const last = Array.isArray(steps) ? ownObj(obj(steps.at(-1)), "result") : null;
  const inputAction = own(ownInput(entry), "action");
  const lastAction = own(last, "action");
  const builtinInspect =
    tool === "mcp_vw.browser_act" &&
    (inputAction === "inspect_tabs" || lastAction === "inspect_tabs");
  if (!CHROME_TOOL.test(tool) && !builtinInspect) return null;
  const state = ownEffectState(entry, tool);
  if (state.live || state.skipped) return null;
  if (
    builtinInspect ||
    inputAction === "tabs.inspect_other" ||
    lastAction === "tabs.inspect_other"
  ) {
    const line = inspectFailures(last ?? batch);
    if (line !== null) return browserWords(entry, line, batch);
  }
  if (builtinInspect) return null;
  // The core's own plain-text refusal after the person's Stop: the person's line, never the agent's instruction.
  const stopped = text ? stoppedByPerson(entry) : null;
  if (stopped !== null) return stopped;
  // The batch stopped because this step failed; keep that step's reason and uncertainty.
  const answer =
    field(batch, "status") === "stopped" && last !== null && field(last, "status") !== "completed"
      ? last
      : batch;
  const status = field(answer, "status")?.toLowerCase() ?? null;
  const safariConflict = safariExtensionConflict(answer, status);
  if (safariConflict !== null) return safariConflict;
  const code = field(answer, "code") ?? field(ownObj(answer, "untrustedPageContent"), "code");
  // A failed wait reached a result: the condition was not met. An unknown status still means the action's
  // outcome was not established, regardless of the same timeout code.
  if (
    status === "failed" &&
    code === "timeout" &&
    ["page.wait", "page.wait_for"].includes(ownStr(ownInput(entry), "action") ?? "")
  )
    return "The wait ended: the page did not show what the agent waited for in time.";
  if (status === "failed" && code === "timeout") return browserWords(entry, ANY_PROBLEM, batch);
  // The host diagnosis for this code has instructions for the agent. The step uses the person's line.
  const firefoxLost = firefoxControlLost(answer, batch, status);
  if (firefoxLost !== null) return browserWords(entry, firefoxLost, batch);
  const failure = failureLine(answer, status);
  const reason = chromeErrorReason(answer, status, failure?.startsWith("Not known:") ?? false);
  if (reason !== null) return reason;
  if (failure !== null) return browserWords(entry, failure, batch);
  const line =
    status !== null && Object.hasOwn(BY_STATUS, status)
      ? (BY_STATUS[status] ?? null)
      : status === "failed" || proof === "structured-error" || proof === "text-error"
        ? ANY_PROBLEM
        : null;
  return line === null ? null : browserWords(entry, line, batch);
}
