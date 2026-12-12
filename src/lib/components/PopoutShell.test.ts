import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import PopoutShell from "./PopoutShell.svelte";
import {
  ALTERNATE_ANSWER,
  askChoice,
  askConfirm,
  askText,
  cancelPrompt,
  completePrompt,
} from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";
import { LAYERS } from "../ui/layers";

function stubPopoutSearch(search: string) {
  vi.stubGlobal("window", { location: { search } });
}

describe("PopoutShell overlays", () => {
  beforeEach(() => {
    toastStore.clear();
    cancelPrompt();
  });

  afterEach(() => {
    toastStore.clear();
    cancelPrompt();
    vi.unstubAllGlobals();
  });

  it("mounts nothing when no valid PopoutTarget query is active", () => {
    stubPopoutSearch("");
    const { body } = render(PopoutShell);
    expect(body).not.toContain('data-testid="popout-header"');
    expect(body).not.toContain('aria-label="Notifications"');
    expect(body).not.toContain('data-waylode-protected="true"');
  });

  it("mounts compact ToastContainer without Focus / DND toggle in ?popout=terminal", () => {
    stubPopoutSearch("?popout=terminal&repo=/tmp/demo");
    toastStore.success("Saved split layout");

    const { body } = render(PopoutShell);
    expect(body).toContain('data-testid="popout-header"');
    expect(body).toContain("Detached Terminal");
    expect(body).toContain('role="region"');
    expect(body).toContain('aria-label="Notifications"');
    expect(body).toContain("Saved split layout");
    expect(body).not.toContain('data-testid="toast-dnd-toggle"');
    expect(body).not.toContain("Focus / DND");
  });

  it("mounts compact ToastContainer without Focus / DND toggle in ?popout=diff", () => {
    stubPopoutSearch("?popout=diff&repo=/tmp/demo");
    toastStore.info("Patch copied");

    const { body } = render(PopoutShell);
    expect(body).toContain("Detached Diff");
    expect(body).toContain("Patch copied");
    expect(body).not.toContain('data-testid="toast-dnd-toggle"');
  });

  it("renders and resolves askConfirm, askText, and askChoice prompts inside ?popout=terminal", async () => {
    stubPopoutSearch("?popout=terminal&repo=/tmp/demo");

    // Guarded paste / tab close confirm flow
    const confirmPromise = askConfirm({
      title: "Paste 5 lines?",
      message: "Multi-line paste may execute commands immediately.",
      confirmLabel: "Paste",
    });
    const confirmHtml = render(PopoutShell).body;
    expect(confirmHtml).toContain('data-waylode-protected="true"');
    expect(confirmHtml).toContain('role="dialog"');
    expect(confirmHtml).toContain('aria-label="Paste 5 lines?"');
    expect(confirmHtml).toContain(`z-index: ${LAYERS.PROMPT}`);
    completePrompt(true);
    await expect(confirmPromise).resolves.toBe(true);

    // Cancelled tab close confirm unlocks callers with false
    const closePromise = askConfirm({
      title: "Close running terminal?",
      destructive: true,
      confirmLabel: "Close",
    });
    expect(render(PopoutShell).body).toContain("Close running terminal?");
    cancelPrompt();
    await expect(closePromise).resolves.toBe(false);

    // Split layout save text prompt
    const textPromise = askText({
      title: "Save layout",
      placeholder: "Layout name",
    });
    const textHtml = render(PopoutShell).body;
    expect(textHtml).toContain('aria-label="Save layout"');
    expect(textHtml).toContain("<input");
    completePrompt("dev-split");
    await expect(textPromise).resolves.toBe("dev-split");

    // Choice prompt
    const choicePromise = askChoice({
      title: "Leave running?",
      confirmLabel: "Leave",
      alternateLabel: "Stop",
    });
    expect(render(PopoutShell).body).toContain("Stop");
    completePrompt(ALTERNATE_ANSWER);
    await expect(choicePromise).resolves.toBe("alternate");
  });

  it("wraps Tooltip and PromptModal in crash boundaries and protects the prompt container", () => {
    const source = readFileSync(new URL("./PopoutShell.svelte", import.meta.url), "utf8");
    const targetBlock = source.slice(source.indexOf("{#if target}"));

    expect(targetBlock).toContain("<ToastContainer showDndToggle={false} />");
    expect(targetBlock).toContain("<Tooltip />");
    expect(targetBlock).toContain("<PromptModal />");
    expect(targetBlock).toContain('data-waylode-protected="true"');

    // Tooltip and PromptModal each sit inside a <svelte:boundary> wired to crash reporting.
    const boundaries = targetBlock.match(/<svelte:boundary\b[^>]*>[\s\S]*?<\/svelte:boundary>/g) ?? [];
    expect(boundaries.length).toBeGreaterThanOrEqual(2);
    expect(
      boundaries.some(
        (b) =>
          b.includes("<Tooltip />") &&
          b.includes('paneCrashes.report("popout-overlays", error)'),
      ),
    ).toBe(true);
    expect(
      boundaries.some(
        (b) => b.includes("<PromptModal />") && b.includes("onerror={handlePromptCrash}"),
      ),
    ).toBe(true);
    expect(source).toContain('paneCrashes.report("popout-prompt", error)');
    expect(source).toContain("cancelPrompt()");

    // PromptModal lives inside the protected wrapper.
    const protectedIdx = targetBlock.indexOf('data-waylode-protected="true"');
    const promptIdx = targetBlock.indexOf("<PromptModal />");
    expect(protectedIdx).toBeGreaterThan(-1);
    expect(promptIdx).toBeGreaterThan(protectedIdx);
  });

  it("does not mount overlays in App.svelte's popout branch so detached windows avoid duplicates", () => {
    const appSource = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
    const popoutElse = appSource.slice(appSource.lastIndexOf("{:else}"));
    expect(popoutElse).toContain("loadPopoutShell");
    expect(popoutElse).not.toContain("<ToastContainer");
    expect(popoutElse).not.toContain("<Tooltip");
    expect(popoutElse).not.toContain("<PromptModal");
  });

  it("withholds Continue in Mavi from detached terminal windows where MaviView is not mounted", () => {
    const terminalSource = readFileSync(new URL("./TerminalPanel.svelte", import.meta.url), "utf8");
    expect(terminalSource).toContain("parsePopoutQuery(window.location.search) !== null");
    expect(terminalSource).toContain('ctxTab.launcher === "claude" && !isPopoutWindow');
    const moveFn = terminalSource.slice(
      terminalSource.indexOf("async function moveTabToMavi"),
      terminalSource.indexOf("async function openWorktreeAgentPreset"),
    );
    expect(moveFn).toContain("if (isPopoutWindow)");
  });
});
