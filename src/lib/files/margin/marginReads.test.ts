// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../../ipc/invoke", () => ({ invoke }));

import {
  blamePlan,
  comparePlan,
  createPacer,
  IMMEDIATE_LINES,
  latestRead,
  PACE_MS,
  readBlame,
  readCommitSummary,
  readVersion,
  type MarginSubject,
} from "./marginReads";
import { changeStepForKey } from "./marginKeys";

const subject = (part: Partial<MarginSubject> = {}): MarginSubject => ({ repo: "/r", path: "a.ts", revision: null, ...part });
const at = { repo: "/r", revision: "HEAD", path: "a.ts" };
// Braces: a mock returned from here would be called as the clean-up after each test.
beforeEach(() => {
  invoke.mockReset();
});

describe("what the margin compares with", () => {
  it("is HEAD for the working file, under its old name after a rename", () => {
    expect(comparePlan(subject())).toEqual({ kind: "read", at });
    const renamed = subject({ status: { status_code: "R ", old_path: "old.ts" } });
    expect(comparePlan(renamed)).toEqual({ kind: "read", at: { ...at, path: "old.ts" } });
    expect(blamePlan(renamed)).toEqual({ kind: "read", at: { ...at, path: "old.ts" } });
  });

  it("is nothing, with the reason, outside a repository and for a file no commit has", () => {
    for (const plan of [comparePlan, blamePlan]) {
      expect(plan(subject({ repo: null }))).toMatchObject({ kind: "none", note: expect.stringContaining("no repository") });
      for (const status_code of ["??", "?", "A ", "AM"]) {
        expect(plan(subject({ status: { status_code } }))).toMatchObject({ kind: "none", note: expect.stringContaining("isn't in a commit yet") });
      }
    }
  });

  it("is the version before for a file shown as of a commit, and nothing before the first", () => {
    const old = subject({ revision: "c2", previousRevision: "c1", previousPath: "was.ts" });
    expect(comparePlan(old)).toEqual({ kind: "read", at: { repo: "/r", revision: "c1", path: "was.ts" } });
    expect(blamePlan(old)).toEqual({ kind: "read", at: { repo: "/r", revision: "c2", path: "a.ts" } });
    expect(comparePlan(subject({ revision: "c1", previousRevision: null }))).toEqual({ kind: "empty" });
    expect(comparePlan(subject({ revision: "c1" }))).toMatchObject({ kind: "none" });
  });
});

describe("reading", () => {
  it("asks for the version without a digest and splits it", async () => {
    invoke.mockResolvedValue({ is_binary: false, text: "a\nb" });
    expect(await readVersion(at)).toEqual({ value: ["a", "b"], note: null });
    expect(invoke).toHaveBeenCalledWith("cmd_get_file_blob", { repoPath: "/r", filePath: "a.ts", commitId: "HEAD", withDigest: false });
  });

  it("never answers a failure, binary data or a file too long as no changes", async () => {
    invoke.mockResolvedValueOnce({ is_binary: true, text: null });
    expect(await readVersion(at)).toMatchObject({ value: null, note: expect.stringContaining("isn't text") });
    invoke.mockResolvedValueOnce({ is_binary: false, text: "\n".repeat(80_001) });
    expect(await readVersion(at)).toMatchObject({ value: null, note: expect.stringContaining("80,000 lines") });
    invoke.mockRejectedValue(new Error("disk on fire."));
    expect(await readBlame(at)).toEqual({ value: null, note: "Couldn't read who changed these lines: disk on fire.", failed: true });
  });

  it("says a file isn't in a commit only when its history does, whatever the failure's words", async () => {
    const answers = (history: unknown) =>
      invoke.mockImplementation(async (command: string) => {
        if (command !== "cmd_get_file_history") throw new Error("File not found: a.ts");
        if (history instanceof Error) throw history;
        return history;
      });
    const uncommitted = { value: null, note: "This file isn't in a commit yet, so every line is new." };
    const failed = { value: null, note: "Couldn't read the committed version: File not found: a.ts.", failed: true };
    answers({ entries: [], has_more: false });
    expect(await readVersion(at)).toEqual(uncommitted);
    expect(await readBlame(at)).toEqual(uncommitted);
    // Deleted from HEAD since, and made again without being committed.
    answers({ entries: [{ change: "deleted" }], has_more: true });
    expect(await readVersion(at)).toEqual(uncommitted);
    // HEAD has it, a shallow clone can't tell, or the history failed too: the first failure stands.
    for (const history of [{ entries: [{ change: "modified" }], has_more: false }, { entries: [], has_more: false, shallow: true }, new Error("busy")]) {
      answers(history);
      expect(await readVersion(at)).toEqual(failed);
    }
    answers({ entries: [], has_more: false });
    expect(await readVersion({ ...at, revision: "c1" })).toEqual(failed);
  });

  it("reads a commit message once, and again after a failure", async () => {
    invoke.mockRejectedValueOnce(new Error("busy")).mockResolvedValue({ summary: "Fix it" });
    expect(await readCommitSummary("/r", "c9")).toMatchObject({ value: null });
    expect(await readCommitSummary("/r", "c9")).toMatchObject({ value: "Fix it" });
    await readCommitSummary("/r", "c9");
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it("runs one read at a time and lands only the newest answer", async () => {
    const waiting: ((value: string) => void)[] = [];
    const asked: string[] = [];
    const landed: string[] = [];
    const reads = latestRead((name: string) => (asked.push(name), new Promise<string>((done) => waiting.push(done))), (v) => landed.push(v));
    reads.ask("a");
    reads.ask("b");
    reads.ask("c");
    expect(asked).toEqual(["a"]);
    waiting[0]("A");
    await vi.waitFor(() => expect(asked).toEqual(["a", "c"]));
    waiting[1]("C");
    await vi.waitFor(() => expect(landed).toEqual(["C"]));
    reads.ask("d");
    reads.cancel();
    waiting[2]("D");
    await Promise.resolve();
    expect(landed).toEqual(["C"]);
  });
});

describe("keeping up with typing", () => {
  beforeEach(() => void vi.useFakeTimers());
  afterEach(() => void vi.useRealTimers());

  it("lines up a short file at once and a long one at most once per interval", () => {
    const pacer = createPacer();
    const work = vi.fn();
    pacer.run(IMMEDIATE_LINES, () => work("now"));
    expect(work).toHaveBeenCalledTimes(1);
    for (let key = 0; key < 10; key += 1) {
      pacer.run(20_000, () => work(key));
      vi.advanceTimersByTime(PACE_MS / 5);
    }
    expect(work.mock.calls.slice(1)).toEqual([[4], [9]]);
    pacer.run(20_000, () => work("dropped"));
    pacer.cancel();
    vi.runAllTimers();
    expect(work).toHaveBeenCalledTimes(3);
  });
});

it("steps with Alt+F5, back with Shift, and leaves every other F5 alone", () => {
  const key = (part: object) => changeStepForKey({ key: "F5", altKey: true, shiftKey: false, metaKey: false, ctrlKey: false, ...part });
  expect([key({}), key({ shiftKey: true }), key({ altKey: false }), key({ ctrlKey: true }), key({ key: "F6" })]).toEqual([1, -1, null, null, null]);
});
