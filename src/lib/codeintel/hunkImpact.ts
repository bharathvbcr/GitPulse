/**
 * Pure helpers for mapping diff hunks to `cmd_codeintel_hunk_impact` ranges,
 * formatting honest `UnattributedReason` badges/callouts, and composing
 * per-file hunk-impact payloads into `ComposedBlastRadius`.
 */

import type { UnifiedDiffHunk, UnifiedPatchFile } from "../diff/unifiedPatch";
import type { ComposedBlastLayer, ComposedBlastRadius } from "./blastCompose";
import { nodeLabel } from "./codeMap";
import type {
  CodeintelBlastImpactedSymbol,
  CodeintelBlastModule,
  CodeintelBlastTest,
  CodeintelBlastUnattributed,
  CodeintelHunkImpactItem,
  CodeintelHunkImpactPayload,
  CodeintelHunkRange,
} from "./types";
import { summarizeWalkIncomplete } from "./walkIncomplete";

const HUNK_HEADER_RE = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;

/** Stable lookup key for one hunk in a file. */
export function hunkImpactKey(filePath: string, startLine: number, endLine: number): string {
  return `${filePath}:${startLine}-${endLine}`;
}

/**
 * Derive a `{ file_path, start_line, end_line }` range from a `@@ -a,b +c,d @@`
 * hunk header. Deletion-only hunks (`+c,0`) preserve `start_line: 0, end_line: 0`
 * so the Rust backend can classify them as `no_post_image_lines`.
 */
export function hunkRangeFromHeader(filePath: string, header: string): CodeintelHunkRange {
  const m = HUNK_HEADER_RE.exec(header);
  if (!m) {
    return { file_path: filePath, start_line: 1, end_line: 1 };
  }
  const newStart = Number.parseInt(m[3] ?? "0", 10);
  const newCount = m[4] === undefined ? 1 : Number.parseInt(m[4], 10);
  if (newCount === 0 || newStart === 0) {
    return { file_path: filePath, start_line: 0, end_line: 0 };
  }
  return {
    file_path: filePath,
    start_line: newStart,
    end_line: Math.max(newStart, newStart + newCount - 1),
  };
}

/** Extract `CodeintelHunkRange` for one `UnifiedDiffHunk`. */
export function unifiedHunkRange(filePath: string, hunk: UnifiedDiffHunk): CodeintelHunkRange {
  const fromHeader = hunkRangeFromHeader(filePath, hunk.header);
  if (fromHeader.start_line > 0) return fromHeader;
  // Fall back to observed newLine numbers in the hunk body if header was non-standard.
  let minLine = Number.POSITIVE_INFINITY;
  let maxLine = 0;
  for (const line of hunk.lines) {
    if (line.newLine != null && line.newLine > 0) {
      if (line.newLine < minLine) minLine = line.newLine;
      if (line.newLine > maxLine) maxLine = line.newLine;
    }
  }
  if (Number.isFinite(minLine) && maxLine >= minLine) {
    return { file_path: filePath, start_line: minLine, end_line: maxLine };
  }
  return fromHeader;
}

/** Extract all hunk ranges for one `UnifiedPatchFile`. */
export function rangesForUnifiedFile(file: UnifiedPatchFile): CodeintelHunkRange[] {
  if (file.binary || file.hunks.length === 0) return [];
  return file.hunks.map((hunk) => unifiedHunkRange(file.path, hunk));
}

/** Index a `CodeintelHunkImpactPayload`'s items by `hunkImpactKey`. */
export function indexHunkImpacts(
  payload: CodeintelHunkImpactPayload | null | undefined,
): Map<string, CodeintelHunkImpactItem> {
  const map = new Map<string, CodeintelHunkImpactItem>();
  if (!payload) return map;
  for (const item of payload.hunks) {
    map.set(hunkImpactKey(item.file_path, item.start_line, item.end_line), item);
  }
  return map;
}

/** Human-readable short badge label for an `UnattributedReasonKind`. */
export function unattributedBadgeLabel(reasonKind: string): string {
  switch (reasonKind) {
    case "outside_every_symbol":
      return "Unattributed: outside indexed symbol";
    case "file_not_indexed":
      return "Unattributed: file not indexed";
    case "basis_mismatch":
      return "Unattributed: basis mismatch";
    case "beyond_end_of_file":
      return "Unattributed: beyond end of file";
    case "no_post_image_lines":
      return "Unattributed: deletion only";
    case "content_unavailable":
      return "Unattributed: content unavailable";
    default:
      return `Unattributed: ${reasonKind.replace(/_/g, " ")}`;
  }
}

/** Detailed one-line callout sentence for an unattributed range. */
export function unattributedCalloutText(entry: CodeintelBlastUnattributed): string {
  const range =
    entry.end_line != null && entry.end_line > entry.start_line
      ? `Lines ${entry.start_line}-${entry.end_line}`
      : `Line ${entry.start_line}`;

  if (entry.reason_kind === "outside_every_symbol") {
    const nearest = entry.nearest_symbol
      ? ` (nearest: ${nodeLabel(entry.nearest_symbol).symbol}${
          entry.lines_away != null ? `, ${entry.lines_away} ${entry.lines_away === 1 ? "line" : "lines"} away` : ""
        })`
      : "";
    return `${range} fell outside indexed symbols${nearest} — impact is a lower bound.`;
  }

  if (entry.reason_kind === "basis_mismatch") {
    return `${entry.reason} — shown as a file-level estimate at indexed HEAD rather than a hunk lower bound.`;
  }

  if (entry.reason_kind === "file_not_indexed") {
    return `${entry.path} is not in the DevMap index — impact is a lower bound.`;
  }

  if (entry.reason_kind === "beyond_end_of_file") {
    return `${range} extends past the indexed file length — impact is a lower bound.`;
  }

  if (entry.reason_kind === "no_post_image_lines") {
    return `${range} is deletion-only with no post-image lines — impact is a lower bound.`;
  }

  return `${range}: ${entry.reason} — impact is a lower bound.`;
}

/** Group a hunk's impacted symbols by hop distance (1, 2, ...). */
export function groupImpactedByHop(
  impacted: readonly CodeintelBlastImpactedSymbol[],
): Array<{ hop: number; symbols: CodeintelBlastImpactedSymbol[] }> {
  const byHop = new Map<number, CodeintelBlastImpactedSymbol[]>();
  for (const sym of impacted) {
    const hop = Math.max(1, sym.distance);
    const list = byHop.get(hop);
    if (list) list.push(sym);
    else byHop.set(hop, [sym]);
  }
  return [...byHop.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([hop, symbols]) => ({ hop, symbols }));
}

function signalSeverity(signal: string): number {
  switch (signal) {
    case "stale":
      return 4;
    case "none":
      return 3;
    case "changed":
      return 2;
    case "unavailable":
      return 1;
    default:
      return 0;
  }
}

export interface ComposeHunkImpactOptions {
  /** True when the upstream forge diff payload was truncated before analysis. */
  diffTruncated?: boolean;
  /** Number of files omitted past the forge truncation cut, when known. */
  skippedFiles?: number | null;
  /** True when the patch revision was fetched separately from PR metadata and could not be verified. */
  patchBasisUnverified?: boolean;
}

/**
 * Compose one or more per-file `CodeintelHunkImpactPayload` responses into a
 * `ComposedBlastRadius` suitable for `BlastRadiusPanel.svelte`.
 *
 * Keeps `file_fallback` hunk reach out of exact lower-bound `total_impacted`
 * totals, and propagates forge truncation (`diffTruncated` / `skippedFiles`)
 * and unverified patch basis metadata into `layers_truncated` and `walk_incomplete`.
 */
export function composeHunkImpactPayloads(
  payloads: readonly CodeintelHunkImpactPayload[],
  filePaths: readonly string[] = [],
  options: ComposeHunkImpactOptions = {},
): ComposedBlastRadius {
  const diffTruncated = Boolean(options.diffTruncated);
  const skippedFiles =
    typeof options.skippedFiles === "number" && Number.isFinite(options.skippedFiles) && options.skippedFiles > 0
      ? Math.trunc(options.skippedFiles)
      : undefined;
  const patchBasisUnverified = Boolean(options.patchBasisUnverified);

  if (payloads.length === 0) {
    const emptyWalkParts: string[] = [];
    if (diffTruncated) {
      emptyWalkParts.push(
        skippedFiles
          ? `Patch truncated by forge (${skippedFiles} ${skippedFiles === 1 ? "file" : "files"} omitted) — blast summary covers loaded files only`
          : "Patch truncated by forge — blast summary covers loaded files only",
      );
    }
    return {
      available: false,
      reason: "no hunks to analyze",
      seeds: [...filePaths],
      unmatched_targets: [],
      total_impacted: 0,
      overlap_possible: false,
      layers: [],
      layers_truncated: diffTruncated,
      walk_incomplete: summarizeWalkIncomplete(emptyWalkParts),
      unavailable_seeds: [],
      cancelled_seeds: 0,
      affected_tests: [],
      modules: [],
      unattributed: [],
      ...(diffTruncated ? { forge_truncated: true } : {}),
      ...(skippedFiles ? { skipped_files: skippedFiles } : {}),
      file_fallback_hunks: 0,
      indexed_head: null,
    };
  }

  let anyAvailable = false;
  const reasons: string[] = [];
  const walkParts: Array<string | null | undefined> = [];
  const seedNames = new Set<string>();
  const unmatched = new Set<string>();
  const unavailableSeeds: Array<{ seed: string; reason: string }> = [];
  let cancelledSeeds = 0;
  let layersTruncated = diffTruncated;
  let fileFallbackHunks = 0;
  let indexedHead: string | null = null;

  if (diffTruncated) {
    walkParts.push(
      skippedFiles
        ? `Patch truncated by forge (${skippedFiles} ${skippedFiles === 1 ? "file" : "files"} omitted) — blast summary covers loaded files only`
        : "Patch truncated by forge — blast summary covers loaded files only",
    );
  }
  if (patchBasisUnverified) {
    walkParts.push(
      "Couldn't verify PR patch revision (fetched separately from PR metadata)",
    );
  }

  const impactedMap = new Map<string, CodeintelBlastImpactedSymbol>();
  const testsMap = new Map<string, CodeintelBlastTest>();
  const modulesMap = new Map<string, CodeintelBlastModule>();
  const unattributed: CodeintelBlastUnattributed[] = [];
  const unattrSeen = new Set<string>();

  for (let i = 0; i < payloads.length; i += 1) {
    const payload = payloads[i]!;
    if (!payload.response.available) {
      const rawReason = payload.response.reason ?? "hunk impact unavailable";
      reasons.push(rawReason);
      unavailableSeeds.push({ seed: filePaths[i] ?? `batch[${i}]`, reason: rawReason });
      if (rawReason.toLowerCase().includes("cancel")) {
        cancelledSeeds += 1;
      }
      continue;
    }

    anyAvailable = true;
    if (!indexedHead && payload.scope?.indexed_head) {
      indexedHead = payload.scope.indexed_head;
    }
    if (payload.response.truncated) layersTruncated = true;
    if (payload.response.walk_incomplete) walkParts.push(payload.response.walk_incomplete);
    if (payload.scope?.refusals.length) {
      for (const r of payload.scope.refusals) walkParts.push(r);
    }

    if (payload.hunks.length > 0) {
      for (const h of payload.hunks) {
        if (h.basis_mode === "file_fallback") {
          fileFallbackHunks += 1;
          continue;
        }
        for (const s of h.seeds) seedNames.add(s.qualified_name);
        for (const sym of h.impacted) {
          const prev = impactedMap.get(sym.qualified_name);
          if (!prev || sym.distance < prev.distance) {
            impactedMap.set(sym.qualified_name, sym);
          }
        }
        for (const test of h.affected_tests) {
          const prev = testsMap.get(test.path);
          if (!prev || test.distance < prev.distance) {
            testsMap.set(test.path, test);
          }
        }
        for (const mod of h.modules) {
          const prev = modulesMap.get(mod.path);
          if (!prev) {
            modulesMap.set(mod.path, { ...mod });
          } else {
            prev.files = Math.max(prev.files, mod.files);
            prev.symbols = Math.max(prev.symbols, mod.symbols);
            prev.nearest_distance = Math.min(prev.nearest_distance, mod.nearest_distance);
            prev.changed = prev.changed || mod.changed;
            if (signalSeverity(mod.test_signal) > signalSeverity(prev.test_signal)) {
              prev.test_signal = mod.test_signal;
            }
          }
        }
      }
    } else {
      for (const sym of payload.impacted) {
        const prev = impactedMap.get(sym.qualified_name);
        if (!prev || sym.distance < prev.distance) {
          impactedMap.set(sym.qualified_name, sym);
        }
      }
      for (const test of payload.affected_tests) {
        const prev = testsMap.get(test.path);
        if (!prev || test.distance < prev.distance) {
          testsMap.set(test.path, test);
        }
      }
      for (const mod of payload.modules) {
        const prev = modulesMap.get(mod.path);
        if (!prev) {
          modulesMap.set(mod.path, { ...mod });
        } else {
          prev.files = Math.max(prev.files, mod.files);
          prev.symbols = Math.max(prev.symbols, mod.symbols);
          prev.nearest_distance = Math.min(prev.nearest_distance, mod.nearest_distance);
          prev.changed = prev.changed || mod.changed;
          if (signalSeverity(mod.test_signal) > signalSeverity(prev.test_signal)) {
            prev.test_signal = mod.test_signal;
          }
        }
      }
    }
    for (const u of payload.unattributed) {
      const key = `${u.path}:${u.start_line}-${u.end_line ?? ""}:${u.reason_kind}`;
      if (!unattrSeen.has(key)) {
        unattrSeen.add(key);
        unattributed.push(u);
      }
      if (u.reason_kind === "file_not_indexed") {
        unmatched.add(u.path);
      }
    }
  }

  const byHop = groupImpactedByHop([...impactedMap.values()]);
  const layers: ComposedBlastLayer[] = byHop.map(({ hop, symbols }) => ({
    depth: hop,
    nodes: symbols.slice(0, 50).map((s) => s.qualified_name),
    node_count: symbols.length,
    nodes_omitted: Math.max(0, symbols.length - 50),
    lowest_confidence: null,
  }));

  const affected_tests = [...testsMap.values()].sort(
    (a, b) => a.distance - b.distance || a.path.localeCompare(b.path),
  );
  const modules = [...modulesMap.values()].sort(
    (a, b) =>
      Number(b.changed) - Number(a.changed) ||
      a.nearest_distance - b.nearest_distance ||
      a.path.localeCompare(b.path),
  );

  return {
    available: anyAvailable,
    reason: anyAvailable ? null : summarizeWalkIncomplete(reasons) ?? "hunk impact unavailable",
    seeds: seedNames.size > 0 ? [...seedNames] : [...filePaths],
    unmatched_targets: [...unmatched],
    total_impacted: impactedMap.size,
    overlap_possible: false,
    layers,
    layers_truncated: layersTruncated,
    walk_incomplete: summarizeWalkIncomplete(walkParts),
    unavailable_seeds: unavailableSeeds,
    cancelled_seeds: cancelledSeeds,
    affected_tests,
    modules,
    unattributed,
    ...(diffTruncated ? { forge_truncated: true } : {}),
    ...(skippedFiles ? { skipped_files: skippedFiles } : {}),
    file_fallback_hunks: fileFallbackHunks,
    indexed_head: indexedHead,
  };
}
