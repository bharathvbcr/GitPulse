import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  exportDiagnosticsBundle,
  listCustomLaunchers,
  notifyCustomLaunchersUpdated,
  onCustomLaunchersUpdated,
  previewWorkspaceImport,
  saveCustomLaunchers,
  validateCustomLauncherEnvKey,
  validateCustomLauncherProfile,
} from "./platformOps";
import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "../windowing/popout";

describe("settings/platformOps & windowing/popout", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("validates custom launcher profiles against unsafe binary paths and slugs", () => {
    expect(
      validateCustomLauncherProfile({
        id: "opencode",
        label: "OpenCode",
        binary: "/usr/local/bin/opencode",
        args: ["--json"],
        env: {},
        mode: "acp",
        ready_pattern: null,
      }),
    ).toBeNull();

    expect(
      validateCustomLauncherProfile({
        id: "bad slug!",
        label: "Bad",
        binary: "opencode",
        args: [],
        env: {},
        mode: "terminal",
        ready_pattern: null,
      }),
    ).toMatch(/ID/);

    expect(
      validateCustomLauncherProfile({
        id: "ok-id",
        label: "Inject",
        binary: "opencode; rm -rf /",
        args: [],
        env: {},
        mode: "terminal",
        ready_pattern: null,
      }),
    ).toMatch(/metacharacters/);

    expect(
      validateCustomLauncherProfile({
        id: "claude",
        label: "Built-in",
        binary: "claude",
        args: [],
        env: {},
        mode: "terminal",
        ready_pattern: null,
      }),
    ).toMatch(/built-in/i);

    expect(
      validateCustomLauncherProfile({
        id: "dash-bin",
        label: "Dash",
        binary: "-rf",
        args: [],
        env: {},
        mode: "terminal",
        ready_pattern: null,
      }),
    ).toMatch(/begin with '-'/);

    expect(
      validateCustomLauncherProfile({
        id: "bad-env",
        label: "Bad Env",
        binary: "opencode",
        args: [],
        env: { LD_PRELOAD: "/tmp/evil.so" },
        mode: "terminal",
        ready_pattern: null,
      }),
    ).toMatch(/protected environment variable/i);

    expect(validateCustomLauncherEnvKey("OPENAI_API_KEY")).toBeNull();
    expect(validateCustomLauncherEnvKey("LD_LIBRARY_PATH")).toMatch(/protected/i);
    expect(validateCustomLauncherEnvKey("DYLD_INSERT_LIBRARIES")).toMatch(/protected/i);
    expect(validateCustomLauncherEnvKey("GIT_SSH_COMMAND")).toMatch(/protected/i);
    expect(validateCustomLauncherEnvKey("BASH_ENV")).toMatch(/protected/i);
    expect(validateCustomLauncherEnvKey("1INVALID")).toMatch(/Invalid environment variable/);
  });

  it("dispatches and unsubscribes custom launcher update events safely", () => {
    // In Node without window, both helpers are safe no-ops.
    const unsubNode = onCustomLaunchersUpdated(() => {});
    notifyCustomLaunchersUpdated([]);
    unsubNode();

    const target = new EventTarget();
    vi.stubGlobal("window", target);
    try {
      let calls = 0;
      const unsub = onCustomLaunchersUpdated(() => {
        calls += 1;
      });
      notifyCustomLaunchersUpdated();
      expect(calls).toBe(1);
      unsub();
      notifyCustomLaunchersUpdated();
      expect(calls).toBe(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("invokes custom launchers, workspace importer, and diagnostics bundle commands", async () => {
    invokeMock.mockResolvedValue([]);
    await listCustomLaunchers();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_custom_launchers_list");

    await saveCustomLaunchers([]);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_custom_launchers_save", { profiles: [] });

    await previewWorkspaceImport("cursor", "/tmp/ws.code-workspace");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_workspace_import_preview", {
      sourceKind: "cursor",
      customPath: "/tmp/ws.code-workspace",
    });

    await exportDiagnosticsBundle("/repo", null);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_export_diagnostics_bundle", {
      repoPath: "/repo",
      outputPath: null,
    });
  });

  it("parses, builds, and opens popouts cleanly in Tauri and non-Tauri environments", async () => {
    expect(parsePopoutQuery("?popout=diff&repo=%2Fcode%2Fapp")).toEqual({
      kind: "diff",
      repoPath: "/code/app",
    });
    expect(parsePopoutQuery("?popout=terminal")).toEqual({
      kind: "terminal",
      repoPath: null,
    });
    expect(parsePopoutQuery("?popout=unknown")).toBeNull();

    const url = buildPopoutUrl("diff", "/code/app", "http://localhost:1420/");
    expect(url).toBe("http://localhost:1420/?popout=diff&repo=%2Fcode%2Fapp");
    expect(popoutWindowTitle("terminal", "/code/app")).toBe("Waylode Terminal — app");

    const createWebviewWindow = vi.fn().mockResolvedValue(undefined);
    const tauriRes = await openPopoutWindow("diff", "/code/app", {
      tauri: true,
      createWebviewWindow,
      baseHref: "http://localhost:1420/",
    });
    expect(tauriRes.opened).toBe(true);
    expect(tauriRes.mode).toBe("tauri");
    expect(createWebviewWindow).toHaveBeenCalledTimes(1);

    const openBrowserWindow = vi.fn().mockReturnValue({});
    const browserRes = await openPopoutWindow("terminal", "/code/app", {
      tauri: false,
      openBrowserWindow,
      baseHref: "http://localhost:1420/",
    });
    expect(browserRes.opened).toBe(true);
    expect(browserRes.mode).toBe("browser");
  });
});
