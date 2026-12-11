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
}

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
 * Inspects each unique parent folder via `cmd_inspect_trusted_folder`.
 */
export async function inspectParentFolders(
  folders: readonly string[],
  invokeFn: InvokeFn = invoke,
): Promise<Record<string, FolderInspectionState>> {
  const unique = [...new Set(folders.filter((folder) => folder.trim().length > 0))];
  const entries = await Promise.all(
    unique.map(async (folder): Promise<[string, FolderInspectionState]> => {
      try {
        const preview = await invokeFn<FolderPreview>("cmd_inspect_trusted_folder", {
          path: folder,
        });
        return [folder, { status: "ready", preview }];
      } catch (cause: unknown) {
        return [folder, { status: "error", error: describeError(cause, "trusted folders") }];
      }
    }),
  );
  return Object.fromEntries(entries);
}

/**
 * Opens multiple selected repositories into their own workspace tabs in one action.
 * Activates the first opened tab and opens the rest without stealing focus or
 * flooding concurrent hydrations.
 */
export async function openSelectedRepos(
  paths: readonly string[],
  openRepo: (
    path: string,
    extras?: { activate?: boolean; skipHydrate?: boolean },
  ) => Promise<boolean | void>,
): Promise<number> {
  const unique = [...new Set(paths.filter((p) => p.trim().length > 0))];
  let opened = 0;
  let activated = false;
  for (const path of unique) {
    const result = await openRepo(path, {
      activate: !activated,
      skipHydrate: activated,
    });
    if (result !== false) {
      opened += 1;
      activated = true;
    }
  }
  return opened;
}

export function trustScopeBadge(scope: TrustScope): {
  label: string;
  tone: "ok" | "info" | "warn" | "neutral";
} {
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
