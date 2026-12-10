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

  it("guards openOutside with isLoopbackUrl before calling openExternal", () => {
    const browserSource = readFileSync(new URL("./BrowserSession.svelte", import.meta.url), "utf8");
    const openOutsideMatch = browserSource.match(/async function openOutside\(\)\s*\{[\s\S]*?\n  \}/);
    expect(openOutsideMatch).not.toBeNull();
    const openOutsideBody = openOutsideMatch![0];

    const guardIdx = openOutsideBody.indexOf("isLoopbackUrl(url)");
    const openIdx = openOutsideBody.indexOf("openExternal(url)");
    expect(guardIdx).toBeGreaterThan(-1);
    expect(openIdx).toBeGreaterThan(guardIdx);
    expect(openOutsideBody).toContain("Blocked ");
    expect(openOutsideBody).toContain("browser sessions open local development servers only.");
  });

  it("surfaces blocked external subresources reported by the egress proxy", () => {
    const browserSource = readFileSync(new URL("./BrowserSession.svelte", import.meta.url), "utf8");
    expect(browserSource).toContain('case "subresource_blocked":');
  });
});
