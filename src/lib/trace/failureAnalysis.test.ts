// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import fixture from "./failureAnalysis.fixture.json";
import {
  categoryLabel,
  createFailureQuestions,
  getFailureAnalysis,
  MIN_REPLAYS,
  nextExperiment,
  parseFailureAnalysis,
  replayLabel,
  transcriptsReadAt,
  type FailureQuestion,
  type Suspect,
} from "./failureAnalysis";

const parsed = () => parseFailureAnalysis(structuredClone(fixture));
const suspect = (over: Partial<Suspect>): Suspect => ({ ...parsed().suspects[0]!, ...over });

beforeEach(() => {
  invokeMock.mockReset();
});

describe("cmd_failure_analysis", () => {
  it("asks about one campaign step and reads the answer", async () => {
    invokeMock.mockResolvedValue(fixture);
    const answer = await getFailureAnalysis("/repo", { campaignId: "camp-1", nodeId: "verify" });
    expect(invokeMock).toHaveBeenCalledWith("cmd_failure_analysis", {
      repoPath: "/repo",
      campaignId: "camp-1",
      nodeId: "verify",
    });
    expect(answer.failure).toMatchObject({ outcome: "failed", error_class: "schema_validation", never_ran: false });
    expect(answer.suspects[0]).toMatchObject({ category: "memory", status: "suspected", evidence_total: 1 });
    expect(answer.trials[0]).toMatchObject({ needed: { change: 2, baseline: 3 }, baseline_runs: 0 });
  });

  it("reads an answer with nothing to examine", () => {
    const answer = parseFailureAnalysis({
      ...fixture,
      available: false,
      note: "there is no ledger",
      failure: null,
      suspects: [],
      first_divergence: null,
      gaps: [],
      trials: [],
    });
    expect(answer).toMatchObject({ available: false, failure: null, first_divergence: null, suspects: [] });
  });

  it("refuses any other shape and names the member", () => {
    const bad: [unknown, string][] = [
      [null, "answer"],
      [[], "answer"],
      [{ ...fixture, gaps: "none" }, "gaps"],
      [{ ...fixture, gaps: [1] }, "gaps[0]"],
      [{ ...fixture, truncated: undefined }, "truncated"],
      [{ ...fixture, failure: { ...fixture.failure, never_ran: undefined } }, "failure.never_ran"],
      [{ ...fixture, failure: { ...fixture.failure, passed_since: "9" } }, "failure.passed_since"],
      [{ ...fixture, ledger: undefined }, "ledger"],
      [{ ...fixture, ledger: { ...fixture.ledger, stale: "no" } }, "ledger.stale"],
      [{ ...fixture, suspects_total: -1 }, "suspects_total"],
      // A status this build does not know must not be shown as if it were understood.
      [{ ...fixture, suspects: [{ ...fixture.suspects[0], status: "proven" }] }, "suspects[0].status"],
      [{ ...fixture, suspects: [{ ...fixture.suspects[0], confidence: 1 }] }, "suspects[0].confidence"],
      [{ ...fixture, trials: [{ ...fixture.trials[0], needed: 3 }] }, "trials[0].needed"],
    ];
    for (const [value, member] of bad) {
      expect(() => parseFailureAnalysis(value), member).toThrow(`${member} is missing`);
    }
  });
});

describe("what the answer says", () => {
  it("takes the time of the newest row for no read of the transcripts", () => {
    const answer = parsed();
    expect(answer.failure).toMatchObject({ passed_since: 0 });
    expect(transcriptsReadAt(answer)).toBe("2026-09-21T14:19:00.000Z");
    answer.ledger.last_catch_up_basis = "newest_row";
    expect(transcriptsReadAt(answer)).toBeNull();
  });

  it("never calls a suspect proven", () => {
    const answer = parsed();
    const [first] = answer.suspects;
    expect(replayLabel(answer, first!)).toBe("Replays undecided");
    expect(replayLabel({ ...answer, trials: [] }, first!)).toBe("Not tested by a replay");
    expect(replayLabel(answer, suspect({ status: "supported" }))).toBe("Supported by replays");
    expect(replayLabel(answer, suspect({ status: "refuted" }))).toBe("Refuted by replays");
  });

  it("asks next for the best suspect that replays have not settled", () => {
    const answer = parsed();
    expect(nextExperiment(answer)).toMatchObject({ place: 1, needed: { change: 2, baseline: 3 } });

    const open = suspect({ category: "code", step: "event:other" });
    answer.suspects = [suspect({ status: "supported" }), open, suspect({ status: "refuted" })];
    answer.trials[0]!.baseline_runs = 2;
    // Unchanged replays count for every suspect.
    expect(nextExperiment(answer)).toMatchObject({ place: 2, suspect: open, needed: { change: MIN_REPLAYS, baseline: 1 } });

    answer.suspects = [suspect({ status: "refuted" })];
    expect(nextExperiment(answer)).toBeNull();
    answer.suspects = [];
    expect(nextExperiment(answer)).toBeNull();
  });

  it("keeps the analyzer's least number of replays and has words for each category", () => {
    const rust = (file: string) =>
      readFileSync(new URL(`../../../src-tauri/src/trace/${file}`, import.meta.url), "utf8");
    expect(rust("trials.rs")).toContain(`pub const MIN_RUNS: u32 = ${MIN_REPLAYS};`);
    const names = rust("analyze.rs").split("impl Category {")[1]!.split("pub fn parse")[0]!;
    const categories = [...names.matchAll(/=> "(\w+)"/g)].map((found) => found[1]!);
    expect(categories.length).toBeGreaterThanOrEqual(10);
    for (const category of categories) {
      expect(categoryLabel(category), category).not.toBe(category.replaceAll("_", " "));
    }
    expect(categoryLabel("something_new")).toBe("something new");
  });
});

describe("one question at a time", () => {
  const verify = { campaignId: "camp-1", nodeId: "verify", title: "Review" };
  const impl = { campaignId: "camp-2", nodeId: "impl", title: "Implement" };

  /** The questions shown, and the pending answers in the order they were asked for. */
  function harness() {
    const shown: (FailureQuestion | null)[] = [];
    const pending: { resolve: (value: unknown) => void; reject: (err: unknown) => void }[] = [];
    invokeMock.mockImplementation(
      () => new Promise((resolve, reject) => pending.push({ resolve, reject })),
    );
    return { shown, pending, questions: createFailureQuestions((question) => shown.push(question)) };
  }

  it("shows loading, then the answer or the error", async () => {
    const { shown, pending, questions } = harness();
    const first = questions.ask("/repo", verify);
    expect(shown.at(-1)).toEqual({ ...verify, answer: { phase: "loading" } });
    pending[0]!.resolve(fixture);
    await first;
    expect(shown.at(-1)).toEqual({ ...verify, answer: { phase: "ready", analysis: parsed() } });

    const second = questions.ask("/repo", verify);
    pending[1]!.reject(new Error("there is no campaign camp-1"));
    await second;
    expect(shown.at(-1)).toEqual({
      ...verify,
      answer: { phase: "error", message: "there is no campaign camp-1" },
    });

    const third = questions.ask("/repo", verify);
    pending[2]!.resolve({ ok: true });
    await third;
    expect(shown.at(-1)?.answer).toMatchObject({ phase: "error", message: expect.stringContaining("couldn't read the answer") });
  });

  it("drops a late answer or error for a step that is no longer asked about", async () => {
    const { shown, pending, questions } = harness();
    const late = questions.ask("/repo", verify);
    const current = questions.ask("/repo", impl);
    pending[0]!.resolve(fixture);
    await late;
    expect(shown.at(-1)).toEqual({ ...impl, answer: { phase: "loading" } });

    questions.close();
    pending[1]!.reject(new Error("late"));
    await current;
    expect(shown.at(-1)).toBeNull();
  });
});
