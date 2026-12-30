// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pure sparse-checkout models, path validation, parsing, and consequence copy.
 *
 * Mirrors Rust `engine::sparse_checkout::SparseCheckoutStatus` so `RepoPanel.svelte`
 * can validate cone paths, present non-cone pattern rules read-only, and explain
 * destructive actions without duplicating Git path rules in the component.
 */

export interface SparseCheckoutStatus {
  enabled: boolean;
  cone_mode: boolean;
  paths: string[];
}

export const EMPTY_SPARSE_STATUS: SparseCheckoutStatus = {
  enabled: false,
  cone_mode: false,
  paths: [],
};

/** Parses the IPC payload from `cmd_sparse_checkout_status` (or mutation outputs). */
export function parseSparseCheckoutStatus(value: unknown): SparseCheckoutStatus {
  if (!value || typeof value !== "object") {
    return { ...EMPTY_SPARSE_STATUS, paths: [] };
  }
  const rec = value as Record<string, unknown>;
  const enabled = typeof rec.enabled === "boolean" ? rec.enabled : false;
  const coneMode = typeof rec.cone_mode === "boolean" ? rec.cone_mode : false;
  const rawPaths = Array.isArray(rec.paths) ? rec.paths : [];
  const seen = new Set<string>();
  for (const item of rawPaths) {
    if (typeof item !== "string") continue;
    const trimmed = item.trim();
    if (trimmed.length > 0) {
      seen.add(trimmed);
    }
  }
  const paths = [...seen].sort((a, b) => a.localeCompare(b));
  return {
    enabled,
    cone_mode: enabled ? coneMode : false,
    paths: enabled ? paths : [],
  };
}

/** Normalizes a repository-relative folder path to forward slashes without trailing slashes. */
export function normalizeSparsePath(raw: string): string {
  return raw.trim().replace(/\\/g, "/").replace(/\/+$/, "");
}

/**
 * Validates a single repository-relative sparse-checkout cone directory path.
 * Mirrors Rust `worktree::normalize_sparse_rel_path`: rejects empty strings,
 * absolute paths, Windows drive prefixes, `.` / `..` segments, NUL bytes, and
 * leading `-` flags.
 */
export function validateSparsePath(raw: string): string | null {
  const trimmed = raw.trim().replace(/\\/g, "/");
  if (!trimmed) {
    return "Enter a repository-relative folder path.";
  }
  if (trimmed.includes("\0")) {
    return "Folder path cannot contain NUL characters.";
  }
  if (trimmed.startsWith("/") || /^[A-Za-z]:/.test(trimmed)) {
    return `Path "${raw.trim()}" must be repository-relative, not absolute.`;
  }
  const stripped = trimmed.replace(/\/+$/, "");
  if (!stripped) {
    return "Enter a repository-relative folder path.";
  }
  if (stripped.startsWith("-")) {
    return `Path "${raw.trim()}" cannot start with "-".`;
  }
  const segments = stripped.split("/");
  for (const segment of segments) {
    if (!segment || segment === "." || segment === "..") {
      return `Path "${raw.trim()}" contains a disallowed "." or ".." segment.`;
    }
  }
  return null;
}

/**
 * Parses a comma- or newline-separated folder input into normalized,
 * deduplicated paths, returning the first validation error encountered.
 */
export function parseSparsePathInput(raw: string): { paths: string[]; error: string | null } {
  const tokens = raw
    .split(/[,\n]+/)
    .map((part) => part.trim())
    .filter((part) => part.length > 0);
  if (tokens.length === 0) {
    return { paths: [], error: "Enter at least one repository-relative folder path." };
  }
  const unique = new Set<string>();
  for (const token of tokens) {
    const err = validateSparsePath(token);
    if (err) {
      return { paths: [], error: err };
    }
    unique.add(normalizeSparsePath(token));
  }
  return { paths: [...unique].sort((a, b) => a.localeCompare(b)), error: null };
}

/** Concise header summary for the Sparse Checkout card in `RepoPanel.svelte`. */
export function describeSparseCheckout(status: SparseCheckoutStatus): string {
  if (!status.enabled) {
    return "Full checkout";
  }
  const count = status.paths.length;
  if (!status.cone_mode) {
    return `Custom patterns · ${count} ${count === 1 ? "rule" : "rules"} (read-only)`;
  }
  if (count === 0) {
    return "Cone mode · root files only";
  }
  return `Cone mode · ${count} ${count === 1 ? "directory" : "directories"}`;
}

/** Consequence text shown before confirming `git sparse-checkout disable`. */
export function sparseDisableConsequence(status: SparseCheckoutStatus): string {
  const scope =
    status.paths.length > 0
      ? `Currently limiting this checkout to ${status.paths.length} ${status.paths.length === 1 ? "entry" : "entries"}. `
      : "";
  return `${scope}Disabling sparse checkout restores the full working tree on disk and may check out many files in large monorepos.`;
}

/** Warning text shown before replacing custom non-cone rules with cone mode. */
export function sparseSwitchToConeConsequence(status: SparseCheckoutStatus): string {
  const count = status.paths.length;
  return `This repository uses ${count} custom pattern ${count === 1 ? "rule" : "rules"} in non-cone mode. Switching to cone mode replaces those rules in .git/info/sparse-checkout.`;
}
