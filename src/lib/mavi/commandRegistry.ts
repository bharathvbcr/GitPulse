/**
 * Frontend cache and merger for the unified Mavi command registry
 * (`cmd_mavi_list_commands`).
 *
 * Keeps discovered commands (bundled Waylode skills + workspace `.claude/`
 * commands & skills) cached per target (`local:<root>` or `ssh:<host>:<dir>`),
 * and synchronously merges live `system/init` `slashCommands`, `skills`, and
 * `agents` so active threads immediately reflect runtime capabilities without
 * waiting on another IPC round-trip.
 */
import { maviClient } from "./client";
import { SLASH_COMMANDS, type SlashCommandItem } from "./composerTriggers";
import type { ListCommandsRequest, MaviCommandEntry } from "./types";
import type { WorkspaceFileTarget } from "../files/repoListing";
import { workspaceTargetKey } from "../files/repoListing";

const MAX_CACHED_TARGETS = 8;

const cache = new Map<string, Promise<readonly MaviCommandEntry[]>>();
const resolvedCache = new Map<string, readonly MaviCommandEntry[]>();

function formatLabel(name: string): string {
  const base = name.split(":").pop() ?? name;
  const words = base
    .split(/[-_]+/)
    .filter(Boolean)
    .map((w) => w.charAt(0).toUpperCase() + w.slice(1));
  return words.length > 0 ? words.join(" ") : name;
}

function normalizeCommand(raw: string): string | null {
  const trimmed = raw.trim().replace(/^\/+/, "");
  if (!trimmed || trimmed.length > 128 || /\s/.test(trimmed)) return null;
  return `/${trimmed}`;
}

/**
 * Merges base commands (from `cmd_mavi_list_commands` or fallback `SLASH_COMMANDS`)
 * with live `system/init` arrays, deduplicating by lowercase command name.
 */
export function mergeLiveSessionCommands(
  base: readonly (SlashCommandItem | MaviCommandEntry)[],
  live?: {
    readonly slashCommands?: readonly string[];
    readonly skills?: readonly string[];
    readonly agents?: readonly string[];
  },
): SlashCommandItem[] {
  const out: SlashCommandItem[] = [];
  const seen = new Set<string>();

  const pushUnique = (item: SlashCommandItem) => {
    const key = item.command.toLowerCase();
    if (seen.has(key)) return;
    seen.add(key);
    out.push(item);
  };

  for (const item of base) {
    pushUnique(item);
  }
  // Ensure built-in commands/actions are always present even if IPC returned a partial list.
  for (const fallback of SLASH_COMMANDS) {
    pushUnique(fallback);
  }

  for (const raw of live?.skills ?? []) {
    const command = normalizeCommand(raw);
    if (!command) continue;
    const bare = command.slice(1);
    pushUnique({
      id: `session:skill:${bare}`,
      command,
      label: formatLabel(bare),
      description: "Run dynamic session skill from Claude Code",
      category: "skills",
      source: "Session",
      kind: "native",
    });
  }

  for (const raw of live?.slashCommands ?? []) {
    const command = normalizeCommand(raw);
    if (!command) continue;
    const bare = command.slice(1);
    pushUnique({
      id: `session:cmd:${bare}`,
      command,
      label: formatLabel(bare),
      description: "Run live session command from Claude Code",
      category: "agent",
      source: "Session",
      kind: "native",
    });
  }

  for (const raw of live?.agents ?? []) {
    const command = normalizeCommand(raw);
    if (!command) continue;
    const bare = command.slice(1);
    pushUnique({
      id: `session:agent:${bare}`,
      command,
      label: formatLabel(bare),
      description: "Invoke live session subagent from Claude Code",
      category: "agent",
      source: "Session",
      kind: "native",
    });
  }

  return out;
}

function targetCacheKey(target: WorkspaceFileTarget | null): string {
  return target ? workspaceTargetKey(target) : "none";
}

/** Returns cached commands for `target` synchronously if already loaded, else `null`. */
export function peekMaviCommands(target: WorkspaceFileTarget | null): readonly MaviCommandEntry[] | null {
  return resolvedCache.get(targetCacheKey(target)) ?? null;
}

/** Loads and caches unified commands for `target` from the backend registry. */
export function loadMaviCommands(
  target: WorkspaceFileTarget | null,
  options: { force?: boolean } = {},
): Promise<readonly MaviCommandEntry[]> {
  const key = targetCacheKey(target);
  if (!options.force) {
    const existing = cache.get(key);
    if (existing) return existing;
  }

  const request: ListCommandsRequest =
    target?.kind === "ssh"
      ? { host: target.host, dir: target.dir }
      : target?.kind === "local"
        ? { repoPath: target.root }
        : {};

  const promise = maviClient
    .listCommands(request)
    .then((entries) => {
      const list = Array.isArray(entries) ? entries : [];
      resolvedCache.set(key, list);
      return list;
    })
    .catch(() => {
      if (cache.get(key) === promise) cache.delete(key);
      return SLASH_COMMANDS as readonly MaviCommandEntry[];
    });

  cache.delete(key);
  cache.set(key, promise);
  while (cache.size > MAX_CACHED_TARGETS) {
    const oldest = cache.keys().next();
    if (oldest.done) break;
    cache.delete(oldest.value);
    resolvedCache.delete(oldest.value);
  }
  return promise;
}

/** Clears cached command entries for one target or all targets. */
export function invalidateMaviCommands(target?: WorkspaceFileTarget | null): void {
  if (target === undefined) {
    cache.clear();
    resolvedCache.clear();
    return;
  }
  const key = targetCacheKey(target);
  cache.delete(key);
  resolvedCache.delete(key);
}
