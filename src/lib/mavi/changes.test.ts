import { describe, expect, it } from "vitest";
import {
  allTurnTotals,
  changedTurns,
  collectChanges,
  describeCode,
  hasAnyChange,
  hunksFromInput,
  hunksToUnifiedDiff,
  parsePatch,
} from "./changes";
import { applyLine, emptyThread } from "./reduce";

describe("parsePatch", () => {
  it("reads hunks, default line counts and binary markers from git's output", () => {
    const patch = [
      "diff --git a/a.ts b/a.ts",
      "--- a/a.ts",
      "+++ b/a.ts",
      "@@ -3,2 +3,3 @@ fn",
      " keep",
      "-old",
      "+new",
      "+more",
      "\\ No newline at end of file",
      "@@ -10 +11 @@",
      "-x",
      "+y",
    ].join("\n");
    const { hunks, binary } = parsePatch(patch);
    expect(binary).toBe(false);
    expect(hunks).toEqual([
      { oldStart: 3, oldLines: 2, newStart: 3, newLines: 3, lines: [" keep", "-old", "+new", "+more"] },
      { oldStart: 10, oldLines: 1, newStart: 11, newLines: 1, lines: ["-x", "+y"] },
    ]);
    expect(parsePatch("Binary files a/x.png and b/x.png differ")).toEqual({ hunks: [], binary: true });
  });
});

describe("describeCode", () => {
  it("puts a porcelain code in words", () => {
    expect([null, "  ", "??", " D", "A ", "R ", "UU", " M"].map(describeCode)).toEqual([
      "",
      "Back to HEAD",
      "New",
      "Deleted",
      "Added",
      "Renamed",
      "Conflict",
      "Modified",
    ]);
  });
});

describe("changedTurns and hasAnyChange", () => {
  it("list turns that edited or moved files, newest first, and stop at the first change", () => {
    const state = emptyThread();
    expect(hasAnyChange(state)).toBe(false);
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "a", turn: 1 }));
    applyLine(state, JSON.stringify({ type: "assistant", message: { id: "m", content: [{ type: "tool_use", id: "t", name: "Edit", input: { file_path: "/r/a.ts", old_string: "a", new_string: "b" } }] } }));
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "b", turn: 2 }));
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "c", turn: 3 }));
    applyLine(state, JSON.stringify({ type: "mavi_turn_files", turn: 3, available: true, moved: [{ path: "x", code: " M" }] }));
    expect(changedTurns(state)).toEqual([3, 1]);
    expect(hasAnyChange(state)).toBe(true);
  });
});

describe("collectChanges on an SSH thread", () => {
  it("files an edited path the host's fingerprint also names once, attributed, with its code", () => {
    // An SSH thread has no local root: the agent's edit tools and the host's
    // fingerprint both name files by their absolute path on the host.
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "a", turn: 1 }));
    applyLine(state, JSON.stringify({ type: "assistant", message: { id: "m", content: [{ type: "tool_use", id: "t", name: "Edit", input: { file_path: "/home/me/app/src/a.ts", old_string: "a", new_string: "b" } }] } }));
    applyLine(state, JSON.stringify({ type: "mavi_turn_files", turn: 1, available: true, moved: [{ path: "/home/me/app/src/a.ts", code: " M" }, { path: "/home/me/app/out.log", code: "??" }] }));
    const changes = collectChanges(state, null, { kind: "thread" });
    expect(changes.map((c) => [c.path, c.attributed, c.code])).toEqual([
      ["/home/me/app/src/a.ts", true, " M"],
      ["/home/me/app/out.log", false, "??"],
    ]);
    // The turn's footer counts the edited file once, beside the other one.
    expect(allTurnTotals(state, null).get(1)?.files).toBe(2);
  });

  it("warns about a turn whose baseline could not be read, and not about one outside Git", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "a", turn: 1, baseline: "no_repo" }));
    expect(state.items.filter((i) => i.kind === "notice")).toEqual([]);
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "b", turn: 2, baseline: "unavailable" }));
    expect(state.items.filter((i) => i.kind === "notice")).toHaveLength(1);
  });
});

describe("hunksFromInput and hunksToUnifiedDiff", () => {
  it("preserves proposed edits exceeding 400 lines without truncation", () => {
    const content = Array.from({ length: 650 }, (_, i) => `export const line${i + 1} = ${i + 1};`).join("\n");
    const hunks = hunksFromInput({ name: "Write", input: { content } });
    expect(hunks).toHaveLength(1);
    expect(hunks[0]!.newLines).toBe(650);
    expect(hunks[0]!.lines).toHaveLength(650);
    expect(hunks[0]!.lines[0]).toBe("+export const line1 = 1;");
    expect(hunks[0]!.lines[649]).toBe("+export const line650 = 650;");
  });

  it("converts MaviHunk[] into unified diff text for attributed and proposed edits", () => {
    const numbered = hunksToUnifiedDiff("src/app.ts", [
      { oldStart: 5, oldLines: 1, newStart: 5, newLines: 2, lines: ["-old", "+new1", "+new2"] },
    ]);
    expect(numbered).toBe(
      [
        "diff --git a/src/app.ts b/src/app.ts",
        "--- a/src/app.ts",
        "+++ b/src/app.ts",
        "@@ -5,1 +5,2 @@",
        "-old",
        "+new1",
        "+new2",
      ].join("\n"),
    );

    const proposed = hunksToUnifiedDiff(
      "src/app.ts",
      [{ oldStart: 0, oldLines: 1, newStart: 0, newLines: 1, lines: ["-a", "+b"] }],
      { numbered: false },
    );
    expect(proposed).toContain("@@ -0,1 +0,1 @@ Proposed");
  });
});
