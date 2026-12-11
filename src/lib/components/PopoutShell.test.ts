import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import DockHeader from "./DockHeader.svelte";
import { toastStore } from "../stores/toastStore";
import { openPopoutWithFeedback } from "../windowing/popout";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, "..", "..", "..");

const popoutShellSource = readFileSync(join(here, "PopoutShell.svelte"), "utf8");
const diffViewerSource = readFileSync(join(here, "DiffViewer.svelte"), "utf8");
const terminalPanelSource = readFileSync(join(here, "TerminalPanel.svelte"), "utf8");
const defaultCapabilities = JSON.parse(
  readFileSync(join(repoRoot, "src-tauri", "capabilities", "default.json"), "utf8"),
) as { permissions: string[] };
const popoutCapabilities = JSON.parse(
  readFileSync(join(repoRoot, "src-tauri", "capabilities", "popout.json"), "utf8"),
) as { permissions: string[] };

describe("PopoutShell detached surface & error reporting contracts", () => {
  beforeEach(() => {
    toastStore.clear();
  });

  it("passes detached: true through LazyView props for both DiffViewer and TerminalPanel", () => {
    const diffLazy = popoutShellSource.slice(
      popoutShellSource.indexOf("load={loadDiffViewer}"),
      popoutShellSource.indexOf("{:else}"),
    );
    const terminalLazy = popoutShellSource.slice(
      popoutShellSource.indexOf("load={loadTerminalPanel}"),
    );
    expect(diffLazy).toMatch(/props=\{\{\s*detached:\s*true\s*\}\}/);
    expect(terminalLazy).toContain("detached: true");
  });

  it("hides diff-popout-btn when detached and routes DiffViewer popouts through toast error reporting", () => {
    expect(diffViewerSource).toMatch(/let\s*\{\s*detached\s*=\s*false\s*\}.*\$props\(\)/);
    expect(diffViewerSource).toMatch(/\{#if !detached\}[\s\S]*?data-testid="diff-popout-btn"/);
    expect(diffViewerSource).not.toContain('void openPopoutWindow("diff"');

    const handlerStart = diffViewerSource.indexOf("async function handlePopout()");
    expect(handlerStart).toBeGreaterThan(-1);
    const handler = diffViewerSource.slice(handlerStart, handlerStart + 220);
    expect(handler).toContain('await openPopoutWithFeedback("diff", $currentRepoPath, (message) => toastStore.error(message))');
  });

  it("omits DockHeader onPopout when detached and routes TerminalPanel popouts through toast error reporting", () => {
    expect(terminalPanelSource).toContain("detached = false,");
    expect(terminalPanelSource).toContain("onPopout={detached ? undefined : handlePopout}");
    expect(terminalPanelSource).not.toContain('void openPopoutWindow("terminal"');

    const handlerStart = terminalPanelSource.indexOf("async function handlePopout()");
    expect(handlerStart).toBeGreaterThan(-1);
    const handler = terminalPanelSource.slice(handlerStart, handlerStart + 220);
    expect(handler).toContain('await openPopoutWithFeedback("terminal", repoPath, (message) => toastStore.error(message))');

    const baseProps = {
      section: "shell" as const,
      onSection: () => {},
      os: "linux" as const,
      repoName: "repo",
      repoPath: "/repo",
      sessionCountLabel: "",
      onToggleSessionList: () => {},
    };
    const detachedHeader = render(DockHeader, { props: { ...baseProps, onPopout: undefined } });
    expect(detachedHeader.body).not.toContain('data-testid="dock-popout-btn"');

    const attachedHeader = render(DockHeader, { props: { ...baseProps, onPopout: () => {} } });
    expect(attachedHeader.body).toContain('data-testid="dock-popout-btn"');
  });

  it("reports failed PopoutOpenResult values to toastStore with reason or fallback", async () => {
    const diffFail = await openPopoutWithFeedback(
      "diff",
      "/work/app",
      (message) => toastStore.error(message),
      {
        tauri: true,
        baseHref: "http://localhost:1420/",
        createWebviewWindow: () => {
          throw new Error("denied by capability");
        },
      },
    );
    expect(diffFail.opened).toBe(false);
    expect(get(toastStore)).toMatchObject([
      { kind: "error", message: "denied by capability" },
    ]);

    toastStore.clear();
    const terminalFail = await openPopoutWithFeedback(
      "terminal",
      "/work/app",
      (message) => toastStore.error(message),
      {
        tauri: true,
        baseHref: "http://localhost:1420/",
        createWebviewWindow: () => {
          throw new Error("");
        },
      },
    );
    expect(terminalFail.opened).toBe(false);
    expect(get(toastStore)).toMatchObject([
      { kind: "error", message: "Couldn't open the detached terminal window." },
    ]);
  });

  it("grants main window lookup/focus/reveal permissions while keeping popout windows least-privilege", () => {
    expect(defaultCapabilities.permissions).toContain("core:window:allow-get-all-windows");
    expect(defaultCapabilities.permissions).toContain("core:window:allow-set-focus");
    expect(defaultCapabilities.permissions).toContain("core:window:allow-unminimize");
    expect(defaultCapabilities.permissions).toContain("core:window:allow-show");

    for (const forbidden of [
      "core:window:allow-create",
      "core:webview:allow-create-webview-window",
      "core:window:allow-get-all-windows",
      "core:window:allow-set-focus",
      "core:window:allow-unminimize",
      "core:window:allow-show",
    ]) {
      expect(popoutCapabilities.permissions).not.toContain(forbidden);
    }
  });
});
