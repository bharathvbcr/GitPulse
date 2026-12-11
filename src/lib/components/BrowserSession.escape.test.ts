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

  it("guards openOutside with isLoopbackUrl and surfaces blocked external subresources", () => {
    const browserSource = readFileSync(new URL("./BrowserSession.svelte", import.meta.url), "utf8");
    const openOutsideStart = browserSource.indexOf("async function openOutside()");
    expect(openOutsideStart).toBeGreaterThan(-1);
    const openOutsideSlice = browserSource.slice(openOutsideStart, openOutsideStart + 600);
    expect(openOutsideSlice).toContain("isLoopbackUrl(url)");
    expect(openOutsideSlice.indexOf("isLoopbackUrl(url)")).toBeLessThan(
      openOutsideSlice.indexOf("openExternal(url)"),
    );
    expect(openOutsideSlice).toContain("local addresses only");
    expect(browserSource).toContain('case "subresource_blocked":');
  });
});
