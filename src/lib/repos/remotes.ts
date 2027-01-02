// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Remotes, as the UI sees them.
 *
 * Two things matter here beyond listing names. First, **a push URL that
 * differs from the fetch URL must be visible** — a repository configured to
 * fetch from upstream and push to a fork is a normal setup, and one configured
 * to push somewhere unexpected is a serious problem; both look identical if
 * the two URLs are collapsed into one field.
 *
 * Second, **credentials must never be rendered.** A remote URL may legally
 * carry `https://user:token@host/...`, and that token would otherwise be shown
 * on screen, copied into screenshots, and pasted into issue reports.
 */

/** Mirrors the Rust `RemoteInfo`. */
export interface RemoteInfo {
  name: string;
  /** Display form: the backend has already removed any password or token. */
  fetch_url: string | null;
  /** Display form, like `fetch_url`. */
  push_url: string | null;
  /** Either URL embeds a password or token the display form dropped. */
  has_credentials: boolean;
  tracking_branches: number;
  is_default: boolean;
}

/** Mirrors the Rust `RemoteChange`, an internally tagged enum. */
export type RemoteChange =
  | { kind: "add"; name: string; url: string }
  | { kind: "remove"; name: string }
  | { kind: "rename"; name: string; new_name: string }
  | { kind: "seturl"; name: string; url: string; push: boolean; drop_credentials?: boolean }
  | { kind: "prune"; name: string }
  | { kind: "clearpushurl"; name: string };

/** Mirrors the Rust `FetchOptions` struct in `git_writer.rs`. */
export interface FetchOptions {
  /** Override `--prune`. Omit or `null` to keep default behavior. */
  prune?: boolean | null;
  /** Fetch all tags from the remote (`--tags`). */
  tags?: boolean;
  /**
   * Prune local tags absent from the remote (`--prune-tags`, implies `--prune`).
   * The backend refuses it without a named remote, and without
   * `confirmed_prune_tags` when it would delete anything.
   */
  prune_tags?: boolean;
  /** The `token` of the `PruneTagsPreview` the person confirmed. */
  confirmed_prune_tags?: string | null;
  /** Deepen a shallow repository by N commits (`--deepen <N>`). */
  deepen?: number | null;
  /** Convert a shallow repository into a full clone (`--unshallow`). */
  unshallow?: boolean;
}

/** Mirrors the Rust `PushOptions` struct in `git_writer.rs`. */
export interface PushOptions {
  /** Push annotated tags reachable from the pushed commits (`--follow-tags`). */
  follow_tags?: boolean;
  /** Require the remote to update all refs or none (`--atomic`). */
  atomic?: boolean;
}

/** Matches Rust `MAX_CLONE_DEPTH` for `--deepen` validation. */
export const MAX_FETCH_DEEPEN = 1_000_000;

/**
 * Parses a user-entered `--deepen` count into `null` (blank), a valid integer
 * in `1..=MAX_FETCH_DEEPEN`, or `"invalid"`.
 */
export function parseFetchDeepen(raw: string | number | null | undefined): number | null | "invalid" {
  const text = raw == null ? "" : String(raw).trim();
  if (text === "") return null;
  if (!/^\d+$/.test(text)) return "invalid";
  const value = Number(text);
  if (!Number.isSafeInteger(value) || value < 1 || value > MAX_FETCH_DEEPEN) return "invalid";
  return value;
}

/** Mirrors the Rust `PruneTagsPreview`: the local tags a tag-pruning fetch would delete. */
export interface PruneTagsPreview {
  remote: string;
  /** The first names only; `total` counts them all. */
  tags: string[];
  total: number;
  token: string;
}

/**
 * Reads a `cmd_fetch_prune_tags_preview` payload, or throws. An unreadable
 * answer must never pass for "no tags would be deleted".
 */
export function parsePruneTagsPreview(value: unknown): PruneTagsPreview {
  const rec = (value ?? {}) as Partial<Record<keyof PruneTagsPreview, unknown>>;
  const { remote, tags, total, token } = rec;
  if (
    typeof remote !== "string" ||
    typeof token !== "string" ||
    token === "" ||
    typeof total !== "number" ||
    !Array.isArray(tags) ||
    !tags.every((tag): tag is string => typeof tag === "string") ||
    tags.length > total ||
    (total > 0 && tags.length === 0)
  ) {
    throw new Error("The list of tags to delete was not readable.");
  }
  return { remote, tags, total, token };
}

/** Tag names spelled out in the confirmation; the rest are counted. */
const NAMED_PRUNE_TAGS = 10;

/** What a tag-pruning fetch will delete, for the confirmation body. */
export function pruneTagsConsequence(preview: PruneTagsPreview): string {
  const one = preview.total === 1;
  const named = preview.tags.slice(0, NAMED_PRUNE_TAGS);
  const rest = preview.total - named.length;
  const names = named.join(", ") + (rest > 0 ? ` and ${rest.toLocaleString()} more` : "");
  return `Deletes ${preview.total.toLocaleString()} local ${one ? "tag" : "tags"} that '${preview.remote}' does not have: ${names}. A tag that was never pushed exists only here and cannot be brought back.`;
}

/** What pressing Fetch with "Prune tags" on does next. */
export type PruneTagsStep =
  | { kind: "fetch"; confirmed: string }
  | { kind: "confirm"; preview: PruneTagsPreview };

/**
 * Fetches at once only when the person has just confirmed this remote's list,
 * or when there is nothing to delete. Otherwise the list has to be shown first.
 * A comparison that failed throws, so no fetch follows it.
 */
export async function nextPruneTagsStep(
  remote: string,
  shown: PruneTagsPreview | null,
  read: (remote: string) => Promise<PruneTagsPreview>,
): Promise<PruneTagsStep> {
  if (shown?.remote === remote) return { kind: "fetch", confirmed: shown.token };
  const preview = await read(remote);
  return preview.total === 0
    ? { kind: "fetch", confirmed: preview.token }
    : { kind: "confirm", preview };
}

/**
 * Where a push of one branch goes. Mirrors `PushDestination` in
 * src-tauri/src/engine/remotes.rs: `url` is in display form, without credentials.
 */
export interface PushDestination {
  remote: string;
  url: string;
}

/** Wire shape of `cmd_list_remotes`. A bare array could not say when the cap cut remotes. */
export interface RemoteList {
  remotes: RemoteInfo[];
  truncated: boolean;
}

/**
 * Unwraps a `cmd_list_remotes` payload.
 *
 * A bare array or a missing `truncated` flag is a failed read, not "no
 * remotes". Folding those into an empty list is how a truncated config
 * comes to look like a local-only repository.
 */
export function parseRemoteList(value: unknown): {
  remotes: RemoteInfo[];
  truncated: boolean;
  failed: boolean;
} {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    return { remotes: [], truncated: false, failed: true };
  }
  const rec = value as { remotes?: unknown; truncated?: unknown };
  if (!Array.isArray(rec.remotes) || typeof rec.truncated !== "boolean") {
    return { remotes: [], truncated: false, failed: true };
  }
  const remotes: RemoteInfo[] = [];
  for (const item of rec.remotes) {
    if (!item || typeof item !== "object" || Array.isArray(item)) {
      return { remotes: [], truncated: false, failed: true };
    }
    const r = item as {
      name?: unknown;
      fetch_url?: unknown;
      push_url?: unknown;
      has_credentials?: unknown;
      tracking_branches?: unknown;
      is_default?: unknown;
    };
    if (
      typeof r.name !== "string" ||
      typeof r.tracking_branches !== "number" ||
      typeof r.is_default !== "boolean" ||
      typeof r.has_credentials !== "boolean"
    ) {
      return { remotes: [], truncated: false, failed: true };
    }
    remotes.push({
      name: r.name,
      fetch_url: typeof r.fetch_url === "string" ? r.fetch_url : null,
      push_url: typeof r.push_url === "string" ? r.push_url : null,
      has_credentials: r.has_credentials,
      tracking_branches: r.tracking_branches,
      is_default: r.is_default,
    });
  }
  return { remotes, truncated: rec.truncated, failed: false };
}

/**
 * True when this remote fetches from one place and pushes to another.
 *
 * Surfaced prominently: it is either a deliberate fork workflow the user wants
 * confirmed, or a misconfiguration that sends work to the wrong repository.
 */
export function hasSplitUrls(remote: RemoteInfo): boolean {
  return Boolean(remote.push_url && remote.push_url !== remote.fetch_url);
}

/** Host portion of a remote URL, for a compact secondary label. */
export function remoteHost(url: string | null): string | null {
  if (!url) return null;
  const scheme = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/(?:[^/@]*@)?([^/:]+)/.exec(url);
  if (scheme) return scheme[1];
  // scp-style `git@github.com:owner/repo.git`
  const scp = /^(?:[^@/]+@)?([^/:]+):(?!\/)/.exec(url);
  if (scp) return scp[1];
  return null;
}

/**
 * Client-side validation, mirroring the backend's rules so the user is told
 * before a round trip. The backend still validates — this is a courtesy layer,
 * never the enforcement.
 */
export function validateRemoteName(name: string): string | null {
  const trimmed = name.trim();
  if (!trimmed) return "Enter a name for the remote.";
  if (trimmed.startsWith("-")) return "A remote name cannot start with '-'.";
  if (trimmed.includes("..")) return "A remote name cannot contain '..'.";
  if (/[\s~^:?*[\\\0]/.test(trimmed)) return "A remote name cannot contain spaces or ~^:?*[\\.";
  if (trimmed.startsWith(".") || trimmed.endsWith(".") || trimmed.endsWith("/")) {
    return "A remote name cannot start or end with '.' or end with '/'.";
  }
  if (trimmed.endsWith(".lock")) return "A remote name cannot end with '.lock'.";
  return null;
}

export function validateRemoteUrl(url: string): string | null {
  const trimmed = url.trim();
  if (!trimmed) return "Enter a URL for the remote.";
  if (trimmed.startsWith("-")) return "A remote URL cannot start with '-'.";
  // A codepoint loop rather than a regex range: the range was written with
  // literal control BYTES in the source, which are invisible in editors and
  // diffs and are silently rewritten by any tool that normalizes whitespace —
  // a change that would weaken this check without showing up in review.
  for (const char of trimmed) {
    const code = char.codePointAt(0) ?? 0;
    if (code < 0x20 || code === 0x7f) {
      return "A remote URL cannot contain control characters.";
    }
  }
  // `ext::`, `transport::` and friends run an arbitrary helper program.
  if (/^[a-zA-Z0-9+.-]*::/.test(trimmed)) {
    return "That transport is not supported. Use http(s), ssh, git, file, or a local path.";
  }
  return null;
}

/**
 * True for changes that can lose data or redirect work, and so need confirming.
 *
 * `remove` discards the remote-tracking branches it owns; `prune` deletes refs;
 * `seturl` silently redirects where every future push lands, which is the most
 * consequential of the three and the least obviously dangerous.
 */
export function isDestructiveRemoteChange(change: RemoteChange): boolean {
  return (
    change.kind === "remove" ||
    change.kind === "prune" ||
    change.kind === "seturl" ||
    change.kind === "clearpushurl"
  );
}

/** What the change will do, for the confirmation body. */
export function remoteChangeConsequence(change: RemoteChange): string {
  switch (change.kind) {
    case "add":
      return `Adds '${change.name}'. Nothing is fetched until you fetch it.`;
    case "remove":
      return `Removes '${change.name}' and every remote-tracking branch under it. Your local branches and commits are untouched.`;
    case "rename":
      return `Renames '${change.name}' to '${change.new_name}' and moves its remote-tracking branches with it.`;
    case "seturl":
      return change.push
        ? `Every future push to '${change.name}' will go to this URL instead.`
        : `Every future fetch from '${change.name}' will come from this URL instead. Pushes follow it too unless a separate push URL is set.`;
    case "prune":
      return `Deletes remote-tracking branches under '${change.name}' whose upstream branch no longer exists. Local branches are untouched.`;
    case "clearpushurl":
      return `Removes the separate push URL for '${change.name}'. Every future push will follow the fetch URL instead.`;
  }
}

/**
 * Human summary of a remote list.
 *
 * Distinguishes "no remotes" — a local-only repository, where push and pull
 * cannot work at all — from a normal configuration, because that is the reason
 * a first-time user's push fails.
 */
export function describeRemotes(remotes: readonly RemoteInfo[]): string {
  if (remotes.length === 0) {
    return "No remotes configured — this repository exists only on this machine.";
  }
  if (remotes.length === 1) {
    const only = remotes[0];
    const host = remoteHost(only.fetch_url);
    return host ? `1 remote — ${only.name} at ${host}` : `1 remote — ${only.name}`;
  }
  return `${remotes.length} remotes configured`;
}
