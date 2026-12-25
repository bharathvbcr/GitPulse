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
    expect(source).toContain('(!triage || triage.diff.source === "empty" || triage.diff.source === "pr_paths") && (next?.patch || prFiles)');
    expect(source).toContain('const ofThisHead = patchCurrent && patchHead !== "other";');
    expect(source).toMatch(/const paths = !ofThisHead\s+\? null\s+: \(prFiles\?\.map\(\(file\) => file\.path\) \?\? \(diff\?\.patch \? extractPatchPaths\(diff\.patch\) : null\)\);/);
  });

  it("adds no page or file to a list that is being read again", () => {
    for (const [name, end] of [["loadMoreFiles", "async function loadPrFile("], ["loadPrFile", "function reviewStateTone("]]) {
      const body = source.slice(source.indexOf(`async function ${name}(`), source.indexOf(end));
      expect(body.indexOf("diffLoading")).toBeGreaterThan(-1);
      expect(body.indexOf("diffLoading")).toBeLessThan(body.indexOf("await "));
    }
  });

  it("maps unknown risk to a neutral tone rather than ok", () => {
    expect(source).toContain('if (risk === "unknown") return "neutral";');
  });
});
