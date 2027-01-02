// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** A row is handed back as the same object until something it was made from changes. */
import { describe, expect, it } from "vitest";
import { applyLine, emptyThread } from "./reduce";
import { parseMcpToolName, toolInputText, toRows, type Row } from "./rows";
import type { ThreadState } from "./types";

const apply = (state: ThreadState, value: unknown) => applyLine(state, JSON.stringify(value));
const call = (id: string, name: string, input: Record<string, unknown>) => ({
  type: "assistant",
  message: { id: `m-${id}`, content: [{ type: "tool_use", id, name, input }] },
});
const result = (id: string, isError = false) => ({
  type: "user",
  message: { content: [{ type: "tool_result", tool_use_id: id, content: "x", is_error: isError }] },
});
const say = (id: string) => ({ type: "assistant", message: { id, content: [{ type: "text", text: id }] } });

function thread(): ThreadState {
  const state = emptyThread();
  apply(state, { type: "mavi_user", text: "go", turn: 1 });
  apply(state, call("a", "Edit", { file_path: "/repo/a.ts", old_string: "1", new_string: "2" }));
  apply(state, result("a"));
  apply(state, say("between"));
  apply(state, call("b", "Read", { file_path: "/repo/b.ts" }));
  return state;
}

const tools = (rows: Row[], n: number) => rows.filter((r) => r.kind === "tools")[n]!;

describe("rows reused between updates", () => {
  it("keeps every row nothing touched", () => {
    const state = thread();
    const before = toRows(state.items, "/repo");
    apply(state, result("b"));
    apply(state, say("after"));
    const after = toRows(state.items, "/repo");
    expect(after).toHaveLength(before.length + 1);
    expect(after.map((row, i) => row === before[i])).toEqual([true, true, true, false, false]);
    expect(tools(after, 0)).toMatchObject({ editedFiles: ["a.ts"], failed: 0 });
  });

  it("replaces a row in an old turn when a late result changes it", () => {
    const state = thread();
    apply(state, { type: "result", subtype: "error_during_execution" });
    expect(tools(toRows(state.items, "/repo"), 1)).toMatchObject({ failed: 0, running: null });
    apply(state, { type: "mavi_user", text: "next", turn: 2 });
    toRows(state.items, "/repo");
    apply(state, result("b", true));
    expect(tools(toRows(state.items, "/repo"), 1)).toMatchObject({ failed: 1 });
  });

  it("replaces a group's row when it grows, its input arrives, or the root changes", () => {
    const state = thread();
    apply(state, { type: "stream_event", event: { type: "message_start", message: { id: "s" } } });
    apply(state, {
      type: "stream_event",
      event: { type: "content_block_start", index: 0, content_block: { type: "tool_use", id: "c", name: "Edit", input: {} } },
    });
    expect(tools(toRows(state.items, "/repo"), 1)).toMatchObject({ editedFiles: [], summary: "Read 1 file · Edited 1 file" });
    apply(state, call("c", "Edit", { file_path: "/repo/c.ts", old_string: "", new_string: "x" }));
    expect(tools(toRows(state.items, "/repo"), 1)).toMatchObject({ editedFiles: ["c.ts"] });
    expect(tools(toRows(state.items, null), 1)).toMatchObject({ editedFiles: ["/repo/c.ts"] });
  });

  it("does not read a thought's text while it streams", () => {
    const thought = {
      kind: "thinking" as const,
      id: "t",
      turn: 1,
      messageId: "m",
      streaming: true,
      final: false,
      get text(): string {
        throw new Error("read");
      },
    };
    expect(toRows([thought], null)).toHaveLength(1);
  });
});

describe("a subagent's calls", () => {
  const sub = (parent: string, line: object) => ({ ...line, parent_tool_use_id: parent });
  const group = (rows: Row[], n = 0) => {
    const row = tools(rows, n);
    if (row?.kind !== "tools") throw new Error("no such tools row");
    return row;
  };
  const nestedIds = (rows: Row[], n = 0) =>
    [...group(rows, n).childrenByParent].map(([parent, calls]) => [parent, calls.map((c) => c.id)]);

  it("sit under the call that started them, at any depth, and mark the group", () => {
    const state = emptyThread();
    apply(state, call("task", "Task", { description: "Fix tests" }));
    apply(state, sub("task", call("read", "Read", { file_path: "/repo/a.ts" })));
    apply(state, sub("task", call("inner", "Agent", { description: "Look deeper" })));
    apply(state, sub("inner", call("edit", "Edit", { file_path: "/repo/b.ts", old_string: "1", new_string: "2" })));
    apply(state, sub("inner", call("bash", "Bash", { command: "false" })));
    apply(state, sub("inner", result("bash", true)));
    const rows = toRows(state.items, "/repo");
    expect(rows).toHaveLength(1);
    expect(group(rows).tools.map((t) => t.id)).toEqual(["task"]);
    expect(nestedIds(rows)).toEqual([
      ["task", ["read", "inner"]],
      ["inner", ["edit", "bash"]],
    ]);
    expect(group(rows)).toMatchObject({ summary: "Ran 1 subagent", failed: 1, editedFiles: ["b.ts"] });
  });

  it("replace only their own group's row when one starts or finishes", () => {
    const state = emptyThread();
    apply(state, call("other", "Read", { file_path: "/repo/a.ts" }));
    apply(state, say("between"));
    apply(state, call("task", "Task", { description: "Check" }));
    const first = toRows(state.items, "/repo");
    apply(state, sub("task", call("bash", "Bash", { command: "ls" })));
    const second = toRows(state.items, "/repo");
    expect(second.map((row, i) => row === first[i])).toEqual([true, true, false]);
    expect(nestedIds(second, 1)).toEqual([["task", ["bash"]]]);
    expect(toRows(state.items, "/repo")[2]).toBe(second[2]);
    apply(state, sub("task", result("bash", true)));
    expect(group(toRows(state.items, "/repo"), 1).failed).toBe(1);
  });

  it("leave an open request in the main flow and nest it once it is answered", () => {
    const state = emptyThread();
    apply(state, call("task", "Task", { description: "Check" }));
    apply(state, sub("task", call("bash", "Bash", { command: "ls" })));
    apply(state, {
      type: "control_request",
      request_id: "r",
      request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "bash", input: { command: "ls" } },
    });
    const open = toRows(state.items, "/repo");
    expect(open.map((r) => r.kind)).toEqual(["tools", "approval"]);
    expect(nestedIds(open)).toEqual([]);
    apply(state, { type: "mavi_answered", request_id: "r", decision: "allow" });
    const answered = toRows(state.items, "/repo");
    expect(answered.map((r) => r.kind)).toEqual(["tools"]);
    expect(nestedIds(answered)).toEqual([["task", ["bash"]]]);
  });

  it("stay in the flow when the call that started them is gone from the list", () => {
    const state = emptyThread();
    apply(state, sub("gone", call("orphan", "Agent", { description: "Left over" })));
    apply(state, sub("orphan", call("read", "Read", { file_path: "/repo/a.ts" })));
    const rows = toRows(state.items, "/repo");
    expect(group(rows).tools.map((t) => t.id)).toEqual(["orphan"]);
    expect(nestedIds(rows)).toEqual([["orphan", ["read"]]]);
  });
});

describe("toolInputText", () => {
  it("shows the input beside a result, a partial one while it streams, and marks a cut", () => {
    expect(toolInputText({ input: { command: "ls" }, partialInput: "", result: "a.ts" })).toBe('{\n  "command": "ls"\n}');
    expect(toolInputText({ input: {}, partialInput: '{"comm', result: "" })).toBe('{"comm');
    expect(toolInputText({ input: {}, partialInput: "", result: "" })).toBe("{}");
    expect(toolInputText({ input: {}, partialInput: "", result: "done" })).toBe("");
    const cut = toolInputText({ input: { content: "x".repeat(5000) }, partialInput: "", result: "" });
    expect(cut).toHaveLength(3002);
    expect(cut.endsWith("\n…")).toBe(true);
  });
});

describe("MCP tool summaries", () => {
  it("preserves server:tool provenance for mcp__<server>__<tool> calls", () => {
    expect(parseMcpToolName("mcp__github__list_issues")).toEqual({
      server: "github",
      tool: "list_issues",
    });
    expect(parseMcpToolName("Read")).toBeNull();

    const state = emptyThread();
    apply(state, call("m1", "mcp__github__list_issues", { repo: "GitPulse" }));
    apply(state, result("m1"));
    const rows = toRows(state.items, "/repo");
    expect(tools(rows, 0)).toMatchObject({ summary: "Used github:list_issues" });
  });
});

describe("incremental prefix caching in toRows", () => {
  it("reuses immutable prefix without re-scanning older settled items on tail append", () => {
    const state = emptyThread();
    apply(state, { type: "mavi_user", text: "turn 1", turn: 1 });
    apply(state, { type: "assistant", message: { id: "th1", content: [{ type: "thinking", thinking: "deep thought" }] } });
    apply(state, call("t1", "Read", { file_path: "/repo/a.ts" }));
    apply(state, result("t1"));
    apply(state, say("reply 1"));

    // Prime the cache
    const before = toRows(state.items, "/repo");
    expect(before).toHaveLength(4);

    // Spy on the settled older thinking item's `text` getter
    const thought = state.items.find((i) => i.kind === "thinking")!;
    if (thought.kind !== "thinking") throw new Error("expected thinking item");
    let textReads = 0;
    const originalText = thought.text;
    Object.defineProperty(thought, "text", {
      get() {
        textReads += 1;
        return originalText;
      },
      configurable: true,
    });

    // Tail append should reuse the immutable prefix and NOT re-read `thought.text`
    apply(state, say("reply 2"));
    const after = toRows(state.items, "/repo");
    expect(after).toHaveLength(before.length + 1);
    expect(after[0]).toBe(before[0]);
    expect(after[1]).toBe(before[1]);
    expect(after[2]).toBe(before[2]);
    expect(after[3]).toBe(before[3]);
    expect(textReads).toBe(0);
  });

  it("matches fresh full-scan toRows across tail appends, subagents, late results, and TRIM_CHUNK splices", () => {
    const state = emptyThread();
    // Build > 4000 items to exercise MAX_ITEMS = 4000 and TRIM_CHUNK = 200 splice
    for (let i = 0; i < 1020; i++) {
      apply(state, { type: "mavi_user", text: `u${i}`, turn: i + 1 });
      apply(state, call(`r${i}`, "Read", { file_path: `/repo/f${i % 10}.ts` }));
      apply(state, result(`r${i}`));
      apply(state, say(`a${i}`));
      if (i % 250 === 0 || i === 1019) {
        const inc = toRows(state.items, "/repo");
        const full = toRows([...state.items], "/repo");
        expect(inc).toEqual(full);
      }
    }
    // Late result mutating an older tool in place still matches full scan
    const olderTool = state.items.find((it) => it.kind === "tool");
    if (olderTool?.kind === "tool") {
      apply(state, result(olderTool.id, true));
      expect(toRows(state.items, "/repo")).toEqual(toRows([...state.items], "/repo"));
    }
  });
});
