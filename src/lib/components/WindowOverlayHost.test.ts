import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WindowOverlayHost from "./WindowOverlayHost.svelte";
import { askConfirm, cancelPrompt, registerPromptHost } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";

describe("WindowOverlayHost", () => {
  let unregisterHost: (() => void) | null = null;

  beforeEach(() => {
    toastStore.clear();
    unregisterHost = registerPromptHost();
  });

  afterEach(() => {
    cancelPrompt();
    unregisterHost?.();
    unregisterHost = null;
    toastStore.clear();
  });

  it("renders ToastContainer and PromptModal in main mode with full toast chrome", () => {
    toastStore.error("Main window error");
    void askConfirm({ title: "Close tab?", message: "A command is running." });

    const { body } = render(WindowOverlayHost, { props: { windowMode: "main" } });
    expect(body).toContain('data-testid="window-overlay-host"');
    expect(body).toContain('data-window-mode="main"');
    expect(body).toContain('data-waylode-protected="true"');
    expect(body).toContain('role="region"');
    expect(body).toContain('data-testid="toast-dnd-toggle"');
    expect(body).toContain("Main window error");
    expect(body).toContain('role="dialog"');
    expect(body).toContain("Close tab?");
  });

  it("renders compact toast chrome and active prompts in popout mode", () => {
    toastStore.error("Detached diff copy failed");
    void askConfirm({ title: "Paste multiple lines?", message: "5 lines will be pasted." });

    const { body } = render(WindowOverlayHost, { props: { windowMode: "popout" } });
    expect(body).toContain('data-testid="window-overlay-host"');
    expect(body).toContain('data-window-mode="popout"');
    expect(body).toContain('data-waylode-protected="true"');
    expect(body).toContain("max-w-xs");
    expect(body).not.toContain('data-testid="toast-dnd-toggle"');
    expect(body).toContain("Detached diff copy failed");
    expect(body).toContain('role="dialog"');
    expect(body).toContain("Paste multiple lines?");
  });

  it("isolates PromptModal in its own protected svelte:boundary and mounts ToastContainer and Tooltip", () => {
    const source = readFileSync(new URL("./WindowOverlayHost.svelte", import.meta.url), "utf8");
    expect(source).toContain("<ToastContainer {windowMode} />");
    expect(source).toContain("<Tooltip />");
    expect(source).toContain('<div data-waylode-protected="true" class="contents">');
    expect(source).toContain("<PromptModal />");
    expect(source).toContain("claimWindowOverlayHost");
    const boundaries = source.match(/<svelte:boundary\b[^>]*>/g) ?? [];
    expect(boundaries.length).toBeGreaterThanOrEqual(3);
    expect(boundaries.every((tag) => tag.includes("onerror="))).toBe(true);
  });

  it("is mounted once at the root of App.svelte outside the isPopoutMode branch", () => {
    const app = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
    const popoutElse = app.indexOf("load={loadPopoutShell}");
    const hostMount = app.indexOf("<WindowOverlayHost");
    expect(popoutElse).toBeGreaterThan(-1);
    expect(hostMount).toBeGreaterThan(popoutElse);
    expect(app.match(/<WindowOverlayHost\b/g)).toHaveLength(1);
    expect(app).toContain('windowMode={isPopoutMode ? "popout" : "main"}');
  });
});
