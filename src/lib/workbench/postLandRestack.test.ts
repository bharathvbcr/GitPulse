// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  askAndRestack,
  canRestack,
  describeLeftOut,
  describeMoved,
  describePlans,
  describeRestacks,
  describeUndo,
  hasNewTip,
  parseProposal,
  RESTACK_MODE_EXPLAINED,
  restacksToShow,
  restackStatusLabel,
  restackStatusTone,
  withRestacked,
  type AgreedRestack,
  type RestackRecord,
  type RestackSteps,
  type StackRestack,
  type StackRestackPlan,
  type PostLandRestackStep,
} from "./postLandRestack";

function step(branch: string, onto: string, over: Partial<PostLandRestackStep> = {}): PostLandRestackStep {
  return {
    branch,
    onto,
    fork_point: "f".repeat(40),
    old_tip: "a".repeat(40),
    new_tip: null,
    status: "suggested",
    note: null,
    ...over,
  };
}

function record(id: string, over: Partial<RestackRecord> = {}): RestackRecord {
  return {
    id,
    created_at_ms: 1,
    target_branch: "main",
    snapshot_ref: "refs/gitpulse/ops/1",
    finished: true,
    undone: false,
    by_hand: false,
    undo_held: false,
    undo_left: [],
    interrupted: false,
    steps: [step("feat/a", "main", { status: "restacked", new_tip: "b".repeat(40) })],
    ...over,
  };
}

describe("post-land restack", () => {
  it("shows a policy refusal as a refusal, not as a failure or as done", () => {
    expect(restackStatusLabel("refused")).toBe("refused by policy");
    expect(restackStatusLabel("failed")).toBe("failed");
    expect(restackStatusTone("refused")).toBe("danger");
    expect(restackStatusTone("restacked")).toBe("ok");
  });

  it("lets a branch be restacked only once the one below it is", () => {
    const steps = [step("feat/a", "main"), step("feat/b", "feat/a")];
    expect(steps.map((s) => canRestack(s, steps))).toEqual([true, false]);
    const after = withRestacked(steps, "feat/a");
    expect(after.map((s) => canRestack(s, after))).toEqual([false, true]);
    expect(after[1]).toBe(steps[1]);
  });

  it("offers no restack for a branch that is protected or locked", () => {
    const kept = step("develop", "main", { status: "kept", note: "it is a protected branch" });
    expect(canRestack(kept, [kept])).toBe(false);
    expect(restackStatusLabel("kept")).toBe("never restacked");
  });

  it("offers interrupted restacks, and the latest one while it can be undone", () => {
    const crashed = record("2", { finished: false, interrupted: true });
    expect(restacksToShow([record("3"), crashed, record("1")], null).map((r) => r.id)).toEqual(["3", "2"]);
    expect(restacksToShow([record("3"), crashed], "3").map((r) => r.id)).toEqual(["2"]);
    // A stack restacked by hand has a record for each step, so the one before is next.
    expect(restacksToShow([record("3", { undone: true }), record("1")], null).map((r) => r.id)).toEqual(["1"]);
    expect(restacksToShow([record("3", { undone: true })], null)).toEqual([]);
    const unmoved = [step("feat/a", "main", { status: "restacked", new_tip: "a".repeat(40) })];
    expect(restacksToShow([record("3", { steps: unmoved })], null)).toEqual([]);
    // Its branch has moved on, so it stays. The one before can still be undone.
    const all = [record("3", { undo_held: true }), record("2"), record("1")];
    expect(restacksToShow(all, null).map((r) => r.id)).toEqual(["3", "2"]);
    expect(restacksToShow(all, "3").map((r) => r.id)).toEqual(["2"]);
  });

  it("shows an interrupted restack without a new tip, and offers no undo for it", () => {
    // What the host sends for a record that an earlier version left in the repository.
    const old = record("2", {
      finished: false,
      interrupted: true,
      steps: [step("feat/a", "main", { status: "rewriting" })],
    });
    expect(restacksToShow([old], null)).toEqual([old]);
    expect(hasNewTip(old)).toBe(false);
    expect(hasNewTip(record("3"))).toBe(true);
    const panel = readFileSync(new URL("../components/WorktreesPanel.svelte", import.meta.url), "utf8");
    const undo = panel.slice(0, panel.indexOf("undoRestack(record.id)"));
    expect(undo.slice(undo.lastIndexOf("{#if"))).toContain("{#if hasNewTip(record)}");
  });

  it("says after an undo what there is still to look at", () => {
    expect(describeUndo(record("1", { undone: true }))).toEqual({ text: "The restack was undone.", look: false });
    const left = describeUndo(record("1", { undone: true, undo_left: ["'feat/a': These files: x\u202e.txt"] }));
    expect(left).toEqual({ text: "The restack was undone. 'feat/a': These files: x\\u{202e}.txt", look: true });
    expect(describeUndo(record("1", { undo_held: true })).look).toBe(true);
    expect(describeUndo(null).look).toBe(true);
  });

  it("names the branches that moved and the ones left where they were", () => {
    const moved = ["feat/a", "feat/b"].map((branch) => ({ branch, old_tip: "a", new_tip: "b" }));
    const left_out = [{ branch: "archive/a-old", why: "it is locked, or under archive/" }];
    const done = { branch: "feat/b", onto: "main", moved, left_out, record_id: "1", backup: "ref", note: null };
    expect(describeMoved(done)).toBe("Restacked feat/a, feat/b onto main.");
    expect(describeLeftOut(left_out)).toBe(
      "Left where they were: archive/a-old (it is locked, or under archive/).",
    );
    expect(describeMoved({ ...done, moved: [] })).toBe("feat/b is already on main.");
    expect(describeLeftOut([])).toBeNull();
  });

  it("says plainly that auto rewrites branches", () => {
    expect(RESTACK_MODE_EXPLAINED.auto).toMatch(/^Rewrites the branches/);
    expect(RESTACK_MODE_EXPLAINED.auto).toContain("without asking");
  });
});

function plan(branch: string, onto: string, over: Partial<StackRestackPlan> = {}): StackRestackPlan {
  return {
    branch,
    onto,
    onto_tip: "c".repeat(40),
    base: "d".repeat(40),
    moves: [{ branch, old_tip: `${branch}-tip` }],
    left_out: [],
    warnings: [],
    ...over,
  };
}

describe("what a restack in several steps says", () => {
  const plans = [plan("feat/a", "main"), plan("feat/b", "feat/a"), plan("feat/c", "feat/b")];
  const did = (branch: string, onto: string, over: Partial<StackRestack> = {}): StackRestack => ({
    branch,
    onto,
    moved: [{ branch, old_tip: "a", new_tip: "b" }],
    left_out: [],
    record_id: `of ${branch}`,
    backup: `refs/gitpulse/ops/${branch}`,
    note: null,
    ...over,
  });

  it("names what moved, the way back, and what was not done", () => {
    const told = describeRestacks(plans, [did("feat/a", "main")], null);
    expect(told).toContain("Restacked feat/a onto main.");
    expect(told).toContain("Undo restack");
    expect(told).toContain("refs/gitpulse/ops/feat/a.");
    expect(told).toContain("Still on their old base: feat/b, feat/c.");
  });

  it("repeats the backend's account of a failure and adds nothing about that step", () => {
    const failure = "The checkout could not follow. These branches are on their new commits all the same: feat/b.";
    const told = describeRestacks(plans, [did("feat/a", "main")], failure);
    expect(told.startsWith(failure)).toBe(true);
    expect(told).toContain("Still on their old base: feat/c.");
    expect(told).not.toMatch(/no branch/i);
    expect(describeRestacks([], [], "refused")).toBe("refused");
  });

  it("does not hide what went wrong after the branches moved", () => {
    const note = "Where the branches start now could not be recorded.";
    const told = describeRestacks([plans[0]], [did("feat/a", "main", { note })], null);
    expect(told).toContain("Restacked feat/a onto main.");
    expect(told).toContain(note);
  });
});

describe("an agent's proposal", () => {
  const commit = "0123456789abcdef0123456789abcdef01234567";

  it("is read as it was given", () => {
    const read = { branch: "feat/b", onto: "main", forkPoint: commit };
    expect(parseProposal(`feat/b onto main after ${commit}`)).toEqual(read);
    expect(parseProposal(`  \`feat/b onto main after ${commit}\`.\n`)).toEqual(read);
    expect(parseProposal("feat/b onto release/1.2")).toEqual({ branch: "feat/b", onto: "release/1.2", forkPoint: null });
  });

  it("is refused when anything of it is unclear", () => {
    for (const line of [
      "",
      "feat/b",
      "feat/b main",
      "feat/b onto",
      "feat/b onto main after",
      "feat/b onto main after 0123abc",
      `feat/b onto main before ${commit}`,
      `feat/b onto main after ${commit} and more`,
      "restack feat/b onto main",
    ]) {
      expect(parseProposal(line), line).toBeNull();
    }
  });

  it("is refused with characters that nobody sees, and when it is too long", () => {
    for (const unseen of ["\u200b", "\u200d", "\u202e", "\u2066", "\u2069", "\ufeff", "\u00ad", "\u3164", "\u0007", "\u00a0", "\u2003", "\u3000", "\u2800"]) {
      expect(parseProposal(`feat/${unseen}b onto main`), escape(unseen)).toBeNull();
      expect(parseProposal(`feat/b onto ma${unseen}in`), escape(unseen)).toBeNull();
    }
    expect(parseProposal("prüfung/größe onto main")?.branch).toBe("prüfung/größe");
    const longest = "b".repeat(1024);
    expect(parseProposal(`${longest} onto ${longest} after ${commit}`)?.branch).toBe(longest);
    expect(parseProposal(`feat/b onto ${"m".repeat(2200)}`)).toBeNull();
  });
});

/** What a panel hands over, with a record of what was asked and what ran. */
function panel(plans: StackRestackPlan[], answer: boolean, over: Partial<RestackSteps> = {}) {
  const asked: string[] = [];
  const ran: Array<[string, AgreedRestack]> = [];
  const steps: RestackSteps = {
    plan: async () => plans,
    confirm: async (message) => {
      expect(ran, "nothing runs before the answer").toEqual([]);
      asked.push(message);
      return answer;
    },
    restack: async (one, agreed) => {
      ran.push([one.branch, agreed]);
      const moved = agreed.moves.map((move) => ({ ...move, new_tip: `new ${move.branch}` }));
      return { branch: one.branch, onto: one.onto, moved, left_out: [], record_id: null, backup: null, note: null };
    },
    ...over,
  };
  return { asked, ran, steps };
}

describe("asking before a restack", () => {
  const plans = [
    plan("feat/b", "main", {
      moves: [
        { branch: "feat/unrecorded", old_tip: "u" },
        { branch: "feat/b", old_tip: "b" },
      ],
      left_out: [{ branch: "archive/a", why: "it is locked, or under archive/" }],
      warnings: ['Not copied: "a2 fix the parser".', "Git notes stay with the old commits."],
    }),
    plan("feat/c", "feat/b", { warnings: ["Git notes stay with the old commits."] }),
  ];

  it("shows every branch that moves, what is left out and what is lost, once each", () => {
    const text = describePlans(plans);
    expect(text).toContain("feat/unrecorded, feat/b onto main; feat/c onto feat/b");
    expect(text).toContain("archive/a (it is locked, or under archive/)");
    expect(text).toContain("a2 fix the parser");
    expect(text.match(/Git notes/g)).toHaveLength(1);
    // Not cut off after a few names: the one left out would move without being named.
    const many = Array.from({ length: 9 }, (_, i) => plan(`b${i}`, "main"));
    for (const { branch } of many) expect(describePlans(many)).toContain(branch);
  });

  it("does not speak of rewriting when a branch has nothing of its own, which can be a backup", () => {
    const backup = plan("a-old", "release", { base: "o", moves: [{ branch: "a-old", old_tip: "o" }] });
    const alone = describePlans([backup]);
    expect(alone).toMatch(/^'a-old' has nothing of its own and would become the same as 'release'\./);
    expect(alone).toContain("If it is your backup, press Cancel: afterwards it no longer keeps the old version.");
    expect(alone).not.toContain("rewrites");
    const both = describePlans([...plans, backup]);
    expect(both).toContain("This rewrites the commits of feat/unrecorded, feat/b onto main; feat/c onto feat/b.");
    expect(both).toContain("'a-old' has nothing of its own");
  });

  it("writes out characters that nobody sees, in every name and warning", () => {
    const hidden = plan("feat/\u202eb", "ma\u200bin", {
      left_out: [{ branch: "ke\u2066pt", why: "it is locked" }],
      warnings: ["Not copied: \ufeffone"],
    });
    const text = describePlans([hidden]);
    for (const shown of ["feat/\\u{202e}b", "ma\\u{200b}in", "ke\\u{2066}pt", "\\u{feff}one"]) {
      expect(text).toContain(shown);
    }
    expect(text).not.toMatch(/\p{Cf}/u);
    expect(text).toContain("\n\n");
    // The notices after it, too. A plain space stays one.
    const spaced = [{ branch: "ke\u00a0pt", why: "it is locked" }];
    expect(describeLeftOut(spaced)).toBe("Left where they were: ke\\u{a0}pt (it is locked).");
  });

  it("changes nothing when the person says no", async () => {
    const { asked, ran, steps } = panel(plans, false);
    expect(await askAndRestack(steps)).toEqual({ done: [], declined: true });
    expect(asked).toEqual([describePlans(plans)]);
    expect(ran).toEqual([]);
  });

  it("does what was shown after a yes, in order, and hands over exactly that", async () => {
    const { asked, ran, steps } = panel(plans, true);
    const { done, declined } = await askAndRestack(steps);
    expect(declined).toBe(false);
    expect(asked).toHaveLength(1);
    // The base and the tip it goes on as well. The second one goes on what the first made.
    const [first, second] = plans;
    expect(ran).toEqual([
      ["feat/b", { base: first.base, onto_tip: first.onto_tip, moves: first.moves }],
      ["feat/c", { base: second.base, onto_tip: "new feat/b", moves: second.moves }],
    ]);
    expect(done.map((d) => d.branch)).toEqual(["feat/b", "feat/c"]);
  });

  it("neither asks nor runs when the plan is refused, as for a pushed branch", async () => {
    const refusal = new Error("'feat/c': it is already pushed, to origin/feat/c");
    const { asked, ran, steps } = panel(plans, true, { plan: () => Promise.reject(refusal) });
    await expect(askAndRestack(steps)).rejects.toBe(refusal);
    expect([asked, ran]).toEqual([[], []]);
  });

  it("stops at the first step that fails, and when the panel has moved on", async () => {
    const failing = panel(plans, true);
    const failed = askAndRestack({
      ...failing.steps,
      restack: () => Promise.reject(new Error("moved meanwhile")),
    });
    await expect(failed).rejects.toThrow("moved meanwhile");
    const left = panel(plans, true, { finished: () => false });
    expect((await askAndRestack(left.steps)).done).toHaveLength(1);
    expect(left.ran).toHaveLength(1);
  });

  it("asks nothing when nothing would move", async () => {
    const none = [plan("feat/b", "main", { moves: [] })];
    const { asked, ran, steps } = panel(none, false);
    expect((await askAndRestack(steps)).declined).toBe(false);
    expect(asked).toEqual([]);
    expect(ran.map(([branch]) => branch)).toEqual(["feat/b"]);
  });
});
