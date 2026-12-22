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
  return count === 1 ? "1 lane" : `${count} lanes`;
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
    parts.push("No lane has uncommitted files.");
  }
  if (unknown > 0) {
    parts.push(`Waylode could not fully check ${lanes(unknown)} for uncommitted files.`);
  }
  parts.push(
    "This stops the agents and removes the worktree and branch of each lane.",
    "Waylode first saves each lane's commits and uncommitted files in this repository and shows how to get them back.",
    "Files that Git ignores are not saved.",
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
    title: promoted ? "Remove the remaining lanes?" : "Cancel this race?",
    message: cancelRaceMessage(race, rows),
    confirmLabel: promoted ? "Remove lanes" : "Cancel race",
    cancelLabel: promoted ? "Keep lanes" : "Keep race",
    destructive: true,
  });
}

export interface SavedLaneNote {
  candidateId: string;
  text: string;
  /** One command per saved state, oldest first. */
  commands: string[];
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
    const what =
      files === 0
        ? "commits are saved"
        : `commits and ${files === 1 ? "1 uncommitted file" : `${files} uncommitted files`} are saved`;
    const how =
      refs.length === 1
        ? "To get them back as a branch, run this in the repository:"
        : `There are ${refs.length} saved states, oldest first. To get one back as a branch, run its line in the repository:`;
    return [
      { candidateId: c.id, text: `${c.label}: ${what}. ${how}`, commands: refs.map(restoreCommand) },
    ];
  });
}
