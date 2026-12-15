/**
 * Lightweight localStorage cache of the latest `system/init` capability
 * snapshot per repository path so `MaviNewThread` can pre-populate `/`
 * suggestions before turn one.
 */
import type { CachedRepoCapabilities, MaviMcpServer, MaviPluginInfo } from "./types";

const CAPABILITY_CACHE_KEY = "gitpulse.mavi.capabilities.v1";
const MAX_CACHED_REPOS = 24;
const MAX_CAPABILITY_NAMES = 128;
const MAX_MCP_SERVERS = 64;
const MAX_PLUGINS = 64;

function normalizeRepoKey(repoPath: string): string {
  return repoPath.trim().replace(/[\\/]+$/, "");
}

function defaultStorage(): Storage | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

function sanitizeStringList(raw: unknown, max: number): string[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of raw) {
    if (typeof item !== "string") continue;
    const clean = item.trim();
    if (!clean || seen.has(clean)) continue;
    seen.add(clean);
    out.push(clean);
    if (out.length >= max) break;
  }
  return out;
}

function sanitizeMcpServers(raw: unknown): MaviMcpServer[] {
  if (!Array.isArray(raw)) return [];
  const out: MaviMcpServer[] = [];
  for (const item of raw) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const rec = item as Record<string, unknown>;
    const name = typeof rec.name === "string" ? rec.name.trim() : "";
    if (!name) continue;
    const status = typeof rec.status === "string" && rec.status.trim() ? rec.status.trim() : "unknown";
    const source = typeof rec.source === "string" && rec.source.trim() ? rec.source.trim() : undefined;
    out.push(source ? { name, status, source } : { name, status });
    if (out.length >= MAX_MCP_SERVERS) break;
  }
  return out;
}

function sanitizePlugins(raw: unknown): MaviPluginInfo[] {
  if (!Array.isArray(raw)) return [];
  const out: MaviPluginInfo[] = [];
  for (const item of raw) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const rec = item as Record<string, unknown>;
    const name = typeof rec.name === "string" ? rec.name.trim() : "";
    if (!name) continue;
    const source = typeof rec.source === "string" && rec.source.trim() ? rec.source.trim() : undefined;
    const version = typeof rec.version === "string" && rec.version.trim() ? rec.version.trim() : undefined;
    out.push({
      name,
      ...(source ? { source } : {}),
      ...(version ? { version } : {}),
    });
    if (out.length >= MAX_PLUGINS) break;
  }
  return out;
}

function readMap(store: Storage | null): Record<string, CachedRepoCapabilities> {
  try {
    const raw = store?.getItem(CAPABILITY_CACHE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: Record<string, CachedRepoCapabilities> = {};
    for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (!value || typeof value !== "object" || Array.isArray(value)) continue;
      const rec = value as Record<string, unknown>;
      out[key] = {
        slashCommands: sanitizeStringList(rec.slashCommands, MAX_CAPABILITY_NAMES),
        skills: sanitizeStringList(rec.skills, MAX_CAPABILITY_NAMES),
        mcpServers: sanitizeMcpServers(rec.mcpServers),
        plugins: sanitizePlugins(rec.plugins),
        updatedAt: typeof rec.updatedAt === "number" && Number.isFinite(rec.updatedAt) ? rec.updatedAt : 0,
      };
    }
    return out;
  } catch {
    return {};
  }
}

export function readCachedCapabilities(
  repoPath: string | null | undefined,
  store: Storage | null = defaultStorage(),
): CachedRepoCapabilities | null {
  if (!repoPath) return null;
  const key = normalizeRepoKey(repoPath);
  if (!key) return null;
  const map = readMap(store);
  return map[key] ?? null;
}

export function writeCachedCapabilities(
  repoPath: string | null | undefined,
  caps: {
    readonly slashCommands: readonly string[];
    readonly skills: readonly string[];
    readonly mcpServers: readonly MaviMcpServer[];
    readonly plugins: readonly MaviPluginInfo[];
  },
  store: Storage | null = defaultStorage(),
): void {
  if (!repoPath || !store) return;
  const key = normalizeRepoKey(repoPath);
  if (!key) return;
  const slashCommands = sanitizeStringList(caps.slashCommands, MAX_CAPABILITY_NAMES);
  const skills = sanitizeStringList(caps.skills, MAX_CAPABILITY_NAMES);
  const mcpServers = sanitizeMcpServers(caps.mcpServers);
  const plugins = sanitizePlugins(caps.plugins);
  if (
    slashCommands.length === 0 &&
    skills.length === 0 &&
    mcpServers.length === 0 &&
    plugins.length === 0
  ) {
    return;
  }
  const map = readMap(store);
  map[key] = {
    slashCommands,
    skills,
    mcpServers,
    plugins,
    updatedAt: Date.now(),
  };
  const entries = Object.entries(map).sort((a, b) => b[1].updatedAt - a[1].updatedAt);
  const bounded = Object.fromEntries(entries.slice(0, MAX_CACHED_REPOS));
  try {
    store.setItem(CAPABILITY_CACHE_KEY, JSON.stringify(bounded));
  } catch {
    /* storage full or blocked */
  }
}
