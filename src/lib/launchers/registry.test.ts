import { describe, expect, it, vi } from "vitest";
import {
  BUILTIN_LAUNCHERS,
  createLauncherRegistry,
  type LauncherDescriptor,
} from "./registry.svelte";

const CUSTOM_TERM: LauncherDescriptor = {
  id: "opencode",
  label: "OpenCode",
  isBuiltin: false,
  binary: "opencode",
  args: [],
  env: {},
  mode: "terminal",
  readyPattern: null,
  supportsTerminal: true,
  supportsMavi: false,
  supportsSsh: false,
  maviBackend: null,
  binaryFound: true,
  resolvedBinary: "/opt/homebrew/bin/opencode",
};

const CUSTOM_ACP: LauncherDescriptor = {
  id: "gemini-acp",
  label: "Gemini ACP",
  isBuiltin: false,
  binary: "gemini-acp",
  args: ["--stdio"],
  env: { NO_COLOR: "1" },
  mode: "acp",
  readyPattern: null,
  supportsTerminal: false,
  supportsMavi: true,
  supportsSsh: false,
  maviBackend: "acp",
  binaryFound: true,
  resolvedBinary: "/usr/local/bin/gemini-acp",
};

describe("launcherRegistry", () => {
  it("exposes built-in defaults before IPC loads", () => {
    const registry = createLauncherRegistry({ canUseIpc: () => false });
    expect(registry.terminalLaunchers.map((d) => d.id)).toEqual([
      "shell",
      "claude",
      "manvi",
      "codex",
      "grok",
      "agy",
    ]);
    expect(registry.maviLaunchers.map((d) => d.id)).toEqual(["claude", "codex", "agy"]);
    expect(registry.labelFor("claude")).toBe("Claude Code");
    expect(registry.labelFor("browser")).toBe("Browser");
    expect(registry.labelFor("file")).toBe("Files");
    expect(registry.iconFor("claude").mark).toBe("claude");
    expect(registry.iconFor("unknown-custom").icon).toBeTruthy();
  });

  it("loads catalog from backend and filters by terminal and Mavi capabilities", async () => {
    const fetchCatalog = vi.fn<() => Promise<LauncherDescriptor[]>>().mockResolvedValue([
      ...BUILTIN_LAUNCHERS,
      CUSTOM_TERM,
      CUSTOM_ACP,
    ]);
    const registry = createLauncherRegistry({
      canUseIpc: () => true,
      fetchCatalog,
      subscribe: async () => () => {},
    });

    await registry.init();
    expect(fetchCatalog).toHaveBeenCalledTimes(1);
    expect(registry.loaded).toBe(true);
    expect(registry.terminalLaunchers.map((d) => d.id)).toContain("opencode");
    expect(registry.terminalLaunchers.map((d) => d.id)).not.toContain("gemini-acp");
    expect(registry.maviLaunchers.map((d) => d.id)).toContain("gemini-acp");
    expect(registry.maviLaunchers.map((d) => d.id)).not.toContain("opencode");
    expect(registry.labelFor("opencode")).toBe("OpenCode");
    expect(registry.labelFor("gemini-acp")).toBe("Gemini ACP");
    expect(registry.iconFor("opencode").mark).toBeUndefined();
    expect(registry.iconFor("opencode").icon).toBeTruthy();
    registry.dispose();
  });

  it("reloads automatically when custom-launchers-changed fires", async () => {
    let emitChanged: (() => void) | null = null;
    const fetchCatalog = vi
      .fn<() => Promise<LauncherDescriptor[]>>()
      .mockResolvedValueOnce([...BUILTIN_LAUNCHERS])
      .mockResolvedValueOnce([...BUILTIN_LAUNCHERS, CUSTOM_ACP]);

    const unlisten = vi.fn();
    const registry = createLauncherRegistry({
      canUseIpc: () => true,
      fetchCatalog,
      subscribe: async (handler) => {
        emitChanged = handler;
        return unlisten;
      },
    });

    await registry.init();
    expect(registry.maviLaunchers.map((d) => d.id)).not.toContain("gemini-acp");

    expect(emitChanged).not.toBeNull();
    emitChanged!();
    await vi.waitFor(() => {
      expect(fetchCatalog).toHaveBeenCalledTimes(2);
    });
    expect(registry.maviLaunchers.map((d) => d.id)).toContain("gemini-acp");

    registry.dispose();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });
});
