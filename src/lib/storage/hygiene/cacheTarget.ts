// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { CacheEntry } from "./types";

/** Id prefix of a compiler cache an earlier beta left in a repository's Git folder; the backend's target prefix too. */
const OLD_COMPILER_CACHE = "old-compiler-cache:";

/**
 * The target `cmd_hygiene_prepare` takes for an entry of the shared-cache list.
 * An old compiler cache's id is its target. Any other entry only a person may
 * remove is a profile backup.
 */
export function hygieneTarget(entry: Pick<CacheEntry, "id" | "confirm_only">): string {
  if (entry.id.startsWith(OLD_COMPILER_CACHE)) return entry.id;
  return `${entry.confirm_only ? "backup" : "cache"}:${entry.id}`;
}
