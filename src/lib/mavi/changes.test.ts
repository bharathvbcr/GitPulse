// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { allTurnTotals, changedTurns, collectChanges, countLines, describeCode, hasAnyChange, hunksFromInput, parsePatch } from "./changes";
import { applyLine, emptyThread } from "./reduce";

describe("hunksFromInput", () => {
  const edit = (old_string: string, new_string: string) => hunksFromInput({ name: "Edit", input: { old_string, new_string } })[0]!;
  const numbered = (count: number, name = "line") => Array.from({ length: count }, (_, i) => `${name} ${i}\n`).join("");

  it("says when an edit adds or removes the line break at the end", () => {
    expect(edit("# note\n", "# note")).toMatchObject({ lines: [" # note"], endBreak: "removed" });
    expect(edit("# note", "# note\n")).toMatchObject({ lines: [" # note"], endBreak: "added" });
    expect(edit("a\r\n", "a").endBreak).toBe("removed");
    // Beside another change as well.
    expect(edit("a\nb\n", "a\nc")).toMatchObject({ lines: [" a", "-b", "+c"], endBreak: "removed" });
    for (const [from, to] of [["a\n", "b\n"], ["a", "b"], ["", "a\n"], ["a\n", ""]] as const) {
      expect(edit(from, to), JSON.stringify([from, to])).not.toHaveProperty("endBreak");
    }
  });

  it("carries how many lines it left out, and none at its limit", () => {
    const write = (count: number) => hunksFromInput({ name: "Write", input: { content: numbered(count) } })[0]!;
    expect(write(400).lines).toHaveLength(400);
    expect(write(400)).not.toHaveProperty("dropped");
    expect(write(401).lines).toHaveLength(400);
    expect(write(401).dropped).toEqual({ context: 0, removed: 0, added: 1 });
    expect(countLines([write(5000)])).toEqual({ added: 5000, removed: 0 });
  });

  it("counts what it left out of each part of an edit", () => {
    const hunk = edit(
      numbered(410, "head") + numbered(500, "old") + numbered(405, "tail"),
      numbered(410, "head") + numbered(600, "new") + numbered(405, "tail"),
    );
    expect(hunk.lines).toHaveLength(1600);
    expect(hunk.dropped).toEqual({ context: 15, removed: 100, added: 200 });
    expect(countLines([hunk])).toEqual({ added: 600, removed: 500 });
  });
});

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

describe("allTurnTotals over a thread it has counted before", () => {
  const edit = (id: string, name = "Edit") =>
    JSON.stringify({ type: "assistant", message: { id, content: [{ type: "tool_use", id, name, input: { file_path: `/r/${id}.ts`, old_string: "a", new_string: "b\nc", content: "1\n2\n3" } }] } });
  const result = (id: string, lines: string[] | null, isError = false) =>
    JSON.stringify({
      type: "user",
      message: { content: [{ type: "tool_result", tool_use_id: id, content: "x", is_error: isError }] },
      ...(lines ? { tool_use_result: { structuredPatch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines }] } } : {}),
    });

  it("reads each edit's lines once, and counts again when its hunks, tool or outcome change", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "a", turn: 1 }));
    applyLine(state, edit("t"));
    expect(allTurnTotals(state, null).get(1)).toEqual({ files: 1, added: 2, removed: 1 });
    applyLine(state, result("t", ["-a", "+b", "+c", "+d"]));
    const tool = state.items.find((i) => i.kind === "tool")!;
    if (tool.kind !== "tool") throw new Error("no tool");
    let reads = 0;
    const lines = tool.patch![0]!.lines;
    tool.patch = [{ ...tool.patch![0]!, get lines() { reads += 1; return lines; } }];
    expect(allTurnTotals(state, null).get(1)).toEqual({ files: 1, added: 3, removed: 1 });
    applyLine(state, edit("u"));
    expect(allTurnTotals(state, null).get(1)).toEqual({ files: 2, added: 5, removed: 2 });
    expect(reads).toBe(1);

    // A call that failed after all wrote nothing.
    applyLine(state, result("u", null, true));
    expect(allTurnTotals(state, null).get(1)).toEqual({ files: 1, added: 3, removed: 1 });
    tool.patch = null;
    tool.name = "Write";
    expect(allTurnTotals(state, null).get(1)).toEqual({ files: 1, added: 3, removed: 0 });
  });

  it("reuses immutable prefix without re-scanning older settled edit tools on tail append", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "turn 1", turn: 1 }));
    applyLine(state, edit("e1"));
    applyLine(state, result("e1", ["-a", "+b", "+c"]));
    applyLine(state, JSON.stringify({ type: "result", subtype: "success", duration_ms: 10, total_cost_usd: 0.01 }));

    const before = allTurnTotals(state, "/r");
    expect(before.get(1)).toEqual({ files: 1, added: 2, removed: 1 });

    const settledTool = state.items.find((i) => i.kind === "tool")!;
    if (settledTool.kind !== "tool") throw new Error("expected tool");
    let statusReads = 0;
    const origStatus = settledTool.status;
    Object.defineProperty(settledTool, "status", {
      get() {
        statusReads += 1;
        return origStatus;
      },
      configurable: true,
    });

    // Append a new turn at the tail
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "turn 2", turn: 2 }));
    applyLine(state, edit("e2"));
    const after = allTurnTotals(state, "/r");
    expect(after.get(1)).toEqual({ files: 1, added: 2, removed: 1 });
    expect(after.get(2)).toEqual({ files: 1, added: 2, removed: 1 });
    expect(statusReads).toBe(0);
  });

  it("matches fresh full-scan allTurnTotals across tail appends, turnFiles, and TRIM_CHUNK splices", () => {
    const state = emptyThread();
    for (let i = 0; i < 1020; i++) {
      const turn = i + 1;
      applyLine(state, JSON.stringify({ type: "mavi_user", text: `u${i}`, turn }));
      applyLine(state, edit(`e${i}`));
      applyLine(state, result(`e${i}`, ["-a", "+b"]));
      applyLine(state, JSON.stringify({ type: "assistant", message: { id: `a${i}`, content: [{ type: "text", text: "ok" }] } }));
      if (i % 250 === 0 || i === 1019) {
        const inc = allTurnTotals(state, "/r");
        const full = allTurnTotals({ ...state, items: [...state.items] }, "/r");
        expect(inc).toEqual(full);
      }
    }
  });
});
