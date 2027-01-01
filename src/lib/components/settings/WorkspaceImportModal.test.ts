// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";

const invokeMock = vi.fn();
vi.mock("../../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  applyWorkspaceImport,
  type ImportedMcpEntry,
  type WorkspaceImportApplyReceipt,
} from "../../settings/platformOps";
import {
  buildWorkspaceImportApplyRequest,
  detectMcpConflicts,
  mcpEntryKey,
  mcpStoredSummary,
} from "../../settings/workspaceImportWizard";
import WorkspaceImportModal from "./WorkspaceImportModal.svelte";

const source = readFileSync("src/lib/components/settings/WorkspaceImportModal.svelte", "utf8");

describe("WorkspaceImportModal", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("renders open modal and preserves dismissal, preview !error guard, and repo batch opening", () => {
    const { body } = render(WorkspaceImportModal, { props: { isOpen: true } });
    expect(body).toContain('data-testid="workspace-import-modal"');
    expect(body).toContain('data-testid="workspace-import-stepper"');

    // Guardrails: modalDismiss, preview !error guard, and importRun.open must stay intact.
    expect(source).toContain("const dismiss = modalDismiss(() => onClose?.());");
    expect(source).toMatch(/if\s*\(isOpen\s*&&\s*!preview\s*&&\s*!loading\s*&&\s*!error\)\s*void\s+scan\(\);/);
    expect(source).toContain("importRun.open(rowsToOpen, keepGroups");

    // Step 3 MCP selection controls and Step 4 receipt / alert rendering.
    expect(source).toContain('data-testid="import-mcp-select-all"');
    expect(source).toContain('data-testid="imported-mcp-row"');
    expect(source).toContain('data-testid="import-open-selected"');
    expect(source).toContain('data-testid="import-mcp-receipt"');
    expect(source).toContain("Refused MCP");
    expect(source).toContain("Skipped MCP");
  });

  it("selects discovered MCP servers, invokes cmd_workspace_import_apply, and summarizes imported and failed counts", async () => {
    const discovered: ImportedMcpEntry[] = [
      {
        name: "waylode",
        command: "waylode-mcp",
        args: ["--stdio"],
        source: "cursor",
        redacted: false,
      },
      {
        name: "unsafe-server",
        command: "npx; rm -rf /",
        args: [],
        source: "claude_code",
        redacted: false,
      },
    ];

    const selectedKeys = new Set(discovered.map(mcpEntryKey));
    const conflicts = detectMcpConflicts(discovered, selectedKeys, [], {});
    expect(conflicts.size).toBe(0);

    const request = buildWorkspaceImportApplyRequest([], discovered, {});
    expect(request.mcp_servers).toHaveLength(2);

    const receipt: WorkspaceImportApplyReceipt = {
      validated_repositories: [],
      missing_repositories: [],
      imported_mcp_servers: [
        {
          name: "waylode",
          command: "waylode-mcp",
          args: ["--stdio"],
          source: "cursor",
        },
      ],
      skipped_mcp_servers: [],
      failed_mcp_servers: [
        {
          name: "unsafe-server",
          source: "claude_code",
          error: "MCP server command 'npx; rm -rf /' contains disallowed whitespace or shell metacharacters.",
        },
      ],
    };
    invokeMock.mockResolvedValueOnce(receipt);

    const result = await applyWorkspaceImport(request);
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("cmd_workspace_import_apply", { request });
    expect(result.imported_mcp_servers).toHaveLength(1);
    expect(result.failed_mcp_servers).toHaveLength(1);
    expect(mcpStoredSummary(result.imported_mcp_servers)).toContain(
      "Stored 1 MCP server definition: waylode.",
    );
    expect(result.failed_mcp_servers[0]?.error).toContain("shell metacharacters");
  });
});
