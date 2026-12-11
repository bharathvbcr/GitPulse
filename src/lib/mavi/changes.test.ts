import { describe, expect, it } from "vitest";
import {
  allTurnTotals,
  buildFilePatchFromMaviHunk,
  changedTurns,
  collectChanges,
  commentsOverlappingHunk,
  describeCode,
  hasAnyChange,
  parsePatch,
} from "./changes";
import { applyLine, emptyThread } from "./reduce";
import type { ReviewComment } from "../diff/reviewComments";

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

describe("buildFilePatchFromMaviHunk", () => {
  it("builds a selective FilePatch for a modified hunk with all +/- lines selected", () => {
    const patch = buildFilePatchFromMaviHunk("src/app.ts", {
      oldStart: 10,
      oldLines: 3,
      newStart: 10,
      newLines: 4,
      lines: [" const a = 1;", "-const b = 2;", "+const b = 3;", "+const c = 4;", " return a;"],
    });
    expect(patch).toEqual({
      old_path: "src/app.ts",
      new_path: "src/app.ts",
      hunks: [
        {
          old_start: 10,
          old_lines: 3,
          new_start: 10,
          new_lines: 4,
          header: "@@ -10,3 +10,4 @@",
          lines: [
            { line_type: "Context", old_line_no: 10, new_line_no: 10, content: "const a = 1;", is_selected: false },
            { line_type: "Deletion", old_line_no: 11, new_line_no: undefined, content: "const b = 2;", is_selected: true },
            { line_type: "Addition", old_line_no: undefined, new_line_no: 11, content: "const b = 3;", is_selected: true },
            { line_type: "Addition", old_line_no: undefined, new_line_no: 12, content: "const c = 4;", is_selected: true },
            { line_type: "Context", old_line_no: 12, new_line_no: 13, content: "return a;", is_selected: false },
          ],
        },
      ],
    });
  });

  it("uses /dev/null for whole-file creation and returns null for context-only hunks", () => {
    const created = buildFilePatchFromMaviHunk("src/new.ts", {
      oldStart: 0,
      oldLines: 0,
      newStart: 1,
      newLines: 1,
      lines: ["+export const ok = true;"],
    });
    expect(created?.old_path).toBe("/dev/null");
    expect(created?.new_path).toBe("src/new.ts");

    expect(
      buildFilePatchFromMaviHunk("src/ctx.ts", {
        oldStart: 1,
        oldLines: 1,
        newStart: 1,
        newLines: 1,
        lines: [" unchanged"],
      }),
    ).toBeNull();
  });
});

describe("commentsOverlappingHunk", () => {
  it("selects only comments in the same file whose line range overlaps the reverted hunk", () => {
    const hunk = { oldStart: 10, oldLines: 3, newStart: 10, newLines: 4, lines: [" a", "-b", "+c", "+d"] };
    const comments: ReviewComment[] = [
      { id: "c1", scopeKey: "mavi:k", filePath: "src/a.ts", startLine: 11, endLine: 12, side: "new", snippet: "", note: "in range", createdAt: 1 },
      { id: "c2", scopeKey: "mavi:k", filePath: "src/a.ts", startLine: 25, endLine: 25, side: "new", snippet: "", note: "outside", createdAt: 2 },
      { id: "c3", scopeKey: "mavi:k", filePath: "src/a.ts", startLine: 10, endLine: 10, side: "old", snippet: "", note: "old in range", createdAt: 3 },
      { id: "c4", scopeKey: "mavi:k", filePath: "src/b.ts", startLine: 11, endLine: 11, side: "new", snippet: "", note: "other file", createdAt: 4 },
    ];
    expect(commentsOverlappingHunk(comments, "src/a.ts", hunk).map((c) => c.id)).toEqual(["c1", "c3"]);
  });
});
