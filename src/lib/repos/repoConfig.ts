// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Per-repository Git config models, parsing, and curated settings metadata.
 *
 * Mirrors Rust `git_reader::ConfigScope` and `git_reader::ConfigEntry` so the
 * Repository Config card in `RepoPanel.svelte` can display effective values,
 * scope badges (local, worktree, global, system, command), and Reset-to-inherited
 * controls without duplicating git config parsing logic in the UI.
 */

export type ConfigScope = "system" | "global" | "local" | "worktree" | "command" | "unknown";

export interface ConfigEntry {
  key: string;
  value: string;
  scope: ConfigScope;
}

const VALID_SCOPES: readonly ConfigScope[] = [
  "system",
  "global",
  "local",
  "worktree",
  "command",
  "unknown",
];

/** Parses the IPC payload from `cmd_list_repo_config`. */
export function parseConfigEntries(value: unknown): ConfigEntry[] {
  if (!Array.isArray(value)) return [];
  const out: ConfigEntry[] = [];
  for (const item of value) {
    if (!item || typeof item !== "object") continue;
    const rec = item as Record<string, unknown>;
    if (typeof rec.key !== "string" || typeof rec.value !== "string") continue;
    const scope =
      typeof rec.scope === "string" && VALID_SCOPES.includes(rec.scope as ConfigScope)
        ? (rec.scope as ConfigScope)
        : "unknown";
    out.push({ key: rec.key, value: rec.value, scope });
  }
  return out;
}

export interface CuratedSelectOption {
  value: string;
  label: string;
}

export interface CuratedSelectSetting {
  key: "pull.rebase" | "fetch.prune" | "core.autocrlf" | "rerere.enabled";
  label: string;
  description: string;
  options: readonly CuratedSelectOption[];
}

export const CURATED_SELECT_SETTINGS: readonly CuratedSelectSetting[] = [
  {
    key: "pull.rebase",
    label: "pull.rebase",
    description: "How git pull integrates upstream commits by default.",
    options: [
      { value: "false", label: "false (merge)" },
      { value: "true", label: "true (rebase)" },
      { value: "merges", label: "merges (preserve merges)" },
      { value: "interactive", label: "interactive" },
    ],
  },
  {
    key: "fetch.prune",
    label: "fetch.prune",
    description: "Remove stale remote-tracking branches automatically on fetch.",
    options: [
      { value: "true", label: "true" },
      { value: "false", label: "false" },
    ],
  },
  {
    key: "core.autocrlf",
    label: "core.autocrlf",
    description: "Line-ending conversion between working tree and Git index.",
    options: [
      { value: "false", label: "false (no conversion)" },
      { value: "input", label: "input (CRLF to LF on commit)" },
      { value: "true", label: "true (convert both ways)" },
    ],
  },
  {
    key: "rerere.enabled",
    label: "rerere.enabled",
    description: "Reuse recorded conflict resolutions across rebases and merges.",
    options: [
      { value: "true", label: "true" },
      { value: "false", label: "false" },
    ],
  },
] as const;

/**
 * Returns the effective entry for a single-valued key.
 * `git config --list` outputs entries in reading order, so the last match wins.
 */
export function effectiveConfigEntry(entries: readonly ConfigEntry[], key: string): ConfigEntry | null {
  const target = key.toLowerCase();
  let match: ConfigEntry | null = null;
  for (const entry of entries) {
    if (entry.key.toLowerCase() === target) {
      match = entry;
    }
  }
  return match;
}

/** Returns the local-scope entry for a key, or null when not overridden locally. */
export function localConfigEntry(entries: readonly ConfigEntry[], key: string): ConfigEntry | null {
  const target = key.toLowerCase();
  let match: ConfigEntry | null = null;
  for (const entry of entries) {
    if (entry.scope === "local" && entry.key.toLowerCase() === target) {
      match = entry;
    }
  }
  return match;
}

/** Human-readable scope badge label. */
export function scopeBadgeLabel(scope: ConfigScope | null): string {
  switch (scope) {
    case "local":
      return "local";
    case "worktree":
      return "worktree";
    case "global":
      return "global";
    case "system":
      return "system";
    case "command":
      return "command";
    case "unknown":
      return "other";
    case null:
      return "default";
  }
}

/** Summary line for the Repository Config card header. */
export function describeRepoConfig(entries: readonly ConfigEntry[]): string {
  const localKeys = new Set(
    entries.filter((entry) => entry.scope === "local").map((entry) => entry.key.toLowerCase()),
  );
  if (localKeys.size === 0) return "No local overrides";
  return `${localKeys.size} local setting${localKeys.size === 1 ? "" : "s"}`;
}

/** Summary line for the Local Exclude card header. */
export function describeGitExclude(content: string): string {
  const rules = content
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !line.startsWith("#"));
  if (rules.length === 0) return "No local exclude rules";
  return `${rules.length} active rule${rules.length === 1 ? "" : "s"}`;
}
