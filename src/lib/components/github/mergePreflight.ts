// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The pull request head a click on Merge was about. */
export interface MergeTarget {
  repoPath: string;
  number: number;
  headOid: string;
}

export type MergePreflight<Report> =
  | { ok: true; target: MergeTarget; report: Report | null }
  | { ok: false; reason: string };

/**
 * Get the preflight report for a merge without losing what was clicked.
 *
 * Reading the report can take seconds, and the detail reloads in place
 * meanwhile when the listing moves. The target is therefore taken once, before
 * the wait, and compared after it: a head that arrived during the wait was
 * never on screen when Merge was pressed, and its own clean preflight would
 * otherwise let it through.
 *
 * A null report is returned only when the read failed (`failed()`), as before:
 * the backend runs its own preflight. A read that another one superseded is
 * "not checked yet"; it is asked for once more, then the merge stops.
 */
export async function preflightForMerge<Report>(io: {
  current: () => MergeTarget | null;
  loaded: Report | null;
  load: () => Promise<Report | null>;
  failed: () => boolean;
}): Promise<MergePreflight<Report>> {
  const target = io.current();
  if (!target) return { ok: false, reason: "The pull request is not loaded. Try Merge again." };
  let report = io.loaded;
  for (let attempt = 0; !report && attempt < 2; attempt += 1) {
    report = await io.load();
    const now = io.current();
    if (now?.repoPath !== target.repoPath || now.number !== target.number || now.headOid !== target.headOid) {
      return {
        ok: false,
        reason: "The pull request changed while its preflight was running. Look at the new commits, then try Merge again.",
      };
    }
    if (!report && io.failed()) break;
  }
  if (!report && !io.failed()) {
    return { ok: false, reason: "The preflight check was still being refreshed. Try Merge again." };
  }
  return { ok: true, target, report };
}
