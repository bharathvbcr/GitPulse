// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { buildPrStackIndex, groupPullRequestsByStack } from "./prStackChain";
import { pullRequestFixture } from "./pullRequestFixture";

describe("prStackChain", () => {
  it("groups a linear 3-PR stack in order and builds parent/child context", () => {
    const pr1 = pullRequestFixture({ number: 101, head_ref: "feat/b1", base_ref: "main" });
    const pr2 = pullRequestFixture({ number: 102, head_ref: "feat/b2", base_ref: "feat/b1" });
    const pr3 = pullRequestFixture({ number: 103, head_ref: "feat/b3", base_ref: "feat/b2" });
    const solo = pullRequestFixture({ number: 104, head_ref: "fix/typo", base_ref: "main" });

    // Input order intentionally scrambled (child before parent).
    const index = buildPrStackIndex([pr3, solo, pr1, pr2]);
    expect(index.roots.map((pr) => pr.number)).toEqual([101]);
    expect(index.byNumber.has(104)).toBe(false);

    const ctx1 = index.byNumber.get(101);
    expect(ctx1).toMatchObject({ position: 1, total: 3, parent: null, rootBaseRef: "main" });
    expect(ctx1?.children.map((c) => c.number)).toEqual([102]);
    expect(ctx1?.chain.map((c) => c.number)).toEqual([101, 102, 103]);

    const ctx2 = index.byNumber.get(102);
    expect(ctx2).toMatchObject({ position: 2, total: 3, rootBaseRef: "main" });
    expect(ctx2?.parent?.number).toBe(101);
    expect(ctx2?.children.map((c) => c.number)).toEqual([103]);

    const ctx3 = index.byNumber.get(103);
    expect(ctx3).toMatchObject({ position: 3, total: 3, rootBaseRef: "main" });
    expect(ctx3?.parent?.number).toBe(102);
    expect(ctx3?.children).toEqual([]);

    const grouped = groupPullRequestsByStack([pr3, solo, pr1, pr2]);
    expect(
      grouped.map((r) => [r.pr.number, r.depth, r.parentNumber, r.stackPosition, r.stackSize]),
    ).toEqual([
      [104, 0, null, 1, 1],
      [101, 0, null, 1, 3],
      [102, 1, 101, 2, 3],
      [103, 2, 102, 3, 3],
    ]);
  });

  it("handles branching stacks where one parent PR has multiple children", () => {
    const root = pullRequestFixture({ number: 10, head_ref: "feat/base", base_ref: "main" });
    const left = pullRequestFixture({ number: 11, head_ref: "feat/left", base_ref: "feat/base" });
    const right = pullRequestFixture({ number: 12, head_ref: "feat/right", base_ref: "feat/base" });
    const leftLeaf = pullRequestFixture({ number: 13, head_ref: "feat/left-leaf", base_ref: "feat/left" });

    const index = buildPrStackIndex([root, left, right, leftLeaf]);
    const rootCtx = index.byNumber.get(10);
    expect(rootCtx?.children.map((c) => c.number)).toEqual([11, 12]);
    expect(rootCtx?.chain.map((c) => c.number)).toEqual([10, 11, 13, 12]);

    const grouped = groupPullRequestsByStack([root, left, right, leftLeaf]);
    expect(grouped.map((r) => [r.pr.number, r.depth, r.parentNumber])).toEqual([
      [10, 0, null],
      [11, 1, 10],
      [13, 2, 11],
      [12, 1, 10],
    ]);
  });

  it("resists cycles without infinite loops and degrades cyclic PRs to flat rows", () => {
    const a = pullRequestFixture({ number: 20, head_ref: "branch/a", base_ref: "branch/b" });
    const b = pullRequestFixture({ number: 21, head_ref: "branch/b", base_ref: "branch/a" });
    const onCycle = pullRequestFixture({ number: 22, head_ref: "branch/c", base_ref: "branch/a" });
    const selfLoop = pullRequestFixture({ number: 23, head_ref: "branch/self", base_ref: "branch/self" });

    const index = buildPrStackIndex([a, b, onCycle, selfLoop]);
    expect(index.roots).toEqual([]);
    expect(index.byNumber.size).toBe(0);

    const grouped = groupPullRequestsByStack([a, b, onCycle, selfLoop]);
    expect(grouped.map((r) => [r.pr.number, r.depth, r.parentNumber])).toEqual([
      [20, 0, null],
      [21, 0, null],
      [22, 0, null],
      [23, 0, null],
    ]);
  });

  it("never links cross-repository fork PRs into a local stack chain", () => {
    const localBase = pullRequestFixture({ number: 30, head_ref: "feat/auth", base_ref: "main" });
    const forkChild = pullRequestFixture({
      number: 31,
      head_ref: "feat/oauth",
      base_ref: "feat/auth",
      is_cross_repository: true,
    });
    const forkSameHead = pullRequestFixture({
      number: 32,
      head_ref: "feat/other",
      base_ref: "main",
      is_cross_repository: true,
    });
    const localOnForkName = pullRequestFixture({
      number: 33,
      head_ref: "feat/local",
      base_ref: "feat/other",
    });

    const index = buildPrStackIndex([localBase, forkChild, forkSameHead, localOnForkName]);
    expect(index.byNumber.size).toBe(0);

    const grouped = groupPullRequestsByStack([localBase, forkChild, forkSameHead, localOnForkName]);
    expect(grouped.every((r) => r.depth === 0 && r.parentNumber === null && r.stackSize === 1)).toBe(true);
  });

  it("degrades cleanly to flat rows when a parent PR is filtered out or truncated", () => {
    const pr2 = pullRequestFixture({ number: 42, head_ref: "feat/b2", base_ref: "feat/b1" });
    const pr3 = pullRequestFixture({ number: 43, head_ref: "feat/b3", base_ref: "feat/b2" });

    // Parent #41 (feat/b1) is absent (filtered or truncated).
    const grouped = groupPullRequestsByStack([pr2, pr3]);
    expect(grouped.map((r) => [r.pr.number, r.depth, r.parentNumber])).toEqual([
      [42, 0, null],
      [43, 1, 42],
    ]);
  });
});
