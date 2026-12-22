// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import {
  formatPromotionOutcome,
  type BestOfNCandidateResult,
  type BestOfNRaceView,
  type CandidateStatus,
  type ComparisonMatrix,
  type ComparisonRow,
} from "./client";
import {
  cancelRaceMessage,
  canCancelRace,
  confirmCancelRace,
  restoreCommand,
  savedLaneNotes,
} from "./retiredLanes";

const REF = "refs/waylode/retired/race-1/cand-2/1-files";

function lane(id: string, over: Partial<BestOfNCandidateResult> = {}): BestOfNCandidateResult {
  return {
    id,
    label: `Lane ${id}`,
    provider: "claude",
    model: null,
    branch: `race/race-1/${id}`,
    worktree_path: `/repo/.gitpulse/races/race-1/${id}`,
    status: "completed",
    ci_passed: null,
    files_changed: 0,
    insertions: 0,
    deletions: 0,
    duration_ms: 0,
    cost_usd: 0,
    score: 0,
    ...over,
  };
}

function race(
  candidates: BestOfNCandidateResult[],
  status: BestOfNRaceView["status"] = "ready_for_selection",
): BestOfNRaceView {
  return {
    id: "race-1",
    repo_path: "/repo",
    base_oid: "abc",
    title: "Fix",
    prompt: "Fix it",
    status,
    winner_id: null,
    created_at: "1",
    candidates,
  };
}

function row(id: string, dirty: number, unknown = false): ComparisonRow {
  return {
    rank: 1,
    candidate_id: id,
    label: id,
    provider: "claude",
    model: null,
    branch: id,
    status: "completed",
    ci_passed: null,
    ci_summary: "",
    files_changed: 0,
    insertions: 0,
    deletions: 0,
    dirty_files: dirty,
    dirty_unknown: unknown,
    duration_ms: 0,
    cost_usd: 0,
    score: 0,
    rationale: "",
  };
}

const three = race([lane("cand-1"), lane("cand-2"), lane("cand-3")]);

describe("cancelling a race", () => {
  it("names how many lanes have uncommitted files", () => {
    const message = (counts: number[]) =>
      cancelRaceMessage(three, counts.map((n, i) => row(`cand-${i + 1}`, n)));
    expect(message([0, 4, 1])).toContain("2 of 3 worktrees have uncommitted files.");
    expect(message([0, 4, 0])).toContain("1 of 3 worktrees has uncommitted files.");
    expect(message([0, 0, 0])).toContain("No worktree has uncommitted files.");
    expect(message([0, 4, 0])).toContain("saves each worktree's commits and uncommitted files");
  });

  it("says that ignored files and commits an agent threw away are not saved", () => {
    const message = cancelRaceMessage(three, []);
    expect(message).toContain("Not saved: files that Git ignores");
    expect(message).toContain("commits an agent threw away itself");
  });

  it("says that a lane may stay", () => {
    expect(cancelRaceMessage(three, [])).toContain(
      "A worktree that can't be saved, or that a program is still running in, stays, and Waylode says why.",
    );
  });

  it("never says a lane is clean when it could not be checked", () => {
    const failed = cancelRaceMessage(three, null);
    expect(failed).toContain("couldn't fully check 3 worktrees");
    expect(failed).not.toContain("No worktree has");
    const partly = cancelRaceMessage(three, [row("cand-1", 0), row("cand-2", 9, true), row("cand-3", 0)]);
    expect(partly).toContain("1 of 3 worktrees has uncommitted files.");
    expect(partly).toContain("couldn't fully check 1 worktree ");
  });

  it("counts only the lanes that are still there", () => {
    const partial = race([lane("cand-1", { status: "retired" }), lane("cand-2")]);
    expect(cancelRaceMessage(partial, [row("cand-1", 7), row("cand-2", 0)])).toContain("No worktree has");
  });

  it("asks in the app's dialog with fresh counts and passes the answer on", async () => {
    const compareBestOfNRace = vi.fn(
      async () => ({ rows: [row("cand-1", 2), row("cand-2", 0), row("cand-3", 0)] }) as ComparisonMatrix,
    );
    for (const answer of [true, false]) {
      const askConfirm = vi.fn(async () => answer);
      expect(await confirmCancelRace("/repo", three, { askConfirm, compareBestOfNRace })).toBe(answer);
      expect(compareBestOfNRace).toHaveBeenLastCalledWith("/repo", "race-1");
      expect(askConfirm).toHaveBeenCalledWith(
        expect.objectContaining({
          title: "Cancel this race?",
          message: expect.stringContaining("1 of 3 worktrees has uncommitted files."),
          destructive: true,
        }),
      );
    }
  });

  it("still asks when the lanes cannot be compared", async () => {
    const askConfirm = vi.fn(async () => true);
    const compareBestOfNRace = vi.fn(async () => Promise.reject(new Error("no")));
    expect(await confirmCancelRace("/repo", three, { askConfirm, compareBestOfNRace })).toBe(true);
    expect(askConfirm).toHaveBeenCalledWith(
      expect.objectContaining({ message: expect.stringContaining("couldn't fully check 3 worktrees") }),
    );
  });

  it("can finish a promoted race that has a lane left", () => {
    const promoted = (loser: CandidateStatus) =>
      race([lane("cand-1", { status: "promoted" }), lane("cand-2", { status: loser })], "promoted");
    expect(canCancelRace(promoted("completed"))).toBe(true);
    expect(canCancelRace(promoted("retired"))).toBe(false);
    expect(canCancelRace(three)).toBe(true);
    expect(canCancelRace({ ...three, status: "cancelled" })).toBe(false);
  });
});

describe("saved lanes", () => {
  it("says what was saved and gives one command to get it back", () => {
    const [note, ...rest] = savedLaneNotes(
      race([lane("cand-1"), lane("cand-2", { status: "retired", saved_refs: [REF], saved_files: 3 })]),
    );
    expect(rest).toEqual([]);
    expect(note?.text).toContain("Lane cand-2: commits and 3 uncommitted files are saved.");
    expect(note?.states).toEqual([
      {
        label: "Commits, and files as they were on disk",
        command: `git branch restored/race-1/cand-2/1-files ${REF}`,
      },
    ]);
  });

  it("has wording for one file, no files and several states", () => {
    const text = (refs: string[], files: number) =>
      savedLaneNotes(race([lane("cand-2", { saved_refs: refs, saved_files: files })]))[0];
    expect(text([REF], 1)?.text).toContain("1 uncommitted file are saved");
    expect(text([REF], 0)?.text).toContain("commits are saved.");
    const two = text([REF, REF.replace(/1-files$/, "2-files")], 2);
    expect(two?.text).toContain("2 saved states, oldest first");
    expect(two?.states).toHaveLength(2);
  });

  it("says which saved state is which", () => {
    const refs = ["1-files", "2-staged", "3-commits"].map((end) => REF.replace("1-files", end));
    const [note] = savedLaneNotes(race([lane("cand-2", { saved_refs: refs, saved_files: 1 })]));
    expect(note?.text).toContain("commits, 1 uncommitted file and a separate staged version are saved");
    expect(note?.states.map((s) => s.label)).toEqual([
      "Commits, and files as they were on disk",
      "Staged version, where it differs from the files on disk",
      "Commits",
    ]);
  });

  it("knows every kind of ref the Rust side makes", () => {
    const rust = readFileSync("src-tauri/src/engine/retired_lane.rs", "utf8");
    const kinds = [...rust.matchAll(/Self::\w+ => "(\w+)",/g)].map((m) => m[1]);
    expect(kinds).toEqual(["files", "staged", "commits"]);
    for (const kind of kinds) {
      const refs = [REF.replace("files", kind ?? "")];
      const [note] = savedLaneNotes(race([lane("cand-2", { saved_refs: refs })]));
      expect(note?.states[0]?.label).not.toBe("Saved work");
    }
  });

  it("uses the same ref prefix as the Rust side", () => {
    const rust = readFileSync("src-tauri/src/engine/retired_lane.rs", "utf8");
    const prefix = /RETIRED_REF_PREFIX: &str = "([^"]+)"/.exec(rust)?.[1];
    expect(prefix).toBeTruthy();
    expect(restoreCommand(`${prefix}r/c/1`)).toBe(`git branch restored/r/c/1 ${prefix}r/c/1`);
  });

  it("shows a losing lane that a promotion had to keep", () => {
    const { warning } = formatPromotionOutcome("Fix", {
      race_id: "race-1",
      winner_id: "cand-1",
      winner_branch: "w",
      target_branch: "main",
      merge: {
        merged: true,
        merged_branch: "w",
        target_branch: "main",
        commits_merged: 1,
        before_oid: "a",
        after_oid: "b",
        base_oid: "a",
        worktree_removed: true,
        removal_error: null,
        branch_deleted: true,
        branch_error: null,
      },
      retired: [
        {
          candidate_id: "cand-2",
          branch: "l",
          worktree_path: "/l",
          worktree_removed: false,
          branch_deleted: false,
          error: "This lane stays, because its work could not be saved: deploy.pem",
        },
      ],
    });
    expect(warning).toContain("cand-2: This lane stays");
    expect(warning).toContain("deploy.pem");
  });
});
