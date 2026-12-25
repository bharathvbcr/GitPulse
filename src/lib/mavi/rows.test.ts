// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** A row is handed back as the same object until something it was made from changes. */
import { describe, expect, it } from "vitest";
import { applyLine, emptyThread } from "./reduce";
import { toRows, type Row } from "./rows";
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
