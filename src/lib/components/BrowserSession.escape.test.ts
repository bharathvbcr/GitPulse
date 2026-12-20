// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import BrowserSession from "./BrowserSession.svelte";

describe("BrowserSession host focus escape", () => {
  it("renders an explicit escape-browser button and shortcut hint", () => {
    const { body } = render(BrowserSession, {
      props: {
        tabId: "browser-1",
        onscreen: true,
      },
    });
    expect(body).toContain('data-testid="browser-focus-escape"');
    expect(body).toContain("Esc");
    expect(body).toContain("Return focus to Waylode");
  });

  it("wires gitpulse:escape-browser from BrowserSession to App.svelte", () => {
    const browserSource = readFileSync(new URL("./BrowserSession.svelte", import.meta.url), "utf8");
    const appSource = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");

    expect(browserSource).toContain('new CustomEvent("gitpulse:escape-browser"');
    expect(browserSource).toContain("escapeToWaylode");
    expect(appSource).toContain('"gitpulse:escape-browser"');
    expect(appSource).toContain("escapeBrowserFocus");
    expect(appSource).toContain("nextNeedsYouThread");
  });
});
