import type {
  ImportedMcpEntry,
  MigrationMcpPlanItem,
  MigrationPlan,
  MigrationProfilePlanItem,
  MigrationRepoPlanItem,
} from "./platformOps";

/**
 * Generates a conflict-safe MCP server name when an imported server collides
 * with an existing entry. Mirrors `workspace::migration::conflict_safe_mcp_name`.
 */
export function conflictSafeMcpName(
  name: string,
  source: string,
  existingNames: ReadonlySet<string>,
): string {
  const trimmed = name.trim();
  if (!existingNames.has(trimmed)) {
    return trimmed;
  }
  const cleanSource = source
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "") || "imported";
  const base = `${trimmed}-${cleanSource}`;
  if (!existingNames.has(base)) {
    return base;
  }
  let suffix = 2;
  while (existingNames.has(`${base}-${suffix}`)) {
    suffix += 1;
  }
  return `${base}-${suffix}`;
}

/**
 * Formats a single discovered MCP server entry as copyable JSON using a
 * conflict-safe server key.
 */
export function formatMcpServerJson(
  entry: ImportedMcpEntry,
  resolvedName?: string,
): string {
  const key = resolvedName?.trim() || entry.name.trim();
  return JSON.stringify(
    {
      mcpServers: {
        [key]: {
          command: entry.command,
          args: entry.args,
        },
      },
    },
    null,
    2,
  );
}

/**
 * Formats a list of discovered MCP server entries as copyable JSON with
 * conflict-safe server names so colliding entries never overwrite each other.
 */
export function formatAllMcpServersJson(
  entries: readonly ImportedMcpEntry[],
  existingNames: ReadonlySet<string> = new Set(),
): string {
  const used = new Set<string>(existingNames);
  const mcpServers: Record<string, { command: string; args: string[] }> = {};
  for (const entry of entries) {
    const safeName = conflictSafeMcpName(entry.name, entry.source, used);
    used.add(safeName);
    mcpServers[safeName] = {
      command: entry.command,
      args: [...entry.args],
    };
  }
  return JSON.stringify({ mcpServers }, null, 2);
}

export interface RepoGroupBucket {
  readonly group: string;
  readonly items: readonly MigrationRepoPlanItem[];
}

/**
 * Groups deduplicated repository plan items by workspace / bookmark group
 * label, placing ungrouped entries under "Ungrouped".
 */
export function groupMigrationRepos(
  items: readonly MigrationRepoPlanItem[],
): RepoGroupBucket[] {
  const map = new Map<string, MigrationRepoPlanItem[]>();
  for (const item of items) {
    const key = item.group?.trim() || "Ungrouped";
    const bucket = map.get(key);
    if (bucket) {
      bucket.push(item);
    } else {
      map.set(key, [item]);
    }
  }
  return [...map.entries()]
    .sort(([a], [b]) => {
      if (a === "Ungrouped") return 1;
      if (b === "Ungrouped") return -1;
      return a.localeCompare(b);
    })
    .map(([group, groupItems]) => ({ group, items: groupItems }));
}

export interface MigrationDiffSummary {
  readonly newRepos: number;
  readonly unchangedRepos: number;
  readonly newProfiles: number;
  readonly unchangedProfiles: number;
  readonly newMcps: number;
  readonly conflictMcps: number;
  readonly unchangedMcps: number;
  readonly totalChanges: number;
}

/**
 * Summarizes the exact dry-run diff for the currently selected items before
 * any write to Waylode-owned config files occurs.
 */
export function summarizeMigrationDiff(
  plan: MigrationPlan,
  selectedRepoPaths: ReadonlySet<string>,
  selectedProfileIds: ReadonlySet<string>,
  selectedMcpKeys: ReadonlySet<string>,
): MigrationDiffSummary {
  let newRepos = 0;
  let unchangedRepos = 0;
  for (const repo of plan.repositories) {
    if (!selectedRepoPaths.has(repo.path)) continue;
    if (repo.status === "unchanged") unchangedRepos += 1;
    else newRepos += 1;
  }

  let newProfiles = 0;
  let unchangedProfiles = 0;
  for (const item of plan.git_profiles) {
    if (!selectedProfileIds.has(item.profile.id)) continue;
    if (item.status === "unchanged") unchangedProfiles += 1;
    else newProfiles += 1;
  }

  let newMcps = 0;
  let conflictMcps = 0;
  let unchangedMcps = 0;
  for (const item of plan.mcp_servers) {
    if (!selectedMcpKeys.has(mcpSelectionKey(item))) continue;
    if (item.status === "unchanged") unchangedMcps += 1;
    else if (item.status === "conflict") conflictMcps += 1;
    else newMcps += 1;
  }

  return {
    newRepos,
    unchangedRepos,
    newProfiles,
    unchangedProfiles,
    newMcps,
    conflictMcps,
    unchangedMcps,
    totalChanges: newRepos + newProfiles + newMcps + conflictMcps,
  };
}

export function mcpSelectionKey(item: Pick<MigrationMcpPlanItem, "mcp" | "conflict_safe_name">): string {
  return `${item.mcp.source}:${item.conflict_safe_name}`;
}

export function profileSelectionKey(item: MigrationProfilePlanItem): string {
  return item.profile.id;
}
