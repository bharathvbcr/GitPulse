import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import DockHeader from "./DockHeader.svelte";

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

  it("hides diff-popout-btn when detached and reports failed PopoutOpenResult via toastStore", () => {
    expect(diffViewerSource).toMatch(/let\s*\{\s*detached\s*=\s*false\s*\}.*\$props\(\)/);
    expect(diffViewerSource).toMatch(/\{#if !detached\}[\s\S]*?data-testid="diff-popout-btn"/);
    expect(diffViewerSource).not.toContain('void openPopoutWindow("diff"');

    const handlerStart = diffViewerSource.indexOf("async function handlePopout()");
    expect(handlerStart).toBeGreaterThan(-1);
    const handler = diffViewerSource.slice(handlerStart, handlerStart + 320);
    expect(handler).toContain('await openPopoutWindow("diff", $currentRepoPath)');
    expect(handler).toContain("if (!result.opened)");
    expect(handler).toContain("toastStore.error(");
  });

  it("omits DockHeader onPopout when detached and reports failed PopoutOpenResult via toastStore", () => {
    expect(terminalPanelSource).toContain("detached = false,");
    expect(terminalPanelSource).toContain("onPopout={detached ? undefined : handlePopout}");
    expect(terminalPanelSource).not.toContain('void openPopoutWindow("terminal"');

    const handlerStart = terminalPanelSource.indexOf("async function handlePopout()");
    expect(handlerStart).toBeGreaterThan(-1);
    const handler = terminalPanelSource.slice(handlerStart, handlerStart + 320);
    expect(handler).toContain('await openPopoutWindow("terminal", repoPath)');
    expect(handler).toContain("if (!result.opened)");
    expect(handler).toContain("toastStore.error(");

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

  it("grants main window focus/reveal permissions while keeping popout windows least-privilege", () => {
    expect(defaultCapabilities.permissions).toContain("core:window:allow-set-focus");
    expect(defaultCapabilities.permissions).toContain("core:window:allow-unminimize");
    expect(defaultCapabilities.permissions).toContain("core:window:allow-show");

    expect(popoutCapabilities.permissions).not.toContain("core:window:allow-create");
    expect(popoutCapabilities.permissions).not.toContain("core:webview:allow-create-webview-window");
  });
});
