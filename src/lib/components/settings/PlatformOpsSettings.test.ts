import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import WorkspaceImportModal from "./WorkspaceImportModal.svelte";
import CustomLaunchersEditor from "./CustomLaunchersEditor.svelte";
import DiagnosticsBundleCard from "./DiagnosticsBundleCard.svelte";
import {
  applyImportedMcpServers,
  type ImportedMcpEntry,
  type McpImportReceipt,
  type WorkspaceImportPreview,
} from "../../settings/platformOps";
import { importSummary, importTabGroups, tabGroups, type ImportIO } from "../../workbench/workspaceImport";
import type { Workspace } from "../../workbench/client";

vi.mock("../../ipc/invoke", () => ({
  invoke: vi.fn(),
}));

import { invoke } from "../../ipc/invoke";

const samplePreview: WorkspaceImportPreview = {
  scanned_sources: [
    "~/.config/Code/User/globalStorage/storage.json",
    "~/.gitkraken/profiles/work/config",
    "~/.cursor/mcp.json",
    "~/.claude.json",
  ],
  repositories: [
    {
      path: "/Users/dev/code/repo-a",
      name: "Alpha",
      source: "vscode",
      sources: ["vscode", "claude_code"],
      group: "team",
      exists: true,
    },
    {
      path: "/Users/dev/code/repo-b",
      name: "repo-b",
      source: "vscode",
      sources: ["vscode", "gitkraken"],
      group: "team",
      exists: true,
    },
    {
      path: "/Users/dev/code/missing-repo",
      name: "missing-repo",
      source: "gitkraken",
      sources: ["gitkraken"],
      group: "Work",
      exists: false,
    },
  ],
  mcp_servers: [
    {
      name: "waylode",
      command: "waylode-mcp",
      args: ["--stdio"],
      source: "cursor",
      has_redacted_secrets: false,
      omitted_env_keys: ["API_KEY"],
    },
    {
      name: "devmap",
      command: "devmap",
      args: ["mcp"],
      source: "claude_code",
      has_redacted_secrets: false,
      omitted_env_keys: [],
    },
    {
      name: "secret-srv",
      command: "node",
      args: ["--token=sk-proj… (31 chars)"],
      source: "claude_code",
      has_redacted_secrets: true,
      omitted_env_keys: [],
    },
  ],
  warnings: [],
};

describe("Settings Wave-3 Platform Ops & Custom Launchers UI", () => {
  it("renders WorkspaceImportModal when open", () => {
    expect(render(WorkspaceImportModal, { props: { isOpen: false } }).body).not.toContain(
      'data-testid="workspace-import-modal"',
    );
    const { body } = render(WorkspaceImportModal, { props: { isOpen: true } });
    expect(body).toContain('data-testid="workspace-import-modal"');
    expect(body).toContain("Import from Cursor / VS Code / GitKraken");
    expect(body).toContain('data-testid="workspace-import-scan-btn"');
  });

  it("renders overlapping multi-source previews with merged sources, groups, missing disabled state, and MCP actions", () => {
    const { body } = render(WorkspaceImportModal, {
      props: { isOpen: true, initialPreview: samplePreview },
    });

    expect(body).toContain("Discovered Repositories (3)");
    expect(body).toContain("Open selected (2)");
    expect(body).toContain("Import groups as workspaces");
    expect(body).toContain("Alpha");
    expect(body).toContain("claude_code");
    expect(body).toContain("gitkraken");
    expect(body).toContain('data-testid="imported-repo-group"');
    expect(body).toContain("team");
    expect(body).toContain("Missing");

    expect(body).toContain("Discovered MCP Servers (3)");
    expect(body).toContain("Import selected MCP (2)");
    expect(body).toContain('data-testid="mcp-redacted-warning"');
    expect(body).toContain('data-testid="import-mcp-row-btn"');
    expect(body).toContain("waylode-mcp --stdio");
    expect(body).toContain("redacted");
  });

  it("keys repository rows by source:path so overlapping paths from distinct sources do not throw", () => {
    const overlappingRaw: WorkspaceImportPreview = {
      scanned_sources: [],
      repositories: [
        {
          path: "/Users/dev/code/shared",
          name: "shared",
          source: "vscode",
          sources: ["vscode"],
          group: "team",
          exists: true,
        },
        {
          path: "/Users/dev/code/shared",
          name: "shared",
          source: "claude_code",
          sources: ["claude_code"],
          group: null,
          exists: true,
        },
      ],
      mcp_servers: [],
      warnings: [],
    };
    const { body } = render(WorkspaceImportModal, {
      props: { isOpen: true, initialPreview: overlappingRaw },
    });
    expect(body).toContain("Discovered Repositories (2)");
  });

  it("creates workspaces from discovered repository groups and skips missing repos", async () => {
    const existingOnly = samplePreview.repositories.filter((r) => r.exists);
    const plans = tabGroups(existingOnly);
    expect(plans).toEqual([
      {
        name: "team",
        color: "",
        paths: ["/Users/dev/code/repo-a", "/Users/dev/code/repo-b"],
      },
    ]);

    const created: Record<string, unknown>[] = [];
    const io: ImportIO = {
      register: async (path) => ({
        id: `id:${path}`,
        revision: 1,
        updated_at: 1,
        name: path.split("/").pop() ?? path,
        identity_key: `local:${path}/.git`,
        remote_url: null,
      }),
      put: async (input) => {
        created.push(input);
        return {
          ...(input as unknown as Workspace),
          revision: 1,
          updated_at: 1,
        };
      },
    };

    const report = await importTabGroups(plans, [], io);
    expect(report.created).toEqual([{ name: "team", repositories: 2 }]);
    expect(report.failed).toEqual([]);
    expect(importSummary(report)).toBe("Created 1 workspace.");
    expect(created).toHaveLength(1);
    expect(created[0].repository_ids).toEqual([
      "id:/Users/dev/code/repo-a",
      "id:/Users/dev/code/repo-b",
    ]);
  });

  it("invokes cmd_workspace_import_apply_mcp and returns structured MCP import receipt", async () => {
    const mockReceipt: McpImportReceipt = {
      config_path: "/home/dev/.config/waylode/mcp-servers.json",
      saved: [samplePreview.mcp_servers[0], samplePreview.mcp_servers[1]],
      skipped: [],
      rejected: [
        {
          name: "secret-srv",
          source: "claude_code",
          reason:
            "Contains redacted secret placeholder; configure credentials via environment variables manually.",
        },
      ],
      warnings: ["MCP server 'waylode' requires manual environment setup (API_KEY)."],
    };
    const mockedInvoke = vi.mocked(invoke);
    mockedInvoke.mockResolvedValueOnce(mockReceipt);

    const entries: ImportedMcpEntry[] = samplePreview.mcp_servers;
    const receipt = await applyImportedMcpServers(entries);

    expect(mockedInvoke).toHaveBeenCalledWith("cmd_workspace_import_apply_mcp", { entries });
    expect(receipt.saved).toHaveLength(2);
    expect(receipt.rejected).toHaveLength(1);
    expect(receipt.warnings[0]).toContain("API_KEY");
  });

  it("renders CustomLaunchersEditor for tools.json profiles", () => {
    const { body } = render(CustomLaunchersEditor, { props: { active: false } });
    expect(body).toContain('data-testid="custom-launchers-editor"');
    expect(body).toContain('data-testid="launcher-id-input"');
    expect(body).toContain('data-testid="launcher-binary-input"');
    expect(body).toContain('data-testid="custom-launchers-save-btn"');
  });

  it("renders 1-click Redacted Diagnostics Bundle exporter", () => {
    const { body } = render(DiagnosticsBundleCard, { props: { compact: false } });
    expect(body).toContain('data-testid="diagnostics-bundle-card"');
    expect(body).toContain('data-testid="export-diagnostics-bundle-btn"');
    expect(body).toContain("dc-redact");
  });
});
