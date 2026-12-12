import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const popoutShellSource = readFileSync(
  new URL("./PopoutShell.svelte", import.meta.url),
  "utf8",
);
const diffViewerSource = readFileSync(
  new URL("./DiffViewer.svelte", import.meta.url),
  "utf8",
);
const terminalPanelSource = readFileSync(
  new URL("./TerminalPanel.svelte", import.meta.url),
  "utf8",
);
const popoutCapabilities = JSON.parse(
  readFileSync(
    new URL("../../../src-tauri/capabilities/popout.json", import.meta.url),
    "utf8",
  ),
) as { permissions: Array<string | { identifier: string }> };

describe("PopoutShell feature gating, nested popout hiding, and least-privilege ACLs", () => {
  it("loads featureStore and waits for featuresReady before mounting TerminalPanel", () => {
    expect(popoutShellSource).toContain("featureStore.load()");
    expect(popoutShellSource).toContain("popoutBlockedReason");
    expect(popoutShellSource).toContain("{:else if !featuresReady}");
    expect(popoutShellSource).toContain('data-testid="popout-features-loading"');
    expect(popoutShellSource).toContain("{:else if blockedReason}");
    expect(popoutShellSource).toContain('data-testid="popout-feature-disabled"');
    expect(popoutShellSource).toContain('data-testid="popout-close-btn"');
  });

  it("passes isPopout: true to DiffViewer and TerminalPanel and hides nested popout triggers", () => {
    expect(popoutShellSource).toContain("props={{ isPopout: true }}");
    expect(popoutShellSource).toContain("isPopout: true");
    expect(diffViewerSource).toMatch(/isPopout\s*=\s*false/);
    expect(diffViewerSource).toContain("{#if !isPopout}");
    expect(terminalPanelSource).toMatch(/isPopout\s*=\s*false/);
    expect(terminalPanelSource).toContain(
      'onPopout={isPopout ? undefined : () => void openPopoutWindow("terminal", repoPath)}',
    );
  });

  it("keeps popout.json least-privilege while granting close and required popout IPC commands", () => {
    const perms = new Set(
      popoutCapabilities.permissions.map((p) =>
        typeof p === "string" ? p : p.identifier,
      ),
    );
    for (const required of [
      "core:window:allow-close",
      "allow-cmd-features",
      "allow-cmd-terminal-grant-to-parent",
      "allow-cmd-terminal-set-split-child-grid",
      "allow-cmd-terminal-publish-split-groups",
      "allow-cmd-agent-peers",
      "allow-cmd-terminal-local-hostnames",
      "allow-cmd-peer-inbox-pending",
      "allow-cmd-peer-set-auto-wake",
      "allow-cmd-terminal-console-context",
      "allow-cmd-terminal-policy-preview",
      "allow-cmd-inspect-trusted-folder",
      "allow-cmd-grant-trusted-folder",
    ]) {
      expect(perms.has(required), `popout.json must grant ${required}`).toBe(true);
    }

    for (const forbidden of [
      "core:window:allow-create",
      "core:webview:allow-create-webview-window",
      "allow-cmd-open-popout-window",
      "autostart:default",
      "allow-cmd-mods-install",
      "allow-cmd-config-import",
      "allow-cmd-config-export",
    ]) {
      expect(perms.has(forbidden), `popout.json must NOT grant ${forbidden}`).toBe(
        false,
      );
    }
  });
});
