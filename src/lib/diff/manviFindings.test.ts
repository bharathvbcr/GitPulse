// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { splitUnifiedPatch } from "./unifiedPatch";
import {
  distinctPersonas,
  filterManviFindings,
  partitionManviFindings,
  severityCounts,
  worstFindingTone,
} from "./manviFindings";
import type { ManviReviewFinding } from "../github/manviReview";

const sampleFiles = splitUnifiedPatch(
  [
    "diff --git a/src/a.ts b/src/a.ts",
    "--- a/src/a.ts",
    "+++ b/src/a.ts",
    "@@ -4,3 +4,3 @@",
    " four",
    "-old five",
    "+five",
    " six",
    "",
  ].join("\n"),
);

const makeFinding = (over: Partial<ManviReviewFinding>): ManviReviewFinding => ({
  id: "f-1",
  severity: "high",
  summary: "Issue",
  note: "",
  quote: "",
  persona: "security",
  confidence: "high",
  path: "src/a.ts",
  line: 5,
  line_at_head: true,
  ...over,
});

describe("manviFindings helpers", () => {
  it("filters by dismissed IDs, severity, and persona", () => {
    const items = [
      makeFinding({ id: "1", severity: "high", persona: "security" }),
      makeFinding({ id: "2", severity: "medium", persona: "correctness" }),
      makeFinding({ id: "3", severity: "low", persona: "security" }),
    ];
    expect(filterManviFindings(items, new Set(["1"]), "all", "all").map((f) => f.id)).toEqual(["2", "3"]);
    expect(filterManviFindings(items, new Set(), "medium", "all").map((f) => f.id)).toEqual(["2"]);
    expect(filterManviFindings(items, new Set(), "all", "security").map((f) => f.id)).toEqual(["1", "3"]);
    expect(severityCounts(items, new Set(["1"]))).toEqual([
      { severity: "medium", count: 1 },
      { severity: "low", count: 1 },
    ]);
    expect(distinctPersonas(items, new Set(["2"]))).toEqual(["security"]);
  });

  it("partitions anchored and unanchored findings and indexes by path and line", () => {
    const anchored = makeFinding({ id: "a", path: "src/a.ts", line: 5 });
    const flagged = makeFinding({ id: "u1", path: "src/a.ts", line: 5 });
    const offLine = makeFinding({ id: "u2", path: "src/a.ts", line: 40 });
    const otherFile = makeFinding({ id: "u3", path: "src/other.ts", line: 5 });
    const noPlace = makeFinding({ id: "u4", path: "", line: null });

    const oldSide = makeFinding({ id: "u5", line_at_head: false });

    const result = partitionManviFindings([anchored, flagged, offLine, otherFile, noPlace, oldSide], ["u1"], sampleFiles);
    expect(result.anchored.map((f) => f.id)).toEqual(["a"]);
    expect(result.unanchored.map((f) => f.id)).toEqual(["u1", "u2", "u3", "u4", "u5"]);
    expect(result.byPath.get("src/a.ts")?.map((f) => f.id)).toEqual(["a"]);
    expect(result.byPathAndLine.get("src/a.ts")?.get(5)?.map((f) => f.id)).toEqual(["a"]);
    expect(worstFindingTone([makeFinding({ severity: "low" }), makeFinding({ severity: "medium" })])).toBe("warn");
    expect(worstFindingTone([makeFinding({ severity: "low" }), makeFinding({ severity: "high" })])).toBe("danger");
  });
});
