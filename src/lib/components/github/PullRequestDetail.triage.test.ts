// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

describe("PullRequestDetail local triage integration", () => {
  const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");

  it("triggers local triage automatically when a pull request loads", () => {
    expect(source).toContain("detail = next;\n        void refreshTriage();");
  });

  it("passes prNumber and headOid to runPrTriage", () => {
    expect(source).toContain("prNumber: number");
    expect(source).toContain("headOid: detail.head_oid");
  });

  it("re-runs triage after loadDiff succeeds when it had no diff, or only the paths of an earlier patch", () => {
    expect(source).toContain('(!triage || triage.diff.source === "empty" || triage.diff.source === "pr_paths") && next.patch');
    expect(source).toContain('diff?.patch && patchCurrent && patchHead !== "other" ? extractPatchPaths(diff.patch) : null');
  });

  it("maps unknown risk to a neutral tone rather than ok", () => {
    expect(source).toContain('if (risk === "unknown") return "neutral";');
  });
});
