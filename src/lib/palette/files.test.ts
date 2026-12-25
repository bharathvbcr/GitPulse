// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { createFileSearch, listingRevision, warmFiles, type FileAnswer, type FileRequest, type PaletteFileReport } from "./files";
import { repoStore } from "../stores/repoStore";

const report = (path: string, stale = false): PaletteFileReport => ({ hits: [{ path, score: 1, positions: [], reason: null }], total: 1, indexed: 1, corrected: null, stale });
const request = (text: string): FileRequest => ({ repoPath: "/r", text, context: {}, offset: 0, limit: 10 });
const flush = async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); };

function harness() {
  const waiting: Array<{ text: string; resolve: (value: PaletteFileReport) => void; reject: (error: Error) => void }> = [];
  const deps = {
    revision: vi.fn(() => "1"),
    search: vi.fn((asked: FileRequest) => new Promise<PaletteFileReport>((resolve, reject) => waiting.push({ text: asked.text, resolve, reject }))),
    warm: vi.fn(async () => 1),
  };
  const answers: FileAnswer[] = [];
  return { waiting, deps, answers, search: createFileSearch((answer) => answers.push(answer), deps) };
}

describe("palette file search", () => {
  it("asks once at a time and skips straight to what was typed last", async () => {
    const { waiting, deps, answers, search } = harness();
    for (const text of ["m", "mo", "mod", "mode"]) search.ask(request(text));
    expect(deps.search).toHaveBeenCalledTimes(1);
    waiting[0].resolve(report("m.ts"));
    await flush();
    expect(waiting.map(({ text }) => text)).toEqual(["m", "mode"]);
    waiting[1].resolve(report("mode.ts"));
    await flush();
    expect(answers.map(({ request: asked }) => asked?.text)).toEqual(["mode"]);
    search.ask(request("next"));
    expect(deps.search).toHaveBeenCalledTimes(3);
  });

  it("goes on answering from the old listing while a new one is made", async () => {
    const { waiting, deps, answers, search } = harness();
    let listed = (_: number) => {};
    deps.warm.mockReturnValue(new Promise((resolve) => { listed = resolve; }));
    for (const [at, text] of ["a", "ab"].entries()) {
      search.ask(request(text));
      waiting[at].resolve(report(`${text}.ts`, true));
      await flush();
    }
    expect(answers.map(({ request: asked, refreshing }) => [asked?.text, refreshing])).toEqual([["a", true], ["ab", true]]);
    expect(deps.warm).toHaveBeenCalledTimes(1);
    listed(1);
    await flush();
    expect(waiting.map(({ text }) => text)).toEqual(["a", "ab", "ab"]);
  });

  it("keeps the old listing's answer when the new listing fails", async () => {
    const { waiting, deps, answers, search } = harness();
    deps.warm.mockRejectedValueOnce(Error("git said no"));
    search.ask(request("a"));
    waiting[0].resolve(report("a.ts", true));
    await flush();
    expect(answers.at(-1)).toMatchObject({ report: { total: 1 }, refreshing: false });
    expect(answers.at(-1)?.error).toContain("New files may be missing");
    expect(deps.search).toHaveBeenCalledTimes(1);
  });

  it("shows an old listing's answer at once, then the fresh one, and asks no more", async () => {
    const { waiting, deps, answers, search } = harness();
    search.ask(request("a"));
    waiting[0].resolve(report("old.ts", true));
    await flush();
    expect(answers).toHaveLength(1);
    expect(deps.warm).toHaveBeenCalledExactlyOnceWith("/r", "1");
    waiting[1].resolve(report("new.ts", true));
    await flush();
    expect(answers.map((answer) => answer.report?.hits[0].path)).toEqual(["old.ts", "new.ts"]);
    expect(deps.search).toHaveBeenCalledTimes(2);
  });

  it("publishes nothing after a cancel, and works again after it", async () => {
    const { waiting, answers, search } = harness();
    search.ask(request("a"));
    search.cancel();
    waiting[0].resolve(report("a.ts"));
    await flush();
    expect(answers).toEqual([]);
    search.ask(request("b"));
    waiting[1].resolve(report("b.ts"));
    await flush();
    expect(answers).toHaveLength(1);
  });

  it("reports a failure as one, and the next query recovers", async () => {
    const { waiting, answers, search } = harness();
    search.ask(request("a"));
    waiting[0].reject(Error("too many files"));
    await flush();
    expect(answers[0]).toMatchObject({ report: null });
    expect(answers[0].error).toContain("too many files");
    search.ask(request("b"));
    waiting[1].resolve(report("b.ts"));
    await flush();
    expect(answers[1].error).toBeNull();
  });

  it("warms without ever throwing", async () => {
    const { deps } = harness();
    deps.warm.mockRejectedValueOnce(Error("no"));
    await expect(warmFiles("/r", deps)).resolves.toBeUndefined();
  });
});

describe("listing revision", () => {
  beforeEach(() => vi.restoreAllMocks());
  it("changes with the set of changed paths, not with every status publish", () => {
    let statuses = [{ path: "a.ts" }];
    vi.spyOn(repoStore, "subscribe").mockImplementation((run) => { run({ currentPath: "/other", branches: [], statuses } as never); return () => {}; });
    const first = listingRevision("/r");
    expect(listingRevision("/r")).toBe(first);
    statuses = [{ path: "a.ts" }];
    expect(listingRevision("/r")).toBe(first);
    statuses = [{ path: "a.ts" }, { path: "b.ts" }];
    const second = listingRevision("/r");
    expect(second).not.toBe(first);
    expect(listingRevision("/s")).not.toBe(second);
    // Back on the first tab, its index is still the one the native side holds.
    expect(listingRevision("/r")).toBe(second);
  });
});
