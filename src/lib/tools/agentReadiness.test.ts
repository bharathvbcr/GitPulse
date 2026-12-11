import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import {
  AGENT_READINESS_CHANGED_EVENT,
  hostReadinessForLauncher,
  isLauncherInstalled,
  isMachineReady,
  probeTone,
  readinessLabel,
  readinessSummaryText,
  type AgentReadinessSnapshot,
} from "./agentReadiness";
import { createAgentReadinessStore } from "../stores/agentReadinessStore";

function makeSnapshot(over: Partial<AgentReadinessSnapshot> = {}): AgentReadinessSnapshot {
  return {
    checked_at_ms: 1700000000000,
    overall: "not_configured",
    machine_ready: false,
    hosts: [
      {
        key: "claude",
        label: "Claude Code",
        program: "claude",
        installed: true,
        resolved_path: "/usr/local/bin/claude",
        mcp_supported: true,
        mcp_registered: false,
        launcher_kind: "claude",
        install_hint: "npm install -g @anthropic-ai/claude-code",
      },
      {
        key: "codex",
        label: "Codex",
        program: "codex",
        installed: false,
        resolved_path: null,
        mcp_supported: true,
        mcp_registered: false,
        launcher_kind: "codex",
        install_hint: "npm install -g @openai/codex",
      },
    ],
    connect_plan: {
      available: true,
      reason: "",
      mcp_path: "/Applications/Waylode.app/Contents/MacOS/waylode-mcp",
      hook_path: "/Applications/Waylode.app/Contents/MacOS/waylode-hook",
      agents_found: ["claude"],
      agent_commands: [],
      actions: [
        {
          id: "link:waylode-mcp",
          kind: "link",
          agent: null,
          title: "Link waylode-mcp into ~/.local/bin",
          target: "/Users/me/.local/bin/waylode-mcp",
          state: "todo",
          detail: "Would link into ~/.local/bin.",
          commands: [],
        },
      ],
    },
    probes: {
      path_probe: {
        status: "warn",
        summary: "~/.local/bin is not on your login-shell PATH",
        detail: "Add ~/.local/bin to your shell profile.",
        remediation_commands: ['export PATH="$HOME/.local/bin:$PATH"'],
        local_bin_on_path: false,
        shadowing_binaries: [],
        shell_name: "zsh",
      },
      mcp_probe: {
        status: "pass",
        summary: "waylode-mcp stdio handshake passed",
        detail: "waylode-mcp 0.2.0 (protocol 2025-03-26)",
        remediation_commands: [],
      },
    },
    repo_integration: null,
    ...over,
  };
}

describe("agentReadiness helpers", () => {
  it("maps launcher kinds to host readiness and avoids false negatives before load", () => {
    expect(isLauncherInstalled(null, "claude")).toBeNull();
    const snap = makeSnapshot();
    expect(isLauncherInstalled(snap, "claude")).toBe(true);
    expect(isLauncherInstalled(snap, "codex")).toBe(false);
    expect(isLauncherInstalled(snap, "shell")).toBeNull();
    expect(hostReadinessForLauncher(snap, "codex")?.label).toBe("Codex");
  });

  it("reports machine readiness, summary text, and probe tones accurately", () => {
    const notReady = makeSnapshot();
    expect(isMachineReady(notReady)).toBe(false);
    expect(readinessLabel(notReady.overall)).toBe("Not connected");
    expect(readinessSummaryText(notReady)).toContain("1 machine-wide setup step remaining");

    const ready = makeSnapshot({
      overall: "ready",
      machine_ready: true,
      connect_plan: {
        ...notReady.connect_plan,
        actions: [{ ...notReady.connect_plan.actions[0], state: "done" }],
      },
      probes: {
        ...notReady.probes,
        path_probe: { ...notReady.probes.path_probe, status: "pass", local_bin_on_path: true },
      },
    });
    expect(isMachineReady(ready)).toBe(true);
    expect(readinessLabel(ready.overall)).toBe("Ready");
    expect(readinessSummaryText(ready)).toContain("Connected and verified");
    expect(probeTone("pass")).toBe("ok");
    expect(probeTone("warn")).toBe("warn");
    expect(probeTone("error")).toBe("danger");
  });
});

describe("agentReadinessStore synchronization", () => {
  it("synchronizes across surfaces via backend readiness update events", async () => {
    let listener: ((payload: AgentReadinessSnapshot) => void) | null = null;
    const unlisten = vi.fn();
    const initial = makeSnapshot();
    const ready = makeSnapshot({ overall: "ready", machine_ready: true });

    const store = createAgentReadinessStore({
      getStatus: vi.fn().mockResolvedValue(initial),
      applyStage1: vi.fn().mockResolvedValue({ results: [], snapshot: ready }),
      listenEvent: vi.fn(async (event, handler) => {
        expect(event).toBe(AGENT_READINESS_CHANGED_EVENT);
        listener = handler;
        return unlisten;
      }),
      readSkip: () => false,
      writeSkip: vi.fn(),
    });

    await store.ensureLoaded("/repo/app");
    expect(get(store).snapshot?.machine_ready).toBe(false);

    // Simulate a backend broadcast triggered from another surface (e.g. Settings).
    listener?.(ready);
    expect(get(store).snapshot?.machine_ready).toBe(true);
    expect(get(store).snapshot?.overall).toBe("ready");

    store.dispose();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });

  it("tracks drawer focusHost and ProductTour explicit skip state", () => {
    const writes: boolean[] = [];
    const store = createAgentReadinessStore({
      getStatus: vi.fn().mockResolvedValue(makeSnapshot()),
      applyStage1: vi.fn(),
      listenEvent: vi.fn().mockResolvedValue(() => {}),
      readSkip: () => false,
      writeSkip: (v) => writes.push(v),
    });

    store.openDrawer("codex");
    expect(get(store).drawerOpen).toBe(true);
    expect(get(store).drawerFocusHost).toBe("codex");
    store.closeDrawer();
    expect(get(store).drawerOpen).toBe(false);
    expect(get(store).drawerFocusHost).toBeNull();

    store.skipTourAgentsSetup();
    expect(get(store).tourSkipped).toBe(true);
    expect(writes).toEqual([true]);

    store.clearTourAgentsSkip();
    expect(get(store).tourSkipped).toBe(false);
    expect(writes).toEqual([true, false]);
  });
});

describe("unified readiness UI contracts", () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const read = (rel: string) => readFileSync(join(here, "..", rel), "utf8");

  it("compiles AgentReadinessPanel and AgentReadinessDrawer cleanly", () => {
    for (const file of ["AgentReadinessPanel.svelte", "AgentReadinessDrawer.svelte"]) {
      const source = read(`components/${file}`);
      const compiled = compile(source, { filename: file, generate: "server" });
      expect(compiled.js.code.length).toBeGreaterThan(0);
    }
  });

  it("enforces strict separation of Stage 1 and Stage 2 consent", () => {
    const panel = read("components/AgentReadinessPanel.svelte");
    expect(panel).toContain("Stage 1");
    expect(panel).toContain("Stage 2");
    expect(panel).toContain("await askConfirm(");
    expect(panel).toContain("connectConfirmText(plan)");
    expect(panel).toContain("<AgentIntegrationPanel");
    expect(panel).not.toContain("window.confirm");
    expect(panel).not.toContain("applyDevmapIntegration");
  });

  it("mounts the shared readiness component across all four surfaces", () => {
    expect(read("components/onboarding/ProductTour.svelte")).toContain("<AgentReadinessPanel");
    expect(read("components/onboarding/ProductTour.svelte")).toContain(
      "$agentReadinessStore.snapshot?.machine_ready === true || $agentReadinessStore.tourSkipped",
    );
    expect(read("components/onboarding/SetupWizard.svelte")).toContain("<AgentReadinessPanel");
    expect(read("components/SettingsModal.svelte")).toContain("<AgentReadinessPanel");
    expect(read("components/TerminalPanel.svelte")).toContain("<AgentReadinessDrawer");
    expect(read("components/TerminalPanel.svelte")).toContain("agentReadinessStore.openDrawer(kind)");
  });
});
