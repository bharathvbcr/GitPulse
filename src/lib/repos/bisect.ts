/**
 * Inline commit-row badges for an active `git bisect`, derived from the
 * structured `BisectState` on `RepoOperation`. The Bisect workspace
 * (`../bisect/bisectStore`) owns the commands; this module only decides
 * which graph rows carry a `good` / `bad` / `skip` / `bisect HEAD` /
 * `culprit` marker.
 */

import type { RepoOperation } from "./operation";

export type BisectRowBadgeKind = "good" | "bad" | "skip" | "bisect-head" | "culprit";

export interface BisectRowBadge {
  kind: BisectRowBadgeKind;
  label: string;
  title: string;
}

/**
 * Derives inline commit-row badges (`good`, `bad`, `skip`, `bisect HEAD`,
 * `culprit`) from an active bisect `RepoOperation`, keyed by commit oid.
 */
export function bisectBadgesForOperation(
  op: RepoOperation | null | undefined,
): Map<string, BisectRowBadge[]> {
  const map = new Map<string, BisectRowBadge[]>();
  if (!op || op.kind !== "Bisect" || !op.bisect) return map;
  const info = op.bisect;

  const push = (oid: string | null | undefined, badge: BisectRowBadge) => {
    if (!oid) return;
    const list = map.get(oid) ?? [];
    if (!list.some((item) => item.kind === badge.kind)) {
      list.push(badge);
    }
    map.set(oid, list);
  };

  push(info.first_bad_oid, {
    kind: "culprit",
    label: "culprit",
    title: "First bad commit identified by git bisect",
  });
  push(info.current_oid, {
    kind: "bisect-head",
    label: "bisect HEAD",
    title: "Current commit checked out for bisect testing",
  });
  push(info.bad_ref, {
    kind: "bad",
    label: "bad",
    title: "Marked bad (refs/bisect/bad)",
  });
  for (const good of info.good_refs) {
    push(good, {
      kind: "good",
      label: "good",
      title: "Marked good (refs/bisect/good-*)",
    });
  }
  for (const skip of info.skip_refs) {
    push(skip, {
      kind: "skip",
      label: "skip",
      title: "Skipped during bisect (refs/bisect/skip-*)",
    });
  }
  return map;
}
