import { invoke } from "../ipc/invoke";
import type { InvokeFn } from "../stores/graphStore";
import type { TrustScope } from "./repositoryTrust";
import type { FolderPreview } from "./trustedFolders";
import { describeError } from "../ui/copy/describeFailure";

export interface DiscoveredLocalRepo {
  path: string;
  name: string;
  parent_folder: string;
  trust_scope: TrustScope;
  trust_error?: string | null;
}

export interface OpenSelectedReposResult {
  opened: number;
  failed: Array<{ path: string; error: string }>;
}

/** Maximum number of concurrent `cmd_inspect_trusted_folder` IPC calls. */
export const INSPECT_CONCURRENCY = 6;
/** Maximum number of unique parent folders inspected in one pass. */
export const MAX_INSPECT_FOLDERS = 200;

export interface LocalRepoDiscoveryResult {
  scanned_roots: string[];
  repositories: DiscoveredLocalRepo[];
  truncated: boolean;
  depth_truncated: boolean;
  repo_limit_reached: boolean;
  entry_limit_reached: boolean;
  visited_entries: number;
  warnings: string[];
}

export interface ParentFolderGroup<T> {
  parentFolder: string;
  repositories: T[];
}

export type FolderInspectionState =
  | { status: "ready"; preview: FolderPreview }
  | { status: "error"; error: string };

/**
 * Invokes read-only local repository discovery on a Rust blocking worker thread.
 * Either scans a user-picked `rootPath` or, on explicit opt-in, standard non-TCC
 * developer roots (`~/code`, `~/dev`, `~/projects`, `~/src`, `~/workspace`, `~/repos`).
 */
export function discoverLocalRepos(
  options: { rootPath?: string | null; scanStandardRoots?: boolean } = {},
  invokeFn: InvokeFn = invoke,
): Promise<LocalRepoDiscoveryResult> {
  const trimmedRoot = options.rootPath?.trim();
  return invokeFn<LocalRepoDiscoveryResult>("cmd_discover_local_repos", {
    rootPath: trimmedRoot ? trimmedRoot : null,
    scanStandardRoots: Boolean(options.scanStandardRoots),
  });
}

/** Returns the parent directory of `rawPath`, preserving POSIX or Windows separators. */
export function parentFolderOfPath(rawPath: string): string {
  const trimmed = rawPath.replace(/[\\/]+$/, "");
  if (!trimmed) return rawPath;
  const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  if (cut < 0) return trimmed;
  if (cut === 0) return trimmed[0];
  // Preserve Windows drive-root separator (e.g. `C:\repo` -> `C:\`, not drive-relative `C:`).
  if (cut === 2 && /^[A-Za-z]:[\\/]/.test(trimmed)) {
    return trimmed.slice(0, 3);
  }
  return trimmed.slice(0, cut);
}

/** Groups repositories by canonical/computed parent folder in deterministic order. */
export function groupReposByParentFolder<
  T extends { path: string; name: string; parent_folder?: string },
>(repos: readonly T[]): ParentFolderGroup<T>[] {
  const byParent = new Map<string, T[]>();
  for (const repo of repos) {
    const parent = repo.parent_folder?.trim() || parentFolderOfPath(repo.path);
    const list = byParent.get(parent);
    if (list) list.push(repo);
    else byParent.set(parent, [repo]);
  }
  return [...byParent.entries()]
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([parentFolder, list]) => ({
      parentFolder,
      repositories: [...list].sort(
        (a, b) => a.name.localeCompare(b.name) || a.path.localeCompare(b.path),
      ),
    }));
}

/**
 * Whether a parent folder may display an active "Trust folder" action.
 * Only true when the backend explicitly reports `refused === null` and `trusted === false`.
 */
export function canTrustFolder(preview: FolderPreview | null | undefined): boolean {
  return Boolean(preview && preview.refused === null && !preview.trusted);
}

/**
 * Inspects each unique parent folder via `cmd_inspect_trusted_folder` using
 * bounded concurrency and a hard folder cap so large imports cannot flood IPC.
 */
export async function inspectParentFolders(
  folders: readonly string[],
  invokeFn: InvokeFn = invoke,
  options: { concurrency?: number; maxFolders?: number } = {},
): Promise<Record<string, FolderInspectionState>> {
  const maxFolders = Math.max(1, options.maxFolders ?? MAX_INSPECT_FOLDERS);
  const concurrency = Math.max(1, options.concurrency ?? INSPECT_CONCURRENCY);
  const unique = [...new Set(folders.filter((folder) => folder.trim().length > 0))].slice(
    0,
    maxFolders,
  );
  const results: Record<string, FolderInspectionState> = {};
  let nextIndex = 0;

  async function worker() {
    while (nextIndex < unique.length) {
      const folder = unique[nextIndex++];
      try {
        const preview = await invokeFn<FolderPreview>("cmd_inspect_trusted_folder", {
          path: folder,
        });
        results[folder] = { status: "ready", preview };
      } catch (cause: unknown) {
        results[folder] = { status: "error", error: describeError(cause, "trusted folders") };
      }
    }
  }

  const workerCount = Math.min(concurrency, unique.length);
  await Promise.all(Array.from({ length: workerCount }, () => worker()));
  return results;
}

/**
 * Opens multiple selected repositories into their own workspace tabs in one action.
 * Activates the first opened tab and opens the rest without stealing focus or
 * flooding concurrent hydrations. Individual failures are collected without aborting
 * the remaining repositories.
 */
export async function openSelectedRepos(
  paths: readonly string[],
  openRepo: (
    path: string,
    extras?: { activate?: boolean; skipHydrate?: boolean },
  ) => Promise<boolean | void>,
): Promise<OpenSelectedReposResult> {
  const unique = [...new Set(paths.filter((p) => p.trim().length > 0))];
  let opened = 0;
  let activated = false;
  const failed: Array<{ path: string; error: string }> = [];
  for (const path of unique) {
    try {
      const result = await openRepo(path, {
        activate: !activated,
        skipHydrate: activated,
      });
      if (result !== false) {
        opened += 1;
        activated = true;
      } else {
        failed.push({ path, error: "Couldn't open repository." });
      }
    } catch (cause: unknown) {
      failed.push({ path, error: describeError(cause, "open repository") });
    }
  }
  return { opened, failed };
}

export function trustScopeBadge(
  scope: TrustScope,
  trustError?: string | null,
): {
  label: string;
  tone: "ok" | "info" | "warn" | "neutral";
} {
  if (trustError) {
    return { label: "Trust unknown", tone: "neutral" };
  }
  switch (scope) {
    case "folder":
      return { label: "Trusted folder", tone: "ok" };
    case "repository":
    case "checkout":
      return { label: "Trusted", tone: "ok" };
    case "inert":
      return { label: "Inert (read-only)", tone: "info" };
    case "none":
    default:
      return { label: "Needs trust", tone: "warn" };
  }
}

export function truncationSummary(
  result: Pick<
    LocalRepoDiscoveryResult,
    "depth_truncated" | "repo_limit_reached" | "entry_limit_reached"
  >,
): string | null {
  const reasons: string[] = [];
  if (result.depth_truncated) reasons.push("depth limit (3 levels)");
  if (result.repo_limit_reached) reasons.push("repository limit (200)");
  if (result.entry_limit_reached) reasons.push("directory entry limit (10,000)");
  if (reasons.length === 0) return null;
  return `Scan stopped early after reaching the ${reasons.join(", ")}.`;
}
