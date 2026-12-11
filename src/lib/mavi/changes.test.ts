import { describe, expect, it } from "vitest";
import { allTurnTotals, changedTurns, collectChanges, describeCode, hasAnyChange, parsePatch, parseUnifiedDiff } from "./changes";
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

describe("parseUnifiedDiff", () => {
  it("splits multi-file git diffs by file path and falls back to provided files for headerless hunks", () => {
    const multi = [
      "diff --git a/src/a.ts b/src/a.ts",
      "--- a/src/a.ts",
      "+++ b/src/a.ts",
      "@@ -1,2 +1,2 @@",
      "-oldA",
      "+newA",
      "diff --git a/src/b.ts b/src/b.ts",
      "--- a/src/b.ts",
      "+++ b/src/b.ts",
      "@@ -4 +4,2 @@",
      " keep",
      "+addedB",
    ].join("\n");
    const byFile = parseUnifiedDiff(multi);
    expect([...byFile.keys()]).toEqual(["src/a.ts", "src/b.ts"]);
    expect(byFile.get("src/a.ts")?.[0]?.lines).toEqual(["-oldA", "+newA"]);
    expect(byFile.get("src/b.ts")?.[0]?.lines).toEqual([" keep", "+addedB"]);

    const single = parseUnifiedDiff("@@ -1 +1 @@\n-before\n+after", ["src/only.rs"]);
    expect(single.get("src/only.rs")?.[0]?.lines).toEqual(["-before", "+after"]);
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
