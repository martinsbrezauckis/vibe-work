/** Approval policies are separate from agent identity in Vibe 3.1.4 runtime and settings responses. */
import { describe, expect, it } from "vitest";
import {
  configuredModeId,
  currentModeId,
  modeOf,
  offeredModes,
} from "../../../ui/src/features/composer/model/access";
import { parseVibeSettings } from "../../../ui/src/state/vibeSettings";

describe("Vibe approval policy contract", () => {
  it("offers only the two running modes even when the runtime advertises retired policies", () => {
    expect(
      offeredModes({
        approvalPolicies: [
          { name: "ask" },
          { name: "smart-approve" },
          { name: "accept-edits" },
          { name: "auto-approve" },
        ],
      }).map((mode) => mode.id),
    ).toEqual(["accept-edits", "auto-approve"]);
  });

  it.each(["ask", "plan", "vw-plan", "smart-approve"])(
    "displays a retired %s saved policy as Accept edits",
    (saved) => {
      expect(currentModeId(undefined, { approvalPolicy: saved })).toBe(
        "accept-edits",
      );
      expect(
        configuredModeId({ config: { defaultApprovalPolicy: saved } }),
      ).toBe("accept-edits");
    },
  );

  it.each(["ask", "plan", "vw-plan", "smart-approve"])(
    "labels a late %s event as Accept edits",
    (saved) => {
      expect(modeOf(saved)?.label).toBe(modeOf("accept-edits")?.label);
    },
  );

  it("shows the core's Accept edits default for a missing config", () => {
    expect(configuredModeId(undefined)).toBe("accept-edits");
    expect(configuredModeId({ config: {} })).toBe("accept-edits");
  });
  it("shows the active policy and offers only advertised optional policies", () => {
    const runtime = {
      activeAgent: { name: "default" },
      agents: [{ name: "default" }, { name: "vw-plan" }],
      activeApprovalPolicy: { name: "ask", safety: "safe" },
      approvalPolicies: [
        { name: "ask", safety: "safe" },
        { name: "smart-approve", safety: "safe" },
      ],
    };
    expect(currentModeId(runtime, { agent: { name: "default" } })).toBe(
      "accept-edits",
    );
    expect(offeredModes(runtime).map((mode) => mode.id)).not.toContain(
      "smart-approve",
    );
    expect(offeredModes(runtime).map((mode) => mode.id)).not.toContain(
      "vw-plan",
    );
    expect(offeredModes(runtime).map((mode) => mode.id)).not.toContain(
      "auto-approve",
    );
  });

  it("uses the approval default and shows Accept edits for a missing policy", () => {
    expect(
      configuredModeId({
        config: {
          defaultAgent: "default",
          defaultApprovalPolicy: "accept-edits",
        },
      }),
    ).toBe("accept-edits");
    expect(
      currentModeId({ activeAgent: { name: "default" } }, { agent: "default" }),
    ).toBeNull();
    expect(configuredModeId({ config: { defaultAgent: "lean" } })).toBe(
      "accept-edits",
    );
  });

  it("reads the approval default setting independently of default_agent", () => {
    const settings = parseVibeSettings({
      fields: [
        { name: "default_agent", value: "default", layerValues: [] },
        {
          name: "default_approval_policy",
          value: "auto-approve",
          layerValues: [],
        },
      ],
    });
    expect(settings?.defaultApprovalPolicy.value).toBe("auto-approve");
  });

  it("maps a saved Plan mode to Accept edits and never invents smart approve", () => {
    const runtime = {
      activeAgent: { name: "vw-plan" },
      activeApprovalPolicy: { name: "ask" },
      agents: [{ name: "default" }, { name: "vw-plan" }],
      approvalPolicies: [{ name: "ask" }],
    };
    expect(currentModeId(runtime, undefined, "vw-plan")).toBe("accept-edits");
    expect(
      currentModeId(
        { activeApprovalPolicy: { name: "auto-approve" } },
        undefined,
        "vw-plan",
      ),
    ).toBe("auto-approve");
    expect(offeredModes(runtime).map((mode) => mode.id)).not.toContain(
      "smart-approve",
    );
    expect(
      currentModeId({ activeAgent: { name: "lean" } }, undefined),
    ).toBeNull();
    expect(
      currentModeId({ activeApprovalPolicy: { name: "ask" } }, undefined),
    ).toBe("accept-edits");
    expect(
      currentModeId(
        { activeApprovalPolicy: { name: "auto-approve" } },
        undefined,
      ),
    ).toBe("auto-approve");
    expect(
      currentModeId(
        { activeApprovalPolicy: { name: "accept-edits" } },
        undefined,
      ),
    ).toBe("accept-edits");
    expect(currentModeId({}, undefined)).toBeNull();
    expect(currentModeId({}, { agent: { name: "vw-plan" } })).toBe(
      "accept-edits",
    );
    expect(
      configuredModeId({
        config: {
          defaultAgent: "vw-plan",
          defaultApprovalPolicy: "auto-approve",
        },
      }),
    ).toBe("auto-approve");
  });
});
