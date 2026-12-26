// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { createMergeOrderLoader, NO_MERGE_ORDER, type MergeOrderState } from "./mergeOrderLoader";
import type { PrOrderReport } from "./types";

const prs = (...numbers: number[]) => numbers.map((number) => ({ number, updated_at: "2026-12-01T00:00:00Z" }));
const report = (rank: number) => ({ ok: true, order: [{ number: rank, rank }] }) as unknown as PrOrderReport;
const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

function setup() {
  const reads: { repo: string; resolve: (r: PrOrderReport) => void; reject: (e: unknown) => void }[] = [];
  let state: MergeOrderState = NO_MERGE_ORDER;
  const loader = createMergeOrderLoader(
    (repo) => new Promise((resolve, reject) => reads.push({ repo, resolve, reject })),
    (next) => (state = next),
  );
  return { loader, reads, state: () => state };
}

describe("createMergeOrderLoader", () => {
  it("lands a read although the context was replaced while it was out", async () => {
    // The defect: the replacement cancelled the read and started no other, so
    // `loading` stayed true for good.
    const { loader, reads, state } = setup();
    loader.sync("/a", prs(1, 2));
    expect(state().loading).toBe(true);
    loader.sync("/a", prs(1, 2));
    loader.sync("/a", prs(1, 2));
    expect(reads).toHaveLength(1);
    reads[0].resolve(report(1));
    await flush();
    expect(state()).toEqual({ order: report(1), loading: false, error: null });
  });

  it("reads again when the pull requests change, and drops the older answer", async () => {
    const { loader, reads, state } = setup();
    loader.sync("/a", prs(1));
    loader.sync("/a", prs(1, 2));
    expect(reads).toHaveLength(2);
    reads[1].resolve(report(2));
    await flush();
    reads[0].resolve(report(1));
    await flush();
    expect(state()).toEqual({ order: report(2), loading: false, error: null });
  });

  it("stops loading when the list empties mid-read, and reads again when it returns", async () => {
    const { loader, reads, state } = setup();
    loader.sync("/a", prs(1));
    loader.sync("/a", []);
    expect(state()).toEqual(NO_MERGE_ORDER);
    reads[0].resolve(report(1));
    await flush();
    expect(state()).toEqual(NO_MERGE_ORDER);
    loader.sync("/a", prs(1));
    expect(reads).toHaveLength(2);
  });

  it("reads on request for a repository whose list is empty or not read yet", async () => {
    const { loader, reads, state } = setup();
    loader.sync("/a", []);
    expect(reads).toHaveLength(0);
    void loader.load();
    expect(reads.map((r) => r.repo)).toEqual(["/a"]);
    // The panel's own refresh, with nothing listed still, keeps it going and then on screen.
    loader.sync("/a", []);
    reads[0].resolve(report(1));
    await flush();
    loader.sync("/a", []);
    expect(state().order).toEqual(report(1));
    loader.sync("/b", []);
    expect(state()).toEqual(NO_MERGE_ORDER);
  });

  it("keeps the last order through a failed Refresh, and says why it failed", async () => {
    const { loader, reads, state } = setup();
    loader.sync("/a", prs(1));
    reads[0].resolve(report(1));
    await flush();
    const again = loader.load();
    expect(state()).toEqual({ order: report(1), loading: true, error: null });
    reads[1].reject(new Error("merge-tree failed"));
    expect(await again).toBeNull();
    expect(state().order).toEqual(report(1));
    expect(state().loading).toBe(false);
    expect(state().error).toContain("merge-tree failed");
  });

  it("does not show one repository's order under another", async () => {
    const { loader, reads, state } = setup();
    loader.sync("/a", prs(1));
    reads[0].resolve(report(1));
    await flush();
    loader.sync("/b", prs(1));
    expect(state()).toEqual({ order: null, loading: true, error: null });
    expect(reads[1].repo).toBe("/b");
  });

  it("reads nothing without pull requests, or once disposed", async () => {
    const { loader, reads, state } = setup();
    expect(await loader.load()).toBeNull();
    loader.sync("/a", prs(1));
    loader.dispose();
    reads[0].resolve(report(1));
    await flush();
    expect(state().order).toBeNull();
    expect(await loader.load()).toBeNull();
    expect(reads).toHaveLength(1);
  });
});
