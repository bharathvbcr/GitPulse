import { readFileSync } from "node:fs";
import { render } from "svelte/server";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));
vi.mock("../../ipc/invoke", () => ({
  invoke: vi.fn(async () => []),
  readIpcError: vi.fn(() => null),
}));

import MaviNewThread from "./MaviNewThread.svelte";

const source = readFileSync(new URL("./MaviNewThread.svelte", import.meta.url), "utf8");

describe("MaviNewThread backend switcher and trust recovery", () => {
  it("renders the default agent pill and supports initialAgent codex and acp", () => {
    const codexHtml = render(MaviNewThread, {
      props: {
        onStarted: vi.fn(),
        initialAgent: "codex",
        prefill: "Find and fix failing tests",
      },
    }).body;
    expect(codexHtml).toContain("Codex");
    expect(codexHtml).toContain("Find and fix failing tests");
    expect(codexHtml).toContain('data-testid="mavi-start-mode-pill"');

    const acpHtml = render(MaviNewThread, {
      props: {
        onStarted: vi.fn(),
        initialAgent: "acp",
        prefill: "Check repository status",
      },
    }).body;
    expect(acpHtml).toContain("ACP");
    expect(acpHtml).toContain("Check repository status");
    expect(acpHtml).toContain('data-testid="mavi-start-mode-pill"');
  });

  it("wires custom ACP launcher loading, backend forwarding, SSH guard, trust recovery, and missing CLI switch-agent action", () => {
    // Requirement 3 & 4: loads ACP profiles via cmd_custom_launchers_list helper and exposes all backends
    expect(source).toContain('import { listCustomLaunchers, type CustomLauncherProfile } from "../../settings/platformOps";');
    expect(source).toContain('filter((p) => p.mode === "acp")');
    expect(source).toContain('switchAgent("claude")');
    expect(source).toContain('switchAgent("codex")');
    expect(source).toContain('switchAgent("agy")');
    expect(source).toContain('switchAgent("acp", profile.id)');

    // Requirement 1: forwards backend and launcherId into maviStore.create()
    expect(source).toContain("backend: agent,");
    expect(source).toContain('launcherId: agent === "acp" ? selectedLauncherId || undefined : undefined,');

    // Constraint: SSH disabled for non-Claude runtimes (codex, acp, agy)
    expect(source).toContain('disabled={agent !== "claude"}');
    expect(source).toContain('if (nextAgent !== "claude") {\n      where = "local";\n    }');

    // Requirement 5 & 6: classifies launch errors with readIpcError, offers Trust this repository + auto-retry, and Switch agent
    expect(source).toContain("classifyMaviLaunchError(e, attemptedRepoPath)");
    expect(source).toContain('launchError?.kind === "repository_trust_required"');
    expect(source).toContain('data-testid="mavi-trust-recovery-banner"');
    expect(source).toContain('data-testid="mavi-trust-repository"');
    expect(source).toContain("Trust this repository");
    expect(source).toContain("requestRepositoryTrust(targetPath");
    expect(source).toContain("await start();");

    // Acceptance criterion 5: missing CLI banner offers Switch agent button
    expect(source).toContain('launchError?.kind === "missing_cli"');
    expect(source).toContain('data-testid="mavi-missing-cli-banner"');
    expect(source).toContain('data-testid="mavi-switch-agent"');
    expect(source).toContain("Switch agent");
  });
});
