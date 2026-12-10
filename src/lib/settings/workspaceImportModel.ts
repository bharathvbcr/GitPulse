import type {
  ConflictResolution,
  ImportedMcpEntry,
  ImportedRepoEntry,
  ImportTargetKind,
  McpConflictChoice,
  PlannedMcpServerItem,
  WorkspaceImportPlan,
} from "./platformOps";

export interface RepoGroupBucket {
  group: string | null;
  label: string;
  repos: ImportedRepoEntry[];
}

export interface TargetOption {
  id: ImportTargetKind;
  label: string;
  pathHint: string;
}

export const IMPORT_TARGET_OPTIONS: readonly TargetOption[] = [
  { id: "waylode", label: "Waylode", pathHint: "tools.json" },
  { id: "claude_code", label: "Claude Code", pathHint: "~/.claude.json" },
  { id: "codex", label: "Codex", pathHint: "~/.codex/config.toml" },
  { id: "cursor", label: "Cursor", pathHint: "~/.cursor/mcp.json" },
];

export const DEFAULT_SELECTED_TARGETS: readonly ImportTargetKind[] = [
  "waylode",
  "claude_code",
  "codex",
];

/** Groups discovered repositories by their parsed workspace group name while preserving order. */
export function groupImportedRepos(repos: readonly ImportedRepoEntry[]): RepoGroupBucket[] {
  const buckets = new Map<string, RepoGroupBucket>();
  for (const repo of repos) {
    const normalized = repo.group?.trim() || null;
    const key = normalized ?? "__ungrouped__";
    let bucket = buckets.get(key);
    if (!bucket) {
      bucket = {
        group: normalized,
        label: normalized ?? "Ungrouped",
        repos: [],
      };
      buckets.set(key, bucket);
    }
    bucket.repos.push(repo);
  }
  return Array.from(buckets.values()).sort((a, b) => {
    if (a.group === null && b.group !== null) return 1;
    if (a.group !== null && b.group === null) return -1;
    return a.label.localeCompare(b.label);
  });
}

export function mcpSelectionKey(mcp: Pick<ImportedMcpEntry, "source" | "name" | "command">): string {
  return `${mcp.source}::${mcp.name}::${mcp.command}`;
}

export function conflictResolutionKey(
  target: ImportTargetKind,
  item: Pick<PlannedMcpServerItem, "source" | "name">,
): string {
  return `${target}::${item.source}::${item.name}`;
}

/** Builds default conflict resolutions (`skip` for every detected collision). */
export function buildDefaultConflictResolutions(
  plan: WorkspaceImportPlan,
): Record<string, ConflictResolution> {
  const map: Record<string, ConflictResolution> = {};
  for (const targetPlan of plan.targets) {
    for (const item of targetPlan.items) {
      if (item.action === "conflict") {
        map[conflictResolutionKey(targetPlan.target, item)] = "skip";
      }
    }
  }
  return map;
}

/** Converts the user's Step 3 conflict selections into the IPC payload array. */
export function buildConflictChoices(
  plan: WorkspaceImportPlan,
  resolutions: Record<string, ConflictResolution>,
): McpConflictChoice[] {
  const choices: McpConflictChoice[] = [];
  for (const targetPlan of plan.targets) {
    for (const item of targetPlan.items) {
      if (item.action !== "conflict") continue;
      const key = conflictResolutionKey(targetPlan.target, item);
      const resolution = resolutions[key] ?? "skip";
      choices.push({
        target: targetPlan.target,
        server_name: item.name,
        source: item.source,
        resolution,
        rename_to: resolution === "rename" ? item.suggested_rename : null,
      });
    }
  }
  return choices;
}

export interface OpenRepoLike {
  openRepo(
    path: string,
    extras?: {
      group?: string | null;
      activate?: boolean;
      deferTrust?: boolean;
    },
  ): Promise<boolean>;
}

/**
 * Batch-opens selected repositories while preserving parsed workspace `group`
 * metadata and keeping untrusted repositories gated behind human-only
 * **Trust and Open** (`deferTrust: true`).
 */
export async function batchOpenImportedRepos(
  repos: readonly ImportedRepoEntry[],
  store: OpenRepoLike,
): Promise<{ opened: number; failed: string[] }> {
  let opened = 0;
  const failed: string[] = [];
  for (let index = 0; index < repos.length; index += 1) {
    const repo = repos[index];
    const ok = await store.openRepo(repo.path, {
      group: repo.group,
      activate: index === 0,
      deferTrust: true,
    });
    if (ok) {
      opened += 1;
    } else {
      failed.push(repo.path);
    }
  }
  return { opened, failed };
}
