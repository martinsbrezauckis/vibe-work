/**
 * Settings > About shows the app's own version from the build at once: with no core, and with a core that has not
 * answered its first status request. Synthetic data only.
 */
import { render, screen } from "@testing-library/react";
import { expect, it } from "vitest";

import { AboutSettings } from "../../../ui/src/features/settings/AboutSettings";
import { AppProvider } from "../../../ui/src/features/shell/AppContext";
import pkg from "../../../ui/package.json";
import { renderShell } from "./support/renderShell";

it("shows the build version when there is no core", async () => {
  const rig = await renderShell({});
  render(
    <AppProvider app={{ ...rig.app, core: null }}>
      <AboutSettings />
    </AppProvider>,
  );
  expect(screen.getByTestId("about-version")).toHaveTextContent(
    `Version ${pkg.version}`,
  );
});

it("shows the build version when the core's status never arrives", async () => {
  const rig = await renderShell({
    setup(client) {
      client.answer("readStatus", {
        code: "internal",
        message: "The core did not start.",
        method: null,
        summary: null,
        serverCode: null,
      });
    },
  });
  expect(rig.app.core?.store.get().appVersion ?? null).toBeNull();
  render(
    <AppProvider app={rig.app}>
      <AboutSettings />
    </AppProvider>,
  );
  expect(screen.getByTestId("about-version")).toHaveTextContent(
    `Version ${pkg.version}`,
  );
  expect(screen.getByTestId("about-version")).not.toHaveTextContent("unknown");
});
