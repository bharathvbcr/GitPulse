import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  applyWorkspaceImport,
  exportDiagnosticsBundle,
  listCustomLaunchers,
  planWorkspaceImport,
  previewWorkspaceImport,
  saveCustomLaunchers,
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

    await planWorkspaceImport({
      mcp_servers: [{ name: "github", command: "npx", args: ["-y", "github-mcp"], source: "cursor" }],
      targets: ["waylode", "claude_code", "codex"],
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_workspace_import_plan", {
      request: {
        mcp_servers: [{ name: "github", command: "npx", args: ["-y", "github-mcp"], source: "cursor" }],
        targets: ["waylode", "claude_code", "codex"],
      },
    });

    await applyWorkspaceImport({
      mcp_servers: [{ name: "github", command: "npx", args: ["-y", "github-mcp"], source: "cursor" }],
      targets: ["claude_code"],
      resolutions: [
        {
          target: "claude_code",
          server_name: "github",
          source: "cursor",
          resolution: "rename",
          rename_to: "github-cursor",
        },
      ],
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_workspace_import_apply", {
      request: {
        mcp_servers: [{ name: "github", command: "npx", args: ["-y", "github-mcp"], source: "cursor" }],
        targets: ["claude_code"],
        resolutions: [
          {
            target: "claude_code",
            server_name: "github",
            source: "cursor",
            resolution: "rename",
            rename_to: "github-cursor",
          },
        ],
      },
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
