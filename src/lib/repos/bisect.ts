/**
 * Frontend types, row badge derivation, and panel coordination for `git bisect`.
 */

import { writable } from "svelte/store";
import type { BisectInfo, RepoOperation } from "./operation";

export type BisectVerdict = "good" | "bad" | "skip";

export interface BisectOutcome {
  output: string;
  culprit_oid: string | null;
  culprit_summary: string | null;
  operation: RepoOperation | null;
}

export interface BisectRunOutcome {
  output: string;
  steps_run: number;
  culprit_oid: string | null;
  culprit_summary: string | null;
  cancelled: boolean;
  timed_out: boolean;
  operation: RepoOperation | null;
}

export interface BisectRunProgressEvent {
  repo_path: string;
  run_id: string | null;
  step: number;
  commit_oid: string | null;
  commit_summary: string | null;
  remaining_steps: number | null;
  remaining_commits: number | null;
  status: "running" | "output" | "step" | "finished" | "cancelled" | "failed";
  verdict: string | null;
  exit_code: number | null;
  output_chunk: string;
}

export type BisectRowBadgeKind = "good" | "bad" | "skip" | "bisect-head" | "culprit";

export interface BisectRowBadge {
  kind: BisectRowBadgeKind;
  label: string;
  title: string;
}

/**
 * Derives inline commit-row badges (`good`, `bad`, `skip`, `bisect HEAD`,
 * `culprit`) from an active bisect `RepoOperation`.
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

  if (info.culprit) {
    push(info.culprit, {
      kind: "culprit",
      label: "culprit",
      title: "First bad commit identified by git bisect",
    });
  }
  if (info.current_commit) {
    push(info.current_commit, {
      kind: "bisect-head",
      label: "bisect HEAD",
      title: "Current commit checked out for bisect testing",
    });
  }
  if (info.bad_ref) {
    push(info.bad_ref, {
      kind: "bad",
      label: "bad",
      title: "Marked bad (refs/bisect/bad)",
    });
  }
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

/** Human-readable remaining range summary for the inline bisect bar. */
export function formatBisectRemaining(info: BisectInfo | null | undefined): string {
  if (!info) return "Bisect active";
  if (info.culprit) {
    return "First bad commit found";
  }
  if (!info.bad_ref && info.good_refs.length === 0) {
    return "Mark a bad commit and a good commit to begin";
  }
  if (!info.bad_ref) {
    return "Waiting for a bad commit";
  }
  if (info.good_refs.length === 0) {
    return "Waiting for a good commit";
  }
  const steps = info.remaining_steps;
  const commits = info.remaining_commits;
  if (steps === null || commits === null) {
    return "Calculating remaining steps";
  }
  const stepWord = steps === 1 ? "step" : "steps";
  const commitWord = commits === 1 ? "commit" : "commits";
  return `~${steps} ${stepWord} left · ${commits} ${commitWord}`;
}

/**
 * Signal store used by the command palette to expand and focus the automated
 * test command runner inside `BisectBar.svelte`.
 */
export const bisectRunPanelRequest = writable<number>(0);

export function requestBisectRunPanelOpen(): void {
  bisectRunPanelRequest.update((n) => n + 1);
}
