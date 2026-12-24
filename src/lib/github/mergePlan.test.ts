// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { DEPENDENCY_POLICY_HELP, ignoredDependencyLines, receiptNamesPlan } from "./mergePlan";
import type { PrPlanAction } from "./types";

const HASH = "0123456789abcdef".repeat(4);

describe("receiptNamesPlan", () => {
  it("takes the whole hash, in either case, with or without words around it", () => {
    for (const receipt of [HASH, HASH.toUpperCase(), ` approved ${HASH}, thanks `]) {
      expect(receiptNamesPlan(receipt, HASH), receipt).toBe(true);
    }
  });

  it("refuses part of the hash and another plan's hash", () => {
    for (const receipt of ["", "ok", HASH.slice(0, 12), HASH.slice(0, 63), HASH.slice(1), "f".repeat(64)]) {
      expect(receiptNamesPlan(receipt, HASH), receipt).toBe(false);
    }
  });

  it("refuses everything while there is no hash", () => {
    expect(receiptNamesPlan("anything", "")).toBe(false);
  });
});

describe("ignoredDependencyLines", () => {
  function step(pr_number: number, ignored_dependencies: number[]): PrPlanAction {
    return {
      order: 1,
      pr_number,
      action: "merge",
      head_sha: "a".repeat(40),
      base_ref: "main",
      merge_method: "squash",
      stacked_on: null,
      duplicate_of: null,
      patch_id: "p",
      has_conflicts: false,
      conflict_files: [],
      is_locked_in: false,
      delete_branch: false,
      reason: "",
      depends_on: [20, 21],
      conflicts_with: [],
      in_cycle: false,
      blocked_by: [],
      ignored_dependencies,
    };
  }

  it("names each pull request with the ones it does not wait for", () => {
    expect(ignoredDependencyLines({ actions: [step(10, [20, 21]), step(11, []), step(12, [20])] })).toEqual([
      "PR #10 does not wait for #20, #21",
      "PR #12 does not wait for #20",
    ]);
  });

  it("is empty when nothing was ignored, whatever the dependencies are", () => {
    expect(ignoredDependencyLines({ actions: [step(10, [])] })).toEqual([]);
  });
});

describe("DEPENDENCY_POLICY_HELP", () => {
  it("says what is ignored and what still applies", () => {
    expect(DEPENDENCY_POLICY_HELP.strict).toContain("Nothing is ignored");
    const [ignored, applied] = DEPENDENCY_POLICY_HELP.stacked_only.split("Still applied:");
    expect(ignored).toContain("code dependencies, which DevMap guesses");
    for (const kept of ["stacked branches", "conflicts", "drafts", "checks", "branch protection"]) {
      expect(applied).toContain(kept);
      expect(ignored).not.toContain(kept);
    }
  });
});
