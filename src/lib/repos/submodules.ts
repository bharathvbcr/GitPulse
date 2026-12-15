/**
 * Submodules, as the UI sees them.
 *
 * The state a user actually hits is the uninitialized one: a fresh clone
 * presents empty directories where the submodules should be, the build fails
 * with missing files, and nothing in a Git client explains why. So the model's
 * job is to say which submodules are unusable, why, and what single action
 * fixes them.
 */

/** Mirrors the Rust `SubmoduleState`. */
export type SubmoduleState =
  | "Uninitialized"
  | "UpToDate"
  | "CommitDiffers"
  | "Conflicted";

/** Mirrors the Rust `SubmoduleInfo`. */
export interface SubmoduleInfo {
  name: string;
  path: string;
  url: string | null;
  oid: string | null;
  described: string | null;
  state: SubmoduleState;
  orphaned: boolean;
}

/** Mirrors the Rust `SubmoduleChange`, an internally tagged enum. */
export type SubmoduleChange =
  | { kind: "add"; url: string; path: string; branch?: string | null }
  | { kind: "update"; path: string | null; recursive: boolean; remote?: boolean }
  | { kind: "sync"; path: string | null; recursive: boolean }
  | { kind: "deinit"; path: string; force: boolean }
  | { kind: "remove"; path: string };

/** Wire shape of `cmd_list_submodules`. A bare array could not say when the cap cut embeds. */
export interface SubmoduleList {
  submodules: SubmoduleInfo[];
  truncated: boolean;
}

const SUBMODULE_STATES: ReadonlySet<string> = new Set([
  "Uninitialized",
  "UpToDate",
  "CommitDiffers",
  "Conflicted",
]);

/**
 * Unwraps a `cmd_list_submodules` payload.
 *
 * A bare array or a missing `truncated` flag is a failed read, not "no
 * submodules". Folding those into an empty list is how a truncated
 * `.gitmodules` comes to look like a repository with nothing embedded.
 */
export function parseSubmoduleList(value: unknown): {
  submodules: SubmoduleInfo[];
  truncated: boolean;
  failed: boolean;
} {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    return { submodules: [], truncated: false, failed: true };
  }
  const rec = value as { submodules?: unknown; truncated?: unknown };
  if (!Array.isArray(rec.submodules) || typeof rec.truncated !== "boolean") {
    return { submodules: [], truncated: false, failed: true };
  }
  const submodules: SubmoduleInfo[] = [];
  for (const item of rec.submodules) {
    if (!item || typeof item !== "object" || Array.isArray(item)) {
      return { submodules: [], truncated: false, failed: true };
    }
    const s = item as {
      name?: unknown;
      path?: unknown;
      url?: unknown;
      oid?: unknown;
      described?: unknown;
      state?: unknown;
      orphaned?: unknown;
    };
    if (
      typeof s.name !== "string" ||
      typeof s.path !== "string" ||
      typeof s.orphaned !== "boolean" ||
      typeof s.state !== "string" ||
      !SUBMODULE_STATES.has(s.state)
    ) {
      return { submodules: [], truncated: false, failed: true };
    }
    submodules.push({
      name: s.name,
      path: s.path,
      url: typeof s.url === "string" ? s.url : null,
      oid: typeof s.oid === "string" ? s.oid : null,
      described: typeof s.described === "string" ? s.described : null,
      state: s.state as SubmoduleState,
      orphaned: s.orphaned,
    });
  }
  return { submodules, truncated: rec.truncated, failed: false };
}

/** Short state word for a badge. */
export function submoduleStateLabel(state: SubmoduleState): string {
  switch (state) {
    case "Uninitialized":
      return "not initialized";
    case "UpToDate":
      return "up to date";
    case "CommitDiffers":
      return "moved";
    case "Conflicted":
      return "conflicted";
  }
}

/**
 * What the state means, in terms of what the user will observe.
 *
 * Each sentence names the symptom, not the git internal — "the folder is
 * empty" is what the user is actually looking at.
 */
export function submoduleStateExplanation(state: SubmoduleState): string {
  switch (state) {
    case "Uninitialized":
      return "Its folder is empty — the submodule has never been checked out here. Builds and imports that rely on it will fail.";
    case "UpToDate":
      return "Checked out at the commit this repository records.";
    case "CommitDiffers":
      return "Checked out at a different commit than this repository records. Committing here would move the recorded pointer.";
    case "Conflicted":
      return "A merge left this submodule's recorded commit in conflict. Resolve it like any other conflicted file.";
  }
}

/** True when the submodule is not usable as it stands. */
export function needsAttention(sub: SubmoduleInfo): boolean {
  return sub.state !== "UpToDate";
}

/**
 * Whether `update --init` would help this submodule.
 *
 * An orphaned entry — present in the index, absent from `.gitmodules` — has no
 * URL to clone from, so offering "Initialize" would present a button that
 * cannot work. Saying so is the only way the user learns the real problem is a
 * missing `.gitmodules` entry.
 */
export function canInitialize(sub: SubmoduleInfo): boolean {
  return sub.state === "Uninitialized" && !sub.orphaned;
}

/** Why an action is unavailable, or null when it is available. */
export function blockedInitializeReason(sub: SubmoduleInfo): string | null {
  if (sub.state !== "Uninitialized") return null;
  if (sub.orphaned) {
    return "This submodule is recorded in the repository but missing from .gitmodules, so there is no URL to fetch it from. It must be re-added.";
  }
  return null;
}

const ALLOWED_URL_SCHEMES: ReadonlySet<string> = new Set([
  "http",
  "https",
  "ssh",
  "git",
  "ftp",
  "ftps",
  "file",
]);

/**
 * Client-side URL validation mirroring the backend's `validate_clone_url` rules.
 *
 * Rejects empty strings, leading dashes, control characters, `<scheme>::`
 * pseudo-transports, and unsupported `scheme://` helpers before a round trip.
 */
export function validateSubmoduleUrl(url: string): string | null {
  const trimmed = url.trim();
  if (!trimmed) return "Enter a URL for the submodule.";
  if (trimmed.startsWith("-")) return "A submodule URL cannot start with '-'.";
  for (const char of trimmed) {
    const code = char.codePointAt(0) ?? 0;
    if (code < 0x20 || code === 0x7f) {
      return "A submodule URL cannot contain control characters.";
    }
  }
  if (/^[a-zA-Z0-9+.-]*::/.test(trimmed)) {
    return "That transport is not supported. Use http(s), ssh, git, file, or a local path.";
  }
  const schemeMatch = /^([a-zA-Z][a-zA-Z0-9+.-]*):\/\//.exec(trimmed);
  if (schemeMatch && !ALLOWED_URL_SCHEMES.has(schemeMatch[1].toLowerCase())) {
    return "That transport is not supported. Use http(s), ssh, git, file, or a local path.";
  }
  return null;
}

/**
 * Client-side path validation mirroring the backend's `validate_submodule_path` rules.
 *
 * Ensures the target path stays relative inside the superproject across both
 * POSIX and Windows spellings.
 */
export function validateSubmodulePath(path: string): string | null {
  const trimmed = path.trim();
  if (!trimmed) return "Enter a relative path for the submodule.";
  for (const char of trimmed) {
    const code = char.codePointAt(0) ?? 0;
    if (code < 0x20 || code === 0x7f) {
      return "A submodule path cannot contain control characters.";
    }
  }
  if (trimmed.startsWith("-")) return "A submodule path cannot start with '-'.";
  if (
    trimmed.startsWith("/") ||
    trimmed.startsWith("\\") ||
    /^[a-zA-Z]:/.test(trimmed)
  ) {
    return "A submodule path must be relative to the repository.";
  }
  for (const segment of trimmed.split(/[/\\]/)) {
    if (segment === "..") {
      return "A submodule path cannot escape the repository with '..'.";
    }
  }
  return null;
}

/** True for changes that discard a checked-out submodule's contents or remove its entry. */
export function isDestructiveSubmoduleChange(change: SubmoduleChange): boolean {
  return change.kind === "deinit" || change.kind === "remove";
}

/**
 * Whether deinit would remove a working copy.
 *
 * An uninitialized submodule has no checkout to discard; offering deinit
 * there would present a button that git treats as a no-op or an error.
 * Force is never implied here — the caller must pass `force: false` unless
 * the user confirmed a discard of known dirty files, and we have no dirty
 * scan for submodules, so force stays false.
 */
export function canDeinit(sub: SubmoduleInfo): boolean {
  return sub.state !== "Uninitialized";
}

/** True when `.gitmodules` has a URL this submodule can sync from. */
export function canSync(sub: SubmoduleInfo): boolean {
  return Boolean(sub.url) && !sub.orphaned;
}

/** True when the submodule is initialized and has a `.gitmodules` URL to fetch remote updates from. */
export function canUpdateRemote(sub: SubmoduleInfo): boolean {
  return sub.state !== "Uninitialized" && Boolean(sub.url) && !sub.orphaned;
}

/** True when the submodule has an initialized checkout that can be opened as a repository tab. */
export function canOpenSubmodule(sub: SubmoduleInfo): boolean {
  return sub.state !== "Uninitialized";
}

/** True when the submodule can be removed from the superproject. */
export function canRemoveSubmodule(_sub: SubmoduleInfo): boolean {
  return true;
}

/**
 * Joins a superproject path with a validated relative submodule path so the
 * submodule can be opened directly in a repository tab.
 */
export function resolveSubmoduleRepoPath(
  repoPath: string,
  submodulePath: string,
): string | null {
  const base = repoPath.trim().replace(/[/\\]+$/, "");
  if (!base) return null;
  if (validateSubmodulePath(submodulePath) !== null) return null;
  const rel = submodulePath.trim().replace(/^[/\\]+/, "");
  const usesWindowsSep = base.includes("\\") && !base.includes("/");
  const sep = usesWindowsSep ? "\\" : "/";
  const normalizedRel = usesWindowsSep
    ? rel.replaceAll("/", "\\")
    : rel.replaceAll("\\", "/");
  return `${base}${sep}${normalizedRel}`;
}

export function submoduleChangeConsequence(change: SubmoduleChange): string {
  switch (change.kind) {
    case "add":
      return `Clones '${change.url}' into '${change.path}'${change.branch ? ` on branch '${change.branch}'` : ""} and stages it in .gitmodules.`;
    case "update":
      if (change.remote) {
        return change.path
          ? "Fetches and checks out the latest remote commit for this submodule."
          : "Fetches and checks out the latest remote commits for every submodule.";
      }
      return change.path
        ? "Clones and checks out this submodule at the commit this repository records."
        : "Clones and checks out every submodule at the commits this repository records.";
    case "sync":
      return "Rewrites each submodule's configured URL from .gitmodules — the fix after an upstream moves.";
    case "deinit":
      return `Removes the working copy at '${change.path}'. Uncommitted changes inside it are lost; the recorded commit in this repository is untouched.`;
    case "remove":
      return `Deinitializes '${change.path}', removes it from the repository and .gitmodules, and deletes its cached git directory. Uncommitted changes inside it will block removal.`;
  }
}

/**
 * One line for the whole set.
 *
 * Leads with what is broken. A repository with no submodules says so plainly
 * rather than rendering an empty list with no explanation.
 */
export function describeSubmodules(subs: readonly SubmoduleInfo[]): string {
  if (subs.length === 0) return "This repository has no submodules.";
  const needing = subs.filter(needsAttention);
  if (needing.length === 0) {
    return subs.length === 1
      ? "1 submodule, up to date."
      : `${subs.length} submodules, all up to date.`;
  }
  const uninitialized = needing.filter((s) => s.state === "Uninitialized").length;
  if (uninitialized === needing.length) {
    return `${uninitialized} of ${subs.length} submodule${subs.length === 1 ? "" : "s"} not initialized.`;
  }
  const verb = needing.length === 1 ? "needs" : "need";
  return `${needing.length} of ${subs.length} submodule${subs.length === 1 ? "" : "s"} ${verb} attention.`;
}

/**
 * Submodules that a single "Initialize all" would fix.
 *
 * Orphaned entries are excluded: including them would make the bulk action
 * report a partial failure every time, for a cause the action cannot address.
 */
export function initializableSubmodules(
  subs: readonly SubmoduleInfo[],
): SubmoduleInfo[] {
  return subs.filter(canInitialize);
}

/** Worst state first, so the broken ones lead the list. */
const STATE_ORDER: readonly SubmoduleState[] = [
  "Conflicted",
  "Uninitialized",
  "CommitDiffers",
  "UpToDate",
];

export function sortSubmodules(subs: readonly SubmoduleInfo[]): SubmoduleInfo[] {
  return [...subs].sort((a, b) => {
    const byState = STATE_ORDER.indexOf(a.state) - STATE_ORDER.indexOf(b.state);
    return byState !== 0 ? byState : a.path.localeCompare(b.path);
  });
}
