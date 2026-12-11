import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";

const read = (rel: string) => readFileSync(resolve(process.cwd(), rel), "utf8");

describe("Custom launchers end-to-end wiring contracts", () => {
  it("preserves the exact 6 built-in Launcher variants in src/lib/terminal/tabs.ts", () => {
    const tabsSource = read("src/lib/terminal/tabs.ts");
    const match = tabsSource.match(/export type Launcher\s*=\s*([^;]+);/);
    expect(match).not.toBeNull();
    const variants = [...match![1].matchAll(/"([a-z]+)"/g)].map((m) => m[1]);
    expect(variants).toEqual(["shell", "claude", "manvi", "codex", "grok", "agy"]);
  });

  it("wires custom terminal launchers into TerminalPanel, TerminalPillMenu, and TerminalSession", () => {
    const panel = read("src/lib/components/TerminalPanel.svelte");
    expect(panel).toContain("listCustomLaunchers");
    expect(panel).toContain("onCustomLaunchersUpdated");
    expect(panel).toContain('data-testid="terminal-launcher-custom-heading"');
    expect(panel).toContain('data-testid="terminal-launcher-custom-option"');
    expect(panel).toContain("customLauncherId={tab.customLauncherId}");

    const pill = read("src/lib/components/TerminalPillMenu.svelte");
    expect(pill).toContain("listCustomLaunchers");
    expect(pill).toContain("onCustomLaunchersUpdated");
    expect(pill).toContain('data-testid="terminal-pill-custom-launcher"');
    expect(pill).toContain("customLauncherId: profile.id");

    const session = read("src/lib/components/TerminalSession.svelte");
    expect(session).toContain("customLauncherId?: string");
    expect(session).toContain("customLauncherId: customLauncherId ?? null");
    expect(session).toContain('if (launcher !== "shell" || customLauncherId) return false');
  });

  it("wires custom ACP launchers into MaviNewThread with local-only target guard", () => {
    const maviNew = read("src/lib/components/mavi/MaviNewThread.svelte");
    expect(maviNew).toContain("listCustomLaunchers");
    expect(maviNew).toContain("onCustomLaunchersUpdated");
    expect(maviNew).toContain('p.mode === "acp"');
    expect(maviNew).toContain('data-testid="mavi-acp-launchers"');
    expect(maviNew).toContain("ACP custom launchers require a local repository");
    expect(maviNew).toContain('backend: "acp"');
    expect(maviNew).toContain("launcherId: activeAcpLauncher.id");
  });

  it("enforces security validation and emits update notifications from CustomLaunchersEditor", () => {
    const editor = read("src/lib/components/settings/CustomLaunchersEditor.svelte");
    expect(editor).toContain("notifyCustomLaunchersUpdated");
    expect(editor).toContain("validateCustomLauncherEnvKey");
    expect(editor).toContain('data-testid="custom-launcher-edit-card"');
    expect(editor).toContain('data-testid="edit-add-env-btn"');
    expect(editor).toContain('data-testid="draft-add-env-btn"');
  });
});
