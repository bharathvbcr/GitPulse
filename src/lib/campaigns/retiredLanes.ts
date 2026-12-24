// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { askConfirm } from "../stores/modalStore";
import {
  compareBestOfNRace,
  type BestOfNCandidateResult,
  type BestOfNRaceView,
  type ComparisonRow,
} from "./client";

/** Mirrors Rust engine::retired_lane::RETIRED_REF_PREFIX. */
const RETIRED_REF_PREFIX = "refs/waylode/retired/";

/** The lanes a cancel would still remove. */
export function lanesLeft(race: BestOfNRaceView): BestOfNCandidateResult[] {
  return race.candidates.filter((c) => c.status !== "retired" && c.status !== "promoted");
}

/**
 * Whether a cancel has anything to do. A promoted race can have losing lanes
 * left that could not be saved or removed; cancelling it again finishes those.
 */
export function canCancelRace(race: BestOfNRaceView): boolean {
  if (race.status === "cancelled") return false;
  return race.status !== "promoted" || lanesLeft(race).length > 0;
}

function lanes(count: number): string {
  return count === 1 ? "1 worktree" : `${count} worktrees`;
}

/**
 * What a cancel does, naming how many lanes have uncommitted files. `rows` is a
 * fresh comparison, or null when it could not be read.
 */
export function cancelRaceMessage(
  race: BestOfNRaceView,
  rows: readonly ComparisonRow[] | null,
): string {
  const left = lanesLeft(race);
  const byId = new Map((rows ?? []).map((row) => [row.candidate_id, row]));
  const unknown = left.filter((c) => byId.get(c.id)?.dirty_unknown ?? !byId.has(c.id)).length;
  const dirty = left.filter((c) => (byId.get(c.id)?.dirty_files ?? 0) > 0).length;
  const parts: string[] = [];
  if (dirty > 0) {
    parts.push(`${dirty} of ${lanes(left.length)} ${dirty === 1 ? "has" : "have"} uncommitted files.`);
  } else if (unknown === 0) {
    parts.push("No worktree has uncommitted files.");
  }
  if (unknown > 0) {
    parts.push(`Waylode couldn't fully check ${lanes(unknown)} for uncommitted files.`);
  }
  parts.push(
    "This stops the agents and removes each worktree and its branch.",
    "Waylode first saves each worktree's commits and uncommitted files in this repository and shows how to get them back.",
    "A worktree that can't be saved, or that a program is still running in, stays, and Waylode says why.",
    "Not saved: files that Git ignores, and commits an agent threw away itself, for example with a reset.",
  );
  return parts.join(" ");
}

export interface CancelRaceDeps {
  askConfirm: typeof askConfirm;
  compareBestOfNRace: typeof compareBestOfNRace;
}

/** Asks before a race is cancelled. True only when the person said yes. */
export async function confirmCancelRace(
  repoPath: string,
  race: BestOfNRaceView,
  deps: CancelRaceDeps = { askConfirm, compareBestOfNRace },
): Promise<boolean> {
  const rows = await deps.compareBestOfNRace(repoPath, race.id).then(
    (matrix) => matrix.rows,
    () => null,
  );
  const promoted = race.status === "promoted";
  return deps.askConfirm({
    title: promoted ? "Remove the remaining worktrees?" : "Cancel this race?",
    message: cancelRaceMessage(race, rows),
    confirmLabel: promoted ? "Remove worktrees" : "Cancel race",
    cancelLabel: promoted ? "Keep worktrees" : "Keep race",
    destructive: true,
  });
}

export interface SavedLaneState {
  /** What this state holds. */
  label: string;
  /** Brings it back as a branch. */
  command: string;
}

export interface SavedLaneNote {
  candidateId: string;
  text: string;
  /** One per ref, oldest first. */
  states: SavedLaneState[];
}

/** Mirrors Rust engine::retired_lane::Kind: the end of each ref's name. */
const STATE_LABELS: Record<string, string> = {
  files: "Commits, and files as they were on disk",
  staged: "Staged version, where it differs from the files on disk",
  commits: "Commits",
};

function stateLabel(ref: string): string {
  return STATE_LABELS[ref.slice(ref.lastIndexOf("-") + 1)] ?? "Saved work";
}

/** The command that brings a saved lane back as a branch. */
export function restoreCommand(ref: string): string {
  return `git branch ${ref.replace(RETIRED_REF_PREFIX, "restored/")} ${ref}`;
}

/** Where the work of a race's retired lanes is, one note per lane that had any. */
export function savedLaneNotes(race: BestOfNRaceView): SavedLaneNote[] {
  return race.candidates.flatMap((c) => {
    const refs = c.saved_refs ?? [];
    if (refs.length === 0) return [];
    const files = c.saved_files ?? 0;
    const parts = ["commits"];
    if (files > 0) parts.push(files === 1 ? "1 uncommitted file" : `${files} uncommitted files`);
    if (refs.some((ref) => ref.endsWith("-staged"))) parts.push("a separate staged version");
    const what = `${parts.length > 2 ? `${parts[0]}, ${parts[1]} and ${parts[2]}` : parts.join(" and ")} are saved`;
    const how =
      refs.length === 1
        ? "To get them back as a branch, run this in the repository:"
        : `There are ${refs.length} saved states, oldest first. To get one back as a branch, run its line in the repository:`;
    return [
      {
        candidateId: c.id,
        text: `${c.label}: ${what}. ${how}`,
        states: refs.map((ref) => ({ label: stateLabel(ref), command: restoreCommand(ref) })),
      },
    ];
  });
}
