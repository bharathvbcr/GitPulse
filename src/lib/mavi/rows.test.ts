import { describe, expect, it } from "vitest";
import { toRows } from "./rows";
import type { ThinkingItem, TimelineItem, ToolItem } from "./types";

function user(id: string, turn: number): TimelineItem {
  return { kind: "user", id, turn, text: `msg ${id}`, at: null };
}

function assistant(id: string, turn: number, text = "ok"): TimelineItem {
  return { kind: "assistant", id, turn, messageId: id, text, streaming: false, final: true };
}

function tool(id: string, turn: number, extra: Partial<ToolItem> = {}): ToolItem {
  return {
    kind: "tool",
    id,
    turn,
    name: "Read",
    input: { file_path: `/repo/${id}.ts` },
    partialInput: "",
    status: "ok",
    result: "",
    patch: null,
    parentId: null,
    approval: null,
    background: false,
    startedAt: null,
    ...extra,
  };
}

describe("toRows incremental prefix caching", () => {
  it("does not read item.text while a thinking item is streaming", () => {
    let textReads = 0;
    const thinking: ThinkingItem = {
      kind: "thinking",
      id: "th1",
      turn: 1,
      messageId: "m1",
      streaming: true,
      final: false,
      text: "",
    };
    let backingText = "step 1";
    Object.defineProperty(thinking, "text", {
      enumerable: true,
      configurable: true,
      get() {
        textReads += 1;
        return backingText;
      },
      set(v: string) {
        backingText = v;
      },
    });

    const items: TimelineItem[] = [user("u1", 1), thinking];
    const rows = toRows(items, "/repo");
    expect(rows.map((r) => r.key)).toEqual(["u1", "th1"]);
    expect(textReads).toBe(0);

    // Once streaming stops, text is inspected to decide whether to hide empty thoughts.
    thinking.streaming = false;
    thinking.final = true;
    const afterStop = toRows(items, "/repo");
    expect(afterStop.map((r) => r.key)).toEqual(["u1", "th1"]);
    expect(textReads).toBeGreaterThan(0);
  });

  it("reuses finalized prefix rows without rescanning prefix items on tail appends", () => {
    let prefixReads = 0;
    const settledTool = tool("t1", 1);
    const kindDesc = { kind: "tool" as const };
    Object.defineProperty(settledTool, "kind", {
      enumerable: true,
      configurable: true,
      get() {
        prefixReads += 1;
        return kindDesc.kind;
      },
    });

    const items: TimelineItem[] = [user("u1", 1), settledTool, assistant("a1", 1)];
    const first = toRows(items, "/repo");
    expect(first.map((r) => r.kind)).toEqual(["item", "tools", "item"]);
    const readsAfterFirst = prefixReads;

    // Appending at the tail reuses the finalized prefix rows without touching settledTool again.
    items.push(user("u2", 2), tool("t2", 2, { status: "running" }));
    const second = toRows(items, "/repo");
    expect(second.slice(0, 3)).toEqual(first);
    expect(second[1]).toBe(first[1]); // exact Row object reference reused
    expect(prefixReads).toBe(readsAfterFirst);

    // Updating the running tail tool still does not rescan settledTool.
    (items[4] as ToolItem).status = "ok";
    const third = toRows(items, "/repo");
    expect(third[1]).toBe(first[1]);
    expect(prefixReads).toBe(readsAfterFirst);
  });

  it("invalidates the prefix cache when items are trimmed from the front or root changes", () => {
    const items: TimelineItem[] = [
      user("u1", 1),
      tool("t1", 1, { name: "Edit", input: { file_path: "/repo/a.ts" } }),
      assistant("a1", 1),
      user("u2", 2),
    ];
    const first = toRows(items, "/repo");
    expect(first[1]!.kind === "tools" && first[1]!.editedFiles).toEqual(["a.ts"]);

    // Changing root rebuilds relative paths.
    const otherRoot = toRows(items, "/other");
    expect(otherRoot[1]!.kind === "tools" && otherRoot[1]!.editedFiles).toEqual(["/repo/a.ts"]);

    // Trimming from the front (as reduce.ts does past MAX_ITEMS) invalidates cleanly.
    items.splice(0, 2);
    const trimmed = toRows(items, "/repo");
    expect(trimmed.map((r) => r.key)).toEqual(["a1", "u2"]);
  });
});
