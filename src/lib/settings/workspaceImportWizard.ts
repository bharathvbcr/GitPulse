// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type {
  BatchRepoImportItem,
  ImportedMcpEntry,
  McpConflictPolicy,
  McpImportItem,
  WorkspaceImportApplyRequest,
} from "./platformOps";
import type { ImportRow } from "./workspaceImportRun";

export type WizardStep = 1 | 2 | 3 | 4;

export interface WizardStepMeta {
  step: WizardStep;
  label: string;
  heading: string;
}

export const WIZARD_STEPS: readonly WizardStepMeta[] = [
  { step: 1, label: "Sources", heading: "Step 1: Detect clients & sources" },
  { step: 2, label: "Repositories", heading: "Step 2: Select repositories & groups" },
  { step: 3, label: "MCP Servers", heading: "Step 3: Review & select MCP servers" },
  { step: 4, label: "Receipt", heading: "Step 4: Import receipt" },
] as const;

/** Under the window title. Storing MCP definitions writes Waylode's own file. */
export const WIZARD_SUMMARY =
  "Finds repositories, workspace groups and MCP servers in your other tools, and never changes their files. Nothing is added to Waylode until you import it.";

export interface ImportSourceOption {
  value: string;
  label: string;
}

/**
 * "All sources" leaves these out, and the host decides that
 * (`ImportSourceFilter::only_when_picked` in importers.rs).
 */
export const PICKED_SOURCES_NOTE =
  "GitHub Desktop, Sublime Merge, Tower, Fork, Conductor and T3 Code are read only when you pick them. The import from Tower, Fork, Conductor and T3 Code has not been tried on real files yet.";

export const IMPORT_SOURCE_OPTIONS: readonly ImportSourceOption[] = [
  { value: "", label: "All sources (5 tools)" },
  { value: "cursor", label: "Cursor" },
  { value: "vscode", label: "VS Code (.code-workspace)" },
  { value: "gitkraken", label: "GitKraken" },
  { value: "claude", label: "Claude Code" },
  { value: "codex", label: "Codex" },
  { value: "tower", label: "Tower" },
  { value: "fork", label: "Fork" },
  { value: "sublime_merge", label: "Sublime Merge" },
  { value: "github_desktop", label: "GitHub Desktop" },
  { value: "conductor", label: "Conductor" },
  { value: "t3_code", label: "T3 Code" },
] as const;

/** Nothing in Waylode reads the stored definitions. */
export const MCP_STORED_NOTE =
  "Definitions are only stored in Waylode's own tools.json, for reference. Waylode does not start these servers, and no agent gets them.";

/** What storing the chosen definitions did, for the receipt. */
export function mcpStoredSummary(
  stored: readonly { name: string }[],
): string {
  const what = stored.length === 1 ? "MCP server definition" : "MCP server definitions";
  return `Stored ${stored.length} ${what}: ${stored.map((entry) => entry.name).join(", ")}. ${MCP_STORED_NOTE}`;
}

export interface McpConflictOverride {
  policy: McpConflictPolicy;
  targetName: string;
}

export interface McpConflictInfo {
  conflictsWith: "existing" | "batch";
  effectiveName: string;
  policy: McpConflictPolicy;
}

export function mcpEntryKey(mcp: ImportedMcpEntry): string {
  return `${mcp.source}\u0000${mcp.name}\u0000${mcp.command}`;
}

export function suggestedMcpRename(mcp: ImportedMcpEntry): string {
  const cleanSource = mcp.source.replace(/[^a-z0-9_-]/gi, "-").toLowerCase();
  return `${mcp.name}-${cleanSource || "imported"}`;
}

export function detectMcpConflicts(
  mcps: readonly ImportedMcpEntry[],
  selectedKeys: ReadonlySet<string>,
  existingNames: readonly string[],
  overrides: Readonly<Record<string, McpConflictOverride>>,
): Map<string, McpConflictInfo> {
  const existingSet = new Set(existingNames.map((n) => n.trim().toLowerCase()).filter(Boolean));
  const seenBatch = new Set<string>();
  const conflicts = new Map<string, McpConflictInfo>();

  for (const mcp of mcps) {
    const key = mcpEntryKey(mcp);
    const override = overrides[key];
    const policy: McpConflictPolicy = override?.policy ?? "skip";
    const effectiveName =
      policy === "rename" && override?.targetName.trim()
        ? override.targetName.trim()
        : mcp.name.trim();
    const baseKey = mcp.name.trim().toLowerCase();
    const effKey = effectiveName.toLowerCase();

    if (existingSet.has(baseKey)) {
      conflicts.set(key, { conflictsWith: "existing", effectiveName, policy });
    } else if (selectedKeys.has(key) && seenBatch.has(baseKey)) {
      conflicts.set(key, { conflictsWith: "batch", effectiveName, policy });
    } else if (policy === "rename" && (existingSet.has(effKey) || (selectedKeys.has(key) && seenBatch.has(effKey)))) {
      conflicts.set(key, {
        conflictsWith: existingSet.has(effKey) ? "existing" : "batch",
        effectiveName,
        policy,
      });
    }

    if (selectedKeys.has(key)) {
      seenBatch.add(effKey);
    }
  }
  return conflicts;
}

export function buildWorkspaceImportApplyRequest(
  chosenRepos: readonly ImportRow[],
  chosenMcps: readonly ImportedMcpEntry[],
  overrides: Readonly<Record<string, McpConflictOverride>>,
): WorkspaceImportApplyRequest {
  const repositories: BatchRepoImportItem[] = chosenRepos.map((row) => ({
    path: row.path,
    name: row.name,
    group: row.groups[0]?.name ?? null,
    group_id: row.groups[0]?.id ?? null,
  }));

  const mcp_servers: McpImportItem[] = chosenMcps.map((mcp) => {
    const key = mcpEntryKey(mcp);
    const override = overrides[key];
    const policy: McpConflictPolicy = override?.policy ?? "skip";
    const target = policy === "rename" ? override?.targetName.trim() || null : null;
    return {
      name: mcp.name,
      target_name: target,
      command: mcp.command,
      args: mcp.args,
      source: mcp.source,
      on_conflict: policy,
    };
  });

  return { repositories, mcp_servers };
}
