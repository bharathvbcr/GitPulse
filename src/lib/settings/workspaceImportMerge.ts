import type { FolderListing } from "../repos/trustedFolders";
import type { ImportedMcpEntry, ImportedRepoEntry } from "./platformOps";

export interface DeduplicatedRepoEntry {
  path: string;
  name: string;
  sources: string[];
  groups: string[];
  exists: boolean;
}

export interface ResolvedMcpServerEntry {
  entry: ImportedMcpEntry;
  resolvedName: string;
  renamed: boolean;
}

export interface ParentTrustFolderSummary {
  path: string;
  repoCount: number;
  trusted: boolean;
}

const SOURCE_LABELS: Record<string, string> = {
  gitkraken: "GitKraken",
  fork: "Fork",
  sublime_merge: "Sublime Merge",
  lazygit: "lazygit",
  tower: "Tower",
  github_desktop: "GitHub Desktop",
  cursor: "Cursor",
  vscode: "VS Code",
  code_workspace: "Workspace file",
  claude_code: "Claude Code",
  claude_desktop: "Claude Desktop",
  codex: "Codex",
};

/** Maps a backend source identifier to a human-readable UI badge label. */
export function formatImportSourceLabel(source: string): string {
  const key = source.trim().toLowerCase();
  return SOURCE_LABELS[key] ?? source.replace(/_/g, " ");
}

function normalizePathKey(rawPath: string): string {
  const trimmed = rawPath.trim().replace(/[\\/]+$/, "");
  return trimmed.length > 0 ? trimmed : rawPath.trim();
}

/**
 * Deduplicates repositories discovered across multiple Git clients and editors
 * by path while preserving every source label and workspace/group badge.
 */
export function deduplicateImportedRepos(repos: ImportedRepoEntry[]): DeduplicatedRepoEntry[] {
  const byPath = new Map<string, DeduplicatedRepoEntry>();
  for (const repo of repos) {
    const key = normalizePathKey(repo.path);
    const existing = byPath.get(key);
    if (!existing) {
      byPath.set(key, {
        path: repo.path,
        name: repo.name,
        sources: [repo.source],
        groups: repo.group ? [repo.group] : [],
        exists: repo.exists,
      });
      continue;
    }
    if (!existing.sources.includes(repo.source)) {
      existing.sources.push(repo.source);
    }
    if (repo.group && !existing.groups.includes(repo.group)) {
      existing.groups.push(repo.group);
    }
    existing.exists = existing.exists || repo.exists;
  }
  return [...byPath.values()];
}

function sourceSlug(source: string): string {
  return source
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "");
}

/**
 * Computes conflict-safe MCP server names across discovered entries so exports
 * and previews never silently overwrite colliding server names.
 */
export function resolveConflictSafeMcpNames(servers: ImportedMcpEntry[]): ResolvedMcpServerEntry[] {
  const used = new Set<string>();
  const out: ResolvedMcpServerEntry[] = [];

  for (const entry of servers) {
    const base = entry.name.trim() || "mcp-server";
    if (!used.has(base)) {
      used.add(base);
      out.push({ entry, resolvedName: base, renamed: false });
      continue;
    }
    const slug = sourceSlug(entry.source);
    let candidate = slug ? `${base}-${slug}` : `${base}-2`;
    let suffix = 2;
    while (used.has(candidate)) {
      candidate = slug ? `${base}-${slug}-${suffix}` : `${base}-${suffix}`;
      suffix += 1;
    }
    used.add(candidate);
    out.push({ entry, resolvedName: candidate, renamed: true });
  }
  return out;
}

/** Formats a single MCP server entry as pasteable `mcpServers` JSON. */
export function formatMcpServerJson(server: ImportedMcpEntry, resolvedName?: string): string {
  const name = (resolvedName ?? server.name).trim() || "mcp-server";
  return JSON.stringify(
    {
      mcpServers: {
        [name]: {
          command: server.command,
          args: server.args,
        },
      },
    },
    null,
    2,
  );
}

/** Formats all discovered MCP servers as a conflict-safe `mcpServers` JSON block. */
export function formatAllMcpServersJson(servers: ImportedMcpEntry[]): string {
  const resolved = resolveConflictSafeMcpNames(servers);
  const mcpServers: Record<string, { command: string; args: string[] }> = {};
  for (const item of resolved) {
    mcpServers[item.resolvedName] = {
      command: item.entry.command,
      args: item.entry.args,
    };
  }
  return JSON.stringify({ mcpServers }, null, 2);
}

/** Returns the parent directory of a local repository path, or null for root paths. */
export function parentDirectoryOf(repoPath: string): string | null {
  const normalized = normalizePathKey(repoPath);
  const lastSlash = Math.max(normalized.lastIndexOf("/"), normalized.lastIndexOf("\\"));
  if (lastSlash <= 0) return null;
  return normalized.slice(0, lastSlash);
}

/** Returns true when `repoPath` sits inside any live trusted folder. */
export function isRepoInsideTrustedFolder(
  repoPath: string,
  trustedFolders: FolderListing[],
): boolean {
  const target = normalizePathKey(repoPath);
  for (const entry of trustedFolders) {
    if (!entry.live) continue;
    const folder = normalizePathKey(entry.folder);
    if (!folder) continue;
    if (target === folder) return true;
    if (target.startsWith(`${folder}/`) || target.startsWith(`${folder}\\`)) {
      return true;
    }
  }
  return false;
}

/** Summarizes unique parent folders across discovered existing repositories for trust controls. */
export function deriveParentTrustFolders(
  repos: DeduplicatedRepoEntry[],
  trustedFolders: FolderListing[],
): ParentTrustFolderSummary[] {
  const counts = new Map<string, number>();
  for (const repo of repos) {
    if (!repo.exists) continue;
    const parent = parentDirectoryOf(repo.path);
    if (!parent) continue;
    counts.set(parent, (counts.get(parent) ?? 0) + 1);
  }
  return [...counts.entries()]
    .map(([path, repoCount]) => ({
      path,
      repoCount,
      trusted: isRepoInsideTrustedFolder(path, trustedFolders),
    }))
    .sort((a, b) => b.repoCount - a.repoCount || a.path.localeCompare(b.path));
}
