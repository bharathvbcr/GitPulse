/**
 * Contract tests for PopoutShell feature-gate enforcement and nested popout
 * suppression. PopoutShell must wait for featureStore.load() before mounting
 * TerminalPanel, render an unavailable notice when `hide:terminal` is active,
 * and pass `allowPopout: false` so detached windows cannot spawn recursive
 * popouts.
 */
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const dir = dirname(fileURLToPath(import.meta.url));
const read = (name: string) => readFileSync(join(dir, name), "utf8");

describe("PopoutShell feature gating and nested popout suppression", () => {
  const shell = read("PopoutShell.svelte");
  const diffViewer = read("DiffViewer.svelte");
  const terminalPanel = read("TerminalPanel.svelte");

  it("loads featureStore and gates TerminalPanel on featuresReady and hide:terminal", () => {
    expect(shell).toContain("featureStore.load()");
    expect(shell).toContain('$featureStore.loaded || $featureStore.error !== null');
    expect(shell).toContain('elementHidden("terminal", $featureStore.disabled)');
    expect(shell).toContain('data-testid="popout-loading"');
    expect(shell).toContain('data-testid="popout-terminal-unavailable"');

    // TerminalPanel must only appear in the branch after both !featuresReady and terminalHidden.
    const loadingIdx = shell.indexOf("{:else if !featuresReady}");
    const hiddenIdx = shell.indexOf("{:else if terminalHidden}");
    const terminalMountIdx = shell.indexOf("load={loadTerminalPanel}");
    expect(loadingIdx).toBeGreaterThan(-1);
    expect(hiddenIdx).toBeGreaterThan(loadingIdx);
    expect(terminalMountIdx).toBeGreaterThan(hiddenIdx);
  });

  it("disables nested popout triggers in both detached DiffViewer and TerminalPanel", () => {
    const allowPopoutMatches = shell.match(/allowPopout:\s*false/g) ?? [];
    expect(allowPopoutMatches).toHaveLength(2);

    expect(diffViewer).toContain("allowPopout = true");
    expect(diffViewer).toContain("{#if allowPopout}");
    expect(diffViewer).toContain('data-testid="diff-popout-btn"');

    expect(terminalPanel).toContain("allowPopout = true");
    expect(terminalPanel).toContain(
      'onPopout={allowPopout ? () => void openPopoutWindow("terminal", repoPath) : undefined}',
    );
  });
});
