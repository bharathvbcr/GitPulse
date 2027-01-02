// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Shared wire shapes for the local delta-scoped AST deduplication engine.
 *
 * Declared once here so `campaigns/client.ts` (Best-of-N comparison matrices)
 * and `stores/lappiStore.ts` (PR triage batch reports) share one canonical
 * definition (`wire-type-locality-contract`). Mirrors `DedupMatchKind` and
 * `DedupCluster` in `src-tauri/src/engine/diff_dedup.rs`.
 */

export type DedupMatchKind =
  | "patch_id"
  | "type1_exact"
  | "type2_structural"
  | "type3_near_clone";

export interface DedupCluster {
  match_kind: DedupMatchKind;
  deterministic: boolean;
  similarity: number;
  canonical_id: string;
  member_ids: string[];
  patch_id?: string;
  fingerprint_hash?: string;
}
