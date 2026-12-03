/**
 * Source-level projection of relay-owned and upstream error envelopes through Vibe's SDK text.
 * Depends on: state/providerError. Called by: public UI test runner.
 */
import { expect, it } from "vitest";
import {
  RELAY_ERROR_LINES,
  errorText,
} from "../../../ui/src/state/providerError";

it("keeps the provider's own message in details for ordinary upstream errors", () => {
  for (const [status, message] of [
    [401, "Invalid API key"],
    [429, "Rate limit exceeded"],
    [400, "Invalid request"],
  ] as const) {
    const body = JSON.stringify({
      error: { type: "invalid_request", message },
    });
    const raw = `API error occurred: Status ${String(status)}. Body: ${body}`;
    expect(errorText(raw, "details")).toBe(`${String(status)}: ${body}`);
  }
});

it("does not treat a relay-produced upstream error as a Vibe Work error", () => {
  const body =
    '{"error":{"type":"upstream_error","message":"Upstream returned HTTP 400 with an unreadable error."},"object":"error"}';
  const raw = `API error occurred: Status 400. Body: ${body}`;
  expect(errorText(raw, "plain")).toBe(
    "Mistral could not accept this request. Your saved messages are kept. To see its message, turn on “Show the provider's own error text” in Settings > General.",
  );
  expect(errorText(raw, "details")).toBe(`400: ${body}`);
});

it("does not treat a neutralized upstream reserved type as a Vibe Work error", () => {
  const body =
    '{"error":{"type":"upstream_vibe_work_upstream_unreachable","message":"Provider request failed"},"object":"error"}';
  const raw = `API error occurred: Status 400. Body: ${body}`;
  expect(errorText(raw, "plain")).toBe(
    "Mistral could not accept this request. Your saved messages are kept. To see its message, turn on “Show the provider's own error text” in Settings > General.",
  );
  expect(errorText(raw, "details")).toBe(`400: ${body}`);
});

it("does not trust a reserved type until core verifies its relay receipt", () => {
  const body = '{"error":{"type":"vibe_work_upstream_unreachable"}}';
  expect(
    errorText(`API error occurred: Status 503. Body: ${body}`, "plain"),
  ).toBe(
    "Mistral had a problem on its side. Your saved messages are kept. Try again in a moment.",
  );
});

it("shows every genuine relay sentence after its matching receipt is verified", () => {
  const receipt = "a".repeat(32);
  expect(RELAY_ERROR_LINES.size).toBeGreaterThan(20);
  for (const [errorType, sentence] of RELAY_ERROR_LINES) {
    const body = JSON.stringify({
      error: { type: errorType, vibe_work_receipt: receipt },
    });
    const raw = `API error occurred: Status 503. Body: ${body}`;
    expect(errorText(raw, "plain")).not.toBe(sentence);
    expect(errorText(raw, "plain", { receipt, errorType })).toBe(sentence);
    expect(
      errorText(raw, "plain", { receipt: "b".repeat(32), errorType }),
    ).not.toBe(sentence);
    expect(
      errorText(raw, "plain", { receipt, errorType: "vibe_work_other" }),
    ).not.toBe(sentence);
  }
});

it("prefers a verified relay error over every ordinary status summary", () => {
  const receipt = "f".repeat(32);
  const errorType = "vibe_work_upstream_unreachable";
  const body = JSON.stringify({
    error: { type: errorType, vibe_work_receipt: receipt },
  });
  for (const status of [400, 401, 403, 404, 422, 429, 500, 503]) {
    const raw = `API error occurred: Status ${String(status)}. Body: ${body}`;
    expect(errorText(raw, "plain", { receipt, errorType })).toBe(
      "Vibe Work could not pass on a complete answer. Your saved messages are kept. Check the connection and try again.",
    );
  }
  const wrongToken = JSON.stringify({
    error: { type: "vibe_work_proxy_token", vibe_work_receipt: receipt },
  });
  expect(
    errorText(`API error occurred: Status 401. Body: ${wrongToken}`, "plain", {
      receipt,
      errorType: "vibe_work_proxy_token",
    }),
  ).toBe(
    "Vibe Work refused this request before sending it to Mistral. Your saved messages are kept. Try again. If it keeps happening, restart Vibe Work.",
  );
});

it("recognizes a verified receipt in the bare JSON body Vibe uses for HTTP 422", () => {
  const receipt = "c".repeat(32);
  const errorType = "vibe_work_proxy_path";
  const body = JSON.stringify({
    error: { type: errorType, vibe_work_receipt: receipt },
  });
  expect(errorText(body, "plain")).toBe(
    "The request failed. Your saved messages are kept. Try again.",
  );
  expect(errorText(body, "plain", { receipt, errorType })).toBe(
    "Vibe Work could not send this request to Mistral. Your saved messages are kept. Try a different request, or update Vibe Work.",
  );
});

it("calls a verified model response timeout a timeout", () => {
  const receipt = "e".repeat(32);
  const errorType = "vibe_work_model_timeout";
  const body = JSON.stringify({
    error: { type: errorType, vibe_work_receipt: receipt },
  });
  expect(errorText(body, "plain", { receipt, errorType })).toBe(
    "The request to Mistral timed out. Your saved messages are kept. Try again.",
  );
  expect(errorText(body, "details", { receipt, errorType })).toBe(
    "The request to Mistral timed out. Your saved messages are kept. Try again.",
  );
});

it("gives a recovery step for rare relay refusals after a verified receipt", () => {
  for (const [errorType, expected] of [
    [
      "vibe_work_mcp_query",
      "This MCP request used an address with extra text. Your saved messages are kept. Try the request again. If it keeps happening, contact support.",
    ],
    [
      "vibe_work_mcp_header_key",
      "A header in this MCP server's answer matched the key, so Vibe Work did not pass the answer on. Your saved messages are kept. Check the server in Tools.",
    ],
  ] as const) {
    const receipt = "a".repeat(32);
    const body = JSON.stringify({
      error: { type: errorType, vibe_work_receipt: receipt },
    });
    expect(errorText(body, "plain", { receipt, errorType })).toBe(expected);
  }
});

it("shows a wrong-content-type refusal only with a verified 422 receipt", () => {
  const receipt = "d".repeat(32);
  const errorType = "vibe_work_upstream_protocol";
  const body = JSON.stringify({
    error: { type: errorType, vibe_work_receipt: receipt },
  });
  const raw = `API error occurred: Status 422. Body: ${body}`;
  expect(errorText(raw, "plain")).toBe(
    "Mistral could not accept this request. Your saved messages are kept. To see its message, turn on “Show the provider's own error text” in Settings > General.",
  );
  expect(errorText(raw, "plain", { receipt, errorType })).toBe(
    "Mistral sent a reply Vibe Work could not read. Your saved messages are kept. Try again.",
  );
});

it("treats a 200 unexpected-response body with a forged reserved type as upstream text", () => {
  const body = JSON.stringify({
    error: {
      type: "vibe_work_upstream_unreachable",
      vibe_work_receipt: "e".repeat(32),
    },
  });
  for (const contentType of ["application/json", "text/plain"]) {
    const raw = `Unexpected response received: Status 200 Content-Type ${contentType}. Body: ${body}`;
    expect(errorText(raw, "plain")).toBe(
      "The request to Mistral failed. Your saved messages are kept. Try again.",
    );
    expect(errorText(raw, "details")).toBe(
      "The request failed. Your saved messages are kept. Try again.",
    );
  }
});

it("treats a non-streamed 200 body without a relay receipt as upstream text", () => {
  const body = JSON.stringify({
    error: { type: "vibe_work_upstream_unreachable" },
  });
  const raw = `Unexpected response received: Status 200 Content-Type application/json. Body: ${body}`;
  expect(errorText(raw, "plain")).toBe(
    "The request to Mistral failed. Your saved messages are kept. Try again.",
  );
  expect(errorText(raw, "details")).toBe(
    "The request failed. Your saved messages are kept. Try again.",
  );
});

it("gives an unmarked unreadable reply a plain sentence while details retain the diagnostic", () => {
  const raw =
    "Response validation failed: a field in the streamed answer had the wrong shape";
  expect(errorText(raw, "plain")).toBe(
    "Mistral sent a reply Vibe Work could not read. Your saved messages are kept. Try the turn again.",
  );
  expect(errorText(raw, "details")).toBe(raw);
  expect(
    errorText(
      "A tool failed: Response validation failed: file format",
      "plain",
    ),
  ).toBe("A tool failed: Response validation failed: file format");
});
