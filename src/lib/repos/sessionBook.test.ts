// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { createSessionBook } from "./sessionBook";

const same = (a: string, b: string) => a.toLowerCase().replace(/\/$/, "") === b.toLowerCase().replace(/\/$/, "");

describe("sessionBook", () => {
  it("forgets every per-tab and per-path record of a closed tab, and only that tab's", () => {
    const book = createSessionBook(same);
    for (const [id, path] of [["a", "/r/a"], ["b", "/r/b"]] as const) {
      book.familyUnknown.add(id); book.snapshotRuns.set(id, 3); book.pollRuns.set(id, 4);
      book.statsInflight.add(id); book.mutationEchoUntil.set(path, 99);
      book.owedFacets.set(id, { generation: 1, facet: "all" });
    }
    expect(book.size()).toBe(12);
    book.forget("a", "/R/A/");
    expect(book.size()).toBe(6);
    expect([...book.snapshotRuns.keys()]).toEqual(["b"]);
    expect([...book.mutationEchoUntil.keys()]).toEqual(["/r/b"]);
  });
  it("forgets the id's records when the path is unknown", () => {
    const book = createSessionBook(same);
    book.snapshotRuns.set("a", 1); book.mutationEchoUntil.set("/r/a", 1);
    book.forget("a", null);
    expect(book.snapshotRuns.size).toBe(0);
    expect(book.mutationEchoUntil.size).toBe(1);
  });
  it("forgets loaded-data records for every tab when sessions are replaced, and keeps the ordering tokens", () => {
    const book = createSessionBook(same);
    for (const id of ["a", "b"]) {
      book.familyUnknown.add(id); book.hydratedAt.set(id, 1); book.fullHydrated.add(id);
      book.statsDrained.set(id, { signature: "main@1", comparedTo: "main" });
      book.snapshotRuns.set(id, 3); book.pollRuns.set(id, 4); book.statusPollApplied.set(id, 2);
    }
    book.forgetSnapshots();
    expect([book.familyUnknown.size, book.hydratedAt.size, book.fullHydrated.size, book.statsDrained.size]).toEqual([0, 0, 0, 0]);
    expect([book.snapshotRuns.get("a"), book.pollRuns.get("b"), book.statusPollApplied.get("b")]).toEqual([3, 4, 2]);
  });
  it("forgetting something never held is a no-op", () => {
    const book = createSessionBook(same);
    book.forget("ghost", "/r/ghost");
    expect(book.size()).toBe(0);
  });
});
