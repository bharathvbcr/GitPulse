import { describe, expect, it } from "vitest";
import { computeLineDiff, diffCounts } from "./rulesDiff";

describe("rulesDiff", () => {
  it("returns empty list for two empty strings", () => {
    expect(computeLineDiff("", "")).toEqual([]);
    expect(diffCounts([])).toEqual({ added: 0, removed: 0 });
  });

  it("returns context lines when content is unchanged", () => {
    const lines = computeLineDiff("alpha\nbeta", "alpha\nbeta");
    expect(lines).toEqual([
      { kind: "context", text: "alpha" },
      { kind: "context", text: "beta" },
    ]);
    expect(diffCounts(lines)).toEqual({ added: 0, removed: 0 });
  });

  it("computes additions, removals, and unchanged context", () => {
    const lines = computeLineDiff("one\ntwo\nthree", "one\ntwo-edited\nthree\nfour");
    expect(lines).toEqual([
      { kind: "context", text: "one" },
      { kind: "remove", text: "two" },
      { kind: "add", text: "two-edited" },
      { kind: "context", text: "three" },
      { kind: "add", text: "four" },
    ]);
    expect(diffCounts(lines)).toEqual({ added: 2, removed: 1 });
  });

  it("handles creating a new file from empty before content", () => {
    const lines = computeLineDiff("", "# CLAUDE.md\n\nFollow repo conventions.");
    expect(lines).toEqual([
      { kind: "add", text: "# CLAUDE.md" },
      { kind: "add", text: "" },
      { kind: "add", text: "Follow repo conventions." },
    ]);
    expect(diffCounts(lines)).toEqual({ added: 3, removed: 0 });
  });

  it("handles deleting all content cleanly", () => {
    const lines = computeLineDiff("line 1\nline 2", "");
    expect(lines).toEqual([
      { kind: "remove", text: "line 1" },
      { kind: "remove", text: "line 2" },
    ]);
    expect(diffCounts(lines)).toEqual({ added: 0, removed: 2 });
  });
});
