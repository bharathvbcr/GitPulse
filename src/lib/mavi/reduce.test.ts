import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { applyAll, applyLine, continueInNewSession, emptyThread, MAX_ITEMS, openApprovals } from "./reduce";
import { toRows, summarize } from "./rows";
import { allTurnTotals, collectChanges, hunksFromInput, describeCode } from "./changes";
import type { ThreadState, ToolItem } from "./types";

/** Lines captured from Claude Code 2.1.330 (paths normalised to /repo). */
function fixture(name: string): string[] {
  const url = new URL(`./__fixtures__/${name}`, import.meta.url);
  return readFileSync(fileURLToPath(url), "utf8").split("\n").filter(Boolean);
}

function tools(state: ThreadState): ToolItem[] {
  return state.items.filter((i): i is ToolItem => i.kind === "tool");
}

describe("an allowed edit, then a background command (live stream)", () => {
  const state = applyAll(emptyThread(), fixture("allow-edit.jsonl"));

  it("keeps one item per content block, not one per assistant line", () => {
    const kinds = state.items.map((i) => i.kind);
    expect(kinds[0]).toBe("user");
    // Read, Edit, then the backgrounded Bash.
    expect(tools(state).map((t) => t.name)).toEqual(["Read", "Edit", "Bash"]);
    expect(state.items.filter((i) => i.kind === "user")).toHaveLength(2);
    expect(state.items.filter((i) => i.kind === "turn_end")).toHaveLength(2);
  });

  it("attaches the permission request to its tool and records the answer", () => {
    const edit = tools(state).find((t) => t.name === "Edit")!;
    expect(edit.approval).toMatchObject({ state: "allowed" });
    expect(edit.status).toBe("ok");
    expect(edit.patch?.[0]?.lines).toContain("+world");
    expect(openApprovals(state)).toHaveLength(0);
  });

  it("reads init, cost deltas and the turn summary", () => {
    expect(state.conversationId).toMatch(/^[0-9a-f-]{36}$/);
    expect(state.model).toBe("claude-opus-5-5");
    const ends = state.items.filter((i) => i.kind === "turn_end");
    expect(ends[0]).toMatchObject({ ok: true, subtype: "success" });
    expect(ends[0]!.kind === "turn_end" && ends[0]!.summary?.category).toBe("completed");
    const [first, second] = ends.map((e) => (e.kind === "turn_end" ? e.costUsd ?? 0 : 0));
    // Cumulative totals 0.2286 then 0.2577: the second turn cost the difference.
    expect(first).toBeCloseTo(0.2286, 3);
    expect(second).toBeCloseTo(0.2577 - 0.2286, 3);
  });

  it("does not leave a backgrounded command looking interrupted", () => {
    const bash = tools(state).find((t) => t.name === "Bash")!;
    expect(bash.background).toBe(true);
    expect(bash.status).toBe("ok");
  });

  it("finishes every streamed text block with the complete text", () => {
    const texts = state.items.filter((i) => i.kind === "assistant");
    expect(texts.every((t) => t.kind === "assistant" && !t.streaming && t.final)).toBe(true);
    expect(texts.some((t) => t.kind === "assistant" && t.text.startsWith("Done."))).toBe(true);
  });
});

describe("a denied write, then an interrupted turn", () => {
  const state = applyAll(emptyThread(), fixture("deny-interrupt.jsonl"));

  it("marks the denied call denied, not failed", () => {
    const write = tools(state).find((t) => t.name === "Write")!;
    expect(write.approval?.state).toBe("denied");
    expect(write.status).toBe("denied");
    expect(write.result).toBe("Not now, thanks.");
  });

  it("ends the interrupted turn as interrupted, with a notice and partial text kept", () => {
    const ends = state.items.filter((i) => i.kind === "turn_end");
    expect(ends.at(-1)).toMatchObject({ interrupted: true, ok: false, subtype: "error_during_execution" });
    expect(state.items.some((i) => i.kind === "notice" && i.text === "You stopped this turn.")).toBe(true);
    const poem = state.items.find((i) => i.kind === "assistant" && i.text.startsWith("1."));
    expect(poem).toBeTruthy();
  });

  it("lists the refused change, without counting it", () => {
    const changes = collectChanges(state, "/repo", { kind: "turn", turn: 1 });
    expect(changes).toHaveLength(1);
    expect(changes[0]).toMatchObject({ path: "b.txt", latestState: "denied", added: 0, attributed: true });
  });
});

describe("replay without deltas", () => {
  it("builds the same tools and text from finished lines only", () => {
    const lines = fixture("allow-edit.jsonl").filter((l) => !l.includes('"type": "stream_event"'));
    const replayed = applyAll(emptyThread(), lines);
    const live = applyAll(emptyThread(), fixture("allow-edit.jsonl"));
    expect(tools(replayed).map((t) => [t.name, t.status])).toEqual(tools(live).map((t) => [t.name, t.status]));
    const text = (s: ThreadState) => s.items.filter((i) => i.kind === "assistant").map((i) => (i.kind === "assistant" ? i.text : ""));
    expect(text(replayed)).toEqual(text(live));
  });

  it("skips lines at or below the last sequence number", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "hi", turn: 1 }), 5);
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "hi", turn: 1 }), 5);
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "again", turn: 2 }), 4);
    expect(state.items).toHaveLength(1);
  });

  it("voids open approval cards, clears streaming indicators, and renders notices on SSH reconnect", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "deploy", turn: 1 }), 1);
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "message_start", message: { id: "m1" } },
      }),
      2,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } },
      }),
      3,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Working..." } },
      }),
      4,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: { id: "m1", content: [{ type: "tool_use", id: "t1", name: "Bash", input: { command: "ls" } }] },
      }),
      5,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "control_request",
        request_id: "r1",
        request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "t1", input: { command: "ls" } },
      }),
      6,
    );
    expect(openApprovals(state)).toHaveLength(1);
    expect(state.items.some((i) => i.kind === "assistant" && i.streaming)).toBe(true);

    applyLine(state, JSON.stringify({ type: "mavi_reconnecting", attempt: 1, max: 3 }), 7);
    expect(openApprovals(state)).toHaveLength(0);
    const bash = tools(state).find((t) => t.id === "t1")!;
    expect(bash.approval?.state).toBe("void");
    expect(bash.status).toBe("interrupted");
    expect(state.items.some((i) => i.kind === "assistant" && i.streaming)).toBe(false);
    expect(state.activity).toBeNull();
    expect(
      state.items.some((i) => i.kind === "notice" && i.tone === "warn" && i.text.includes("reconnecting (attempt 1 of 3)")),
    ).toBe(true);

    applyLine(state, JSON.stringify({ type: "mavi_reconnected", attempt: 2 }), 8);
    expect(
      state.items.some((i) => i.kind === "notice" && i.tone === "info" && i.text.includes("SSH connection restored after 2 attempts")),
    ).toBe(true);
  });
});

describe("approvals and live changes", () => {
  function withOpenEdit(): ThreadState {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "rename", turn: 1 }));
    applyLine(state, JSON.stringify({
      type: "assistant",
      message: { id: "m1", content: [{ type: "tool_use", id: "t1", name: "Edit", input: { file_path: "/repo/src/a.ts", old_string: "const a = 1;\n", new_string: "const b = 1;\n" } }] },
    }));
    applyLine(state, JSON.stringify({
      type: "control_request",
      request_id: "r1",
      request: { subtype: "can_use_tool", tool_name: "Edit", tool_use_id: "t1", input: {}, description: "a.ts" },
    }));
    return state;
  }

  it("shows a proposed edit as its own approval row with a hunk built from the request", () => {
    const state = withOpenEdit();
    expect(openApprovals(state)).toHaveLength(1);
    const rows = toRows(state.items, "/repo");
    expect(rows.map((r) => r.kind)).toEqual(["item", "approval"]);
    const [change] = collectChanges(state, "/repo", { kind: "turn", turn: 1 });
    // Shown in full, but a proposal has changed nothing yet, so it counts no lines.
    expect(change).toMatchObject({ path: "src/a.ts", latestState: "proposed", added: 0, removed: 0 });
    expect(change!.edits[0]!.hunks.length).toBeGreaterThan(0);
    expect(change!.edits[0]!.fromInput).toBe(true);
    expect(allTurnTotals(state, "/repo").get(1)).toBeUndefined();
  });

  it("shows a subagent's open request in the main flow, never under a hidden row", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "go", turn: 1 }));
    applyLine(state, JSON.stringify({
      type: "assistant",
      parent_tool_use_id: "task1",
      message: { id: "m2", content: [{ type: "tool_use", id: "sub1", name: "Bash", input: { command: "ls" } }] },
    }));
    applyLine(state, JSON.stringify({
      type: "control_request",
      request_id: "r9",
      request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "sub1", input: { command: "ls" } },
    }));
    const rows = toRows(state.items, "/repo");
    expect(rows.filter((r) => r.kind === "approval")).toHaveLength(1);
  });

  it("voids a request once its tool has a result, or the agent cancels it", () => {
    const state = withOpenEdit();
    applyLine(state, JSON.stringify({
      type: "user",
      message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "done" }] },
    }));
    expect(openApprovals(state)).toHaveLength(0);
    const cancelled = withOpenEdit();
    applyLine(cancelled, JSON.stringify({ type: "control_cancel_request", request_id: "r1" }));
    expect(openApprovals(cancelled)).toHaveLength(0);
  });

  it("marks a request whose input the host withheld, without inventing one", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "go", turn: 1 }));
    applyLine(state, JSON.stringify({
      type: "control_request",
      request_id: "r2",
      request: { subtype: "can_use_tool", tool_name: "Write", tool_use_id: "w1", input: { mavi_input_hidden: "too_large", bytes: 900000 } },
    }));
    const [open] = openApprovals(state);
    expect(open!.approval).toMatchObject({ requestId: "r2", hiddenBytes: 900000 });
    expect(open!.input).toEqual({});
  });

  it("voids open approvals on interrupt and on exit", () => {
    const state = withOpenEdit();
    applyLine(state, JSON.stringify({ type: "mavi_interrupt", request_id: "i1" }));
    expect(openApprovals(state)).toHaveLength(0);
    const exited = withOpenEdit();
    applyLine(exited, JSON.stringify({ type: "mavi_exit", exit: "exited with code 1", ok: false, stderr: ["boom"] }));
    expect(openApprovals(exited)).toHaveLength(0);
    expect(exited.ended).toBe("exited with code 1");
    expect(exited.items.at(-1)).toMatchObject({ kind: "notice", tone: "error" });
  });

  it("lists paths the edit tools never named as other changes", () => {
    const state = withOpenEdit();
    applyLine(state, JSON.stringify({ type: "mavi_answered", request_id: "r1", decision: "allow" }));
    applyLine(state, JSON.stringify({
      type: "user",
      message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "ok" }] },
      tool_use_result: { structuredPatch: [{ oldStart: 3, oldLines: 1, newStart: 3, newLines: 1, lines: ["-const a = 1;", "+const b = 1;"] }] },
    }));
    applyLine(state, JSON.stringify({
      type: "mavi_turn_files",
      turn: 1,
      available: true,
      moved: [{ path: "src/a.ts", code: " M" }, { path: "package-lock.json", code: " M" }],
    }));
    const changes = collectChanges(state, "/repo", { kind: "turn", turn: 1 });
    expect(changes.map((c) => [c.path, c.attributed, c.latestState])).toEqual([
      ["src/a.ts", true, "applied"],
      ["package-lock.json", false, "moved"],
    ]);
    expect(changes[0]!.edits[0]!.fromInput).toBe(false);
    expect(changes[0]!.edits[0]!.hunks[0]!.newStart).toBe(3);
    expect(allTurnTotals(state, "/repo").get(1)).toEqual({ files: 2, added: 1, removed: 1 });
  });
});

describe("rows", () => {
  it("summarizes a run of calls by verb and keeps failures and edited files visible", () => {
    const state = emptyThread();
    const call = (id: string, name: string, input: Record<string, unknown>, ok = true) => {
      applyLine(state, JSON.stringify({ type: "assistant", message: { id: `m${id}`, content: [{ type: "tool_use", id, name, input }] } }));
      applyLine(state, JSON.stringify({ type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: ok ? "ok" : "boom", is_error: !ok }] } }));
    };
    call("a", "Read", { file_path: "/repo/a.ts" });
    call("b", "Read", { file_path: "/repo/b.ts" });
    call("c", "Edit", { file_path: "/repo/a.ts", old_string: "x", new_string: "y" });
    call("d", "Bash", { command: "npm test" }, false);
    const rows = toRows(state.items, "/repo");
    expect(rows).toHaveLength(1);
    const group = rows[0]!;
    expect(group.kind).toBe("tools");
    if (group.kind !== "tools") return;
    expect(group.summary).toBe("Read 2 files · Edited 1 file · Ran 1 command");
    expect(group.failed).toBe(1);
    expect(group.editedFiles).toEqual(["a.ts"]);
  });

  it("names unknown tools without their MCP prefix", () => {
    const tool = { name: "mcp__github__create_issue", input: {} } as unknown as ToolItem;
    expect(summarize([tool])).toBe("Used create_issue");
  });

  it("groups nested subagent calls under their parent and aggregates descendant failures and edits", () => {
    const state = emptyThread();
    const call = (id: string, name: string, input: Record<string, unknown>, parent: string | null = null, ok = true) => {
      applyLine(
        state,
        JSON.stringify({
          type: "assistant",
          ...(parent ? { parent_tool_use_id: parent } : {}),
          message: { id: `m${id}`, content: [{ type: "tool_use", id, name, input }] },
        }),
      );
      applyLine(
        state,
        JSON.stringify({
          type: "user",
          ...(parent ? { parent_tool_use_id: parent } : {}),
          message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: ok ? "ok" : "boom", is_error: !ok }] },
        }),
      );
    };
    call("task1", "Task", { description: "Fix tests" });
    call("sub1", "Read", { file_path: "/repo/src/a.ts" }, "task1");
    call("sub2", "Edit", { file_path: "/repo/src/b.ts", old_string: "x", new_string: "y" }, "task1");
    call("sub3", "Bash", { command: "npm test" }, "task1", false);

    const rows = toRows(state.items, "/repo");
    expect(rows).toHaveLength(1);
    const group = rows[0]!;
    expect(group.kind).toBe("tools");
    if (group.kind !== "tools") return;
    expect(group.tools.map((t) => t.id)).toEqual(["task1"]);
    expect(group.childrenByParent["task1"]?.map((t) => t.id)).toEqual(["sub1", "sub2", "sub3"]);
    expect(group.summary).toBe("Ran 1 subagent");
    expect(group.failed).toBe(1);
    expect(group.editedFiles).toEqual(["src/b.ts"]);
  });

  it("supports multi-level nested subagents and aggregates across all levels", () => {
    const state = emptyThread();
    const call = (id: string, name: string, input: Record<string, unknown>, parent: string | null = null, ok = true) => {
      applyLine(
        state,
        JSON.stringify({
          type: "assistant",
          ...(parent ? { parent_tool_use_id: parent } : {}),
          message: { id: `m${id}`, content: [{ type: "tool_use", id, name, input }] },
        }),
      );
      applyLine(
        state,
        JSON.stringify({
          type: "user",
          ...(parent ? { parent_tool_use_id: parent } : {}),
          message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: ok ? "ok" : "err", is_error: !ok }] },
        }),
      );
    };
    call("task1", "Task", { description: "Outer" });
    call("agent1", "Agent", { description: "Inner" }, "task1");
    call("leaf1", "Edit", { file_path: "/repo/src/deep.ts", old_string: "1", new_string: "2" }, "agent1");
    call("leaf2", "Bash", { command: "false" }, "agent1", false);

    const rows = toRows(state.items, "/repo");
    expect(rows).toHaveLength(1);
    const group = rows[0]!;
    expect(group.kind).toBe("tools");
    if (group.kind !== "tools") return;
    expect(group.tools.map((t) => t.id)).toEqual(["task1"]);
    expect(group.childrenByParent["task1"]?.map((t) => t.id)).toEqual(["agent1"]);
    expect(group.childrenByParent["agent1"]?.map((t) => t.id)).toEqual(["leaf1", "leaf2"]);
    expect(group.failed).toBe(1);
    expect(group.editedFiles).toEqual(["src/deep.ts"]);
  });

  it("keeps open subagent approvals in the main flow and nests them once answered", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "go", turn: 1 }));
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: { id: "m1", content: [{ type: "tool_use", id: "task1", name: "Task", input: { description: "Run check" } }] },
      }),
    );
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        parent_tool_use_id: "task1",
        message: { id: "m2", content: [{ type: "tool_use", id: "sub1", name: "Bash", input: { command: "rm -rf /tmp/x" } }] },
      }),
    );
    applyLine(
      state,
      JSON.stringify({
        type: "control_request",
        request_id: "req-sub",
        request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "sub1", input: { command: "rm -rf /tmp/x" } },
      }),
    );

    const openRows = toRows(state.items, "/repo");
    expect(openRows.map((r) => r.kind)).toEqual(["item", "tools", "approval"]);
    const openGroup = openRows[1]!;
    if (openGroup.kind === "tools") {
      expect(openGroup.childrenByParent["task1"]).toBeUndefined();
    }

    applyLine(state, JSON.stringify({ type: "mavi_answered", request_id: "req-sub", decision: "allow" }));
    const afterRows = toRows(state.items, "/repo");
    expect(afterRows.map((r) => r.kind)).toEqual(["item", "tools"]);
    const afterGroup = afterRows[1]!;
    if (afterGroup.kind === "tools") {
      expect(afterGroup.tools.map((t) => t.id)).toEqual(["task1"]);
      expect(afterGroup.childrenByParent["task1"]?.map((t) => t.id)).toEqual(["sub1"]);
    }
  });

  it("falls back to placing orphaned child calls in the active tool group after truncation", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        parent_tool_use_id: "truncated-parent",
        message: { id: "m1", content: [{ type: "tool_use", id: "orphan1", name: "Agent", input: { description: "Surviving subagent" } }] },
      }),
    );
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        parent_tool_use_id: "orphan1",
        message: { id: "m2", content: [{ type: "tool_use", id: "grand1", name: "Read", input: { file_path: "/repo/a.ts" } }] },
      }),
    );

    const rows = toRows(state.items, "/repo");
    expect(rows).toHaveLength(1);
    const group = rows[0]!;
    expect(group.kind).toBe("tools");
    if (group.kind !== "tools") return;
    expect(group.tools.map((t) => t.id)).toEqual(["orphan1"]);
    expect(group.childrenByParent["orphan1"]?.map((t) => t.id)).toEqual(["grand1"]);
  });
});

describe("changes helpers", () => {
  it("builds hunks for writes and multi-edits from input", () => {
    expect(hunksFromInput({ name: "Write", input: { content: "a\nb\n" } })[0]!.lines).toEqual(["+a", "+b"]);
    const multi = hunksFromInput({ name: "MultiEdit", input: { edits: [{ old_string: "a", new_string: "b" }, { old_string: "c", new_string: "d" }] } });
    expect(multi).toHaveLength(2);
    expect(hunksFromInput({ name: "Read", input: {} })).toEqual([]);
    const kept = hunksFromInput({ name: "Edit", input: { old_string: "a\nb\nz\n", new_string: "a\nB\nC\nz\n" } });
    expect(kept[0]!.lines).toEqual([" a", "-b", "+B", "+C", " z"]);
  });

  it("describes porcelain codes in words", () => {
    expect(describeCode("??")).toBe("New");
    expect(describeCode("  ")).toBe("Back to HEAD");
    expect(describeCode(" D")).toBe("Deleted");
    expect(describeCode(" M")).toBe("Modified");
  });
});

describe("parsePatch", () => {
  it("reads hunk headers and lines, and notices binary files", async () => {
    const { parsePatch } = await import("./changes");
    const patch = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,2 +1,3 @@\n a\n-b\n+c\n+d\n\\ No newline at end of file\n@@ -10 +11 @@\n-x\n+y\n";
    const parsed = parsePatch(patch);
    expect(parsed.hunks).toHaveLength(2);
    expect(parsed.hunks[0]).toMatchObject({ oldStart: 1, oldLines: 2, newStart: 1, newLines: 3, lines: [" a", "-b", "+c", "+d"] });
    expect(parsed.hunks[1]).toMatchObject({ oldStart: 10, oldLines: 1, newStart: 11, newLines: 1 });
    expect(parsePatch("Binary files a and b differ").binary).toBe(true);
  });
});

describe("thread status from the host alone", () => {
  it("says Failed for an unseen thread whose last turn failed, without a timeline", async () => {
    const { threadStatus } = await import("./threads");
    const summary = { phase: "idle" as const, last_activity_ms: 10, background_tasks: 0, exit_ok: false, last_turn: "failed" };
    expect(threadStatus({ seenAt: 0 }, summary, null, false)).toBe("failed");
    expect(threadStatus({ seenAt: 20 }, summary, null, false)).toBe("idle");
    expect(threadStatus({ seenAt: 0 }, { ...summary, last_turn: "interrupted" }, null, false)).toBe("done");
  });
});

describe("an edit the agent never got to apply", () => {
  it("reads Not applied, not Failed, and does not count", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "x", turn: 1 }));
    applyLine(state, JSON.stringify({ type: "assistant", message: { id: "m", content: [{ type: "tool_use", id: "t", name: "Edit", input: { file_path: "/repo/a.ts", old_string: "a", new_string: "b" } }] } }));
    applyLine(state, JSON.stringify({ type: "control_request", request_id: "r", request: { subtype: "can_use_tool", tool_use_id: "t", input: {} } }));
    applyLine(state, JSON.stringify({ type: "mavi_exit", exit: "stopped by signal 15", ok: true, stderr: [] }));
    const [change] = collectChanges(state, "/repo", { kind: "turn", turn: 1 });
    expect(change).toMatchObject({ latestState: "not_applied", added: 0, removed: 0 });
  });
});

describe("history from a real transcript", () => {
  const state = applyAll(emptyThread(), fixture("history-allow-edit.jsonl"));

  it("renders earlier turns as a live run would, between two markers", () => {
    expect(state.items[0]).toMatchObject({ kind: "notice", text: expect.stringContaining("3 turns from Claude Code's transcript") });
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", text: "Continues in Mavi from here." });
    expect(state.items.filter((i) => i.kind === "user").map((i) => (i.kind === "user" ? i.text : ""))).toEqual([
      "Use the Edit tool to append a line 'world' to a.txt, then reply done.",
      "Now run `sleep 30` with Bash.",
    ]);
    expect(state.items.some((i) => i.kind === "notice" && i.text.startsWith("A background task reported back"))).toBe(true);
    expect(state.turn).toBe(3);
  });

  it("keeps the edit's exact hunks, so the Changes column covers earlier turns", () => {
    const edit = tools(state).find((t) => t.name === "Edit")!;
    expect(edit.status).toBe("ok");
    expect(edit.patch?.[0]?.lines).toContain("+world");
    const [change] = collectChanges(state, "/repo", { kind: "thread" });
    expect(change).toMatchObject({ path: "a.txt", latestState: "applied", added: 1 });
  });

  it("marks history turn ends, which know no duration or cost", () => {
    const ends = state.items.filter((i) => i.kind === "turn_end");
    expect(ends).toHaveLength(3);
    expect(ends.every((e) => e.kind === "turn_end" && e.history && e.costUsd === null && e.durationMs === null)).toBe(true);
  });

  it("continues turn numbering after the history", () => {
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "next", turn: 4 }));
    expect(state.items.at(-1)).toMatchObject({ kind: "user", turn: 4 });
  });
});

describe("ids and restarts", () => {
  it("never repeats an item id once old items are dropped", () => {
    const state = emptyThread();
    for (let i = 0; i < MAX_ITEMS + 50; i++) applyLine(state, JSON.stringify({ type: "mavi_redacted" }));
    const ids = state.items.map((item) => item.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(state.items.length).toBeLessThanOrEqual(MAX_ITEMS);
  });

  it("numbers a new session's turns after the ones already shown", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "one", turn: 1 }), 1);
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "two", turn: 2 }), 2);
    continueInNewSession(state);
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "three", turn: 1 }), 1);
    expect(state.items.filter((i) => i.kind === "user").map((i) => i.turn)).toEqual([1, 2, 3]);
  });

  it("accumulates cumulative spend across continueInNewSession restarts", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "one", turn: 1 }), 1);
    applyLine(state, JSON.stringify({ type: "result", subtype: "success", total_cost_usd: 0.12 }), 2);
    expect(state.costUsd).toBeCloseTo(0.12, 6);

    continueInNewSession(state);
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "two", turn: 1 }), 1);
    applyLine(state, JSON.stringify({ type: "result", subtype: "success", total_cost_usd: 0.05 }), 2);
    expect(state.costUsd).toBeCloseTo(0.17, 6);
    const ends = state.items.filter((i) => i.kind === "turn_end");
    expect(ends[1]?.kind === "turn_end" ? ends[1].costUsd : null).toBeCloseTo(0.05, 6);

    applyLine(state, JSON.stringify({ type: "mavi_user", text: "three", turn: 2 }), 3);
    applyLine(state, JSON.stringify({ type: "result", subtype: "success", total_cost_usd: 0.2 }), 4);
    expect(state.costUsd).toBeCloseTo(0.32, 6);
    const endsAfter = state.items.filter((i) => i.kind === "turn_end");
    expect(endsAfter[2]?.kind === "turn_end" ? endsAfter[2].costUsd : null).toBeCloseTo(0.15, 6);
  });

  it("restores cost from mavi_history_end and avoids double-counting cumulative CLI results", () => {
    // Case 1: resumed CLI resets total_cost_usd per process
    const resetCli = emptyThread();
    applyLine(resetCli, JSON.stringify({ type: "mavi_history_end", turns: 2, cost_usd: 0.2 }), 1);
    expect(resetCli.costUsd).toBeCloseTo(0.2, 6);
    applyLine(resetCli, JSON.stringify({ type: "mavi_user", text: "next", turn: 3 }), 2);
    applyLine(resetCli, JSON.stringify({ type: "result", subtype: "success", total_cost_usd: 0.05 }), 3);
    expect(resetCli.costUsd).toBeCloseTo(0.25, 6);

    // Case 2: resumed CLI already includes prior transcript cost in total_cost_usd
    const cumulativeCli = emptyThread();
    applyLine(cumulativeCli, JSON.stringify({ type: "mavi_history_end", turns: 2, cost_usd: 0.2 }), 1);
    applyLine(cumulativeCli, JSON.stringify({ type: "mavi_user", text: "next", turn: 3 }), 2);
    applyLine(cumulativeCli, JSON.stringify({ type: "result", subtype: "success", total_cost_usd: 0.25 }), 3);
    expect(cumulativeCli.costUsd).toBeCloseTo(0.25, 6);
    const end = cumulativeCli.items.find((i) => i.kind === "turn_end");
    expect(end?.kind === "turn_end" ? end.costUsd : null).toBeCloseTo(0.05, 6);
  });
});

describe("subagents and groups", () => {
  it("keeps a subagent's prose out of the main flow and its stream apart", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "go", turn: 1 }));
    const ev = (event: unknown, parent: string | null = null) =>
      applyLine(state, JSON.stringify({ type: "stream_event", parent_tool_use_id: parent, event }));
    ev({ type: "message_start", message: { id: "main" } });
    ev({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } });
    ev({ type: "message_start", message: { id: "sub" } }, "task1");
    ev({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }, "task1");
    ev({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "sub words" } }, "task1");
    ev({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "Main words" } });
    applyLine(state, JSON.stringify({ type: "assistant", parent_tool_use_id: "task1", message: { id: "sub", content: [{ type: "text", text: "sub words" }] } }));
    const prose = state.items.filter((i) => i.kind === "assistant").map((i) => (i.kind === "assistant" ? i.text : ""));
    expect(prose).toEqual(["Main words"]);
  });

  it("keeps a tool group's key when an answered request joins it", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "go", turn: 1 }));
    applyLine(state, JSON.stringify({ type: "assistant", message: { id: "m", content: [{ type: "tool_use", id: "x", name: "Bash", input: { command: "ls" } }, { type: "tool_use", id: "y", name: "Read", input: { file_path: "/repo/a" } }] } }));
    applyLine(state, JSON.stringify({ type: "control_request", request_id: "r", request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "x", input: { command: "ls" } } }));
    const before = toRows(state.items, "/repo").find((r) => r.kind === "tools")!.key;
    applyLine(state, JSON.stringify({ type: "mavi_answered", request_id: "r", decision: "allow" }));
    const after = toRows(state.items, "/repo").filter((r) => r.kind === "tools");
    expect(after).toHaveLength(1);
    expect(after[0]!.key).toBe(before);
  });
});

describe("mavi_user attachments", () => {
  it("parses and sanitizes attachments on mavi_user lines and omits them when empty", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "plain", turn: 1 }));
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_user",
        text: "with files",
        turn: 2,
        attachments: [
          {
            path: "/repo/shot.png",
            name: "shot.png",
            kind: "image",
            mimeType: "image/png",
            sizeBytes: 1024,
            previewDataUrl: "data:image/png;base64,SHOULD_BE_STRIPPED",
            dataBase64: "SHOULD_BE_STRIPPED",
            warning: "Oversized",
          },
          {
            path: "",
            name: "notes.md",
            kind: "unknown",
            mimeType: "",
            sizeBytes: -5,
          },
          { path: "/repo/ignored" },
          "not-an-object",
        ],
      }),
    );

    const users = state.items.filter((i) => i.kind === "user");
    expect(users).toHaveLength(2);
    expect("attachments" in users[0]!).toBe(false);
    expect(users[1]!.attachments).toEqual([
      {
        path: "/repo/shot.png",
        name: "shot.png",
        kind: "image",
        mimeType: "image/png",
        sizeBytes: 1024,
        warning: "Oversized",
      },
      {
        path: null,
        name: "notes.md",
        kind: "file",
        mimeType: null,
        sizeBytes: null,
      },
    ]);
  });

  it("parses element_context attachments on mavi_user while keeping legacy attachments backwards compatible", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_user",
        turn: 1,
        text: "Fix button",
        attachments: [
          {
            path: null,
            name: "button#deploy",
            kind: "element_context",
            mimeType: "application/vnd.gitpulse.element-context+json",
            sizeBytes: null,
            elementContext: {
              url: "http://localhost:5173/dashboard",
              picks: [
                {
                  url: "http://localhost:5173/dashboard",
                  selector: "button#deploy",
                  tag: "button",
                  text: "Deploy",
                  width: 100,
                  height: 32,
                },
              ],
              note: "Center text",
            },
          },
        ],
      }),
    );

    const user = state.items[0];
    expect(user?.kind).toBe("user");
    if (user?.kind !== "user") return;
    expect(user.attachments).toHaveLength(1);
    expect(user.attachments?.[0]).toMatchObject({
      kind: "element_context",
      name: "button#deploy",
      elementContext: {
        url: "http://localhost:5173/dashboard",
        picks: [
          {
            url: "http://localhost:5173/dashboard",
            selector: "button#deploy",
            tag: "button",
            text: "Deploy",
            width: 100,
            height: 32,
          },
        ],
        note: "Center text",
      },
    });
  });
});

describe("mavi_mode", () => {
  it("updates permissionMode and appends an info notice with the mode label", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_mode", mode: "edit", at: 1000 }));
    expect(state.permissionMode).toBe("edit");
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "Permission mode changed to Edit files.",
    });

    applyLine(state, JSON.stringify({ type: "mavi_mode", mode: "bypass", at: 2000 }));
    expect(state.permissionMode).toBe("bypass");
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "Permission mode changed to Bypass.",
    });

    applyLine(state, JSON.stringify({ type: "mavi_mode", mode: "custom_mode", at: 3000 }));
    expect(state.permissionMode).toBe("custom_mode");
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "Permission mode changed to custom_mode.",
    });

    const countBefore = state.items.length;
    applyLine(state, JSON.stringify({ type: "mavi_mode", at: 4000 }));
    expect(state.items).toHaveLength(countBefore);
  });

  it("updates active streaming blocks via the Scratch active-item cache without backward scans", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "go", turn: 1 }));
    applyLine(state, JSON.stringify({ type: "stream_event", event: { type: "message_start", message: { id: "msg1" } } }));
    applyLine(state, JSON.stringify({ type: "stream_event", event: { type: "content_block_start", index: 0, content_block: { type: "thinking" } } }));
    applyLine(state, JSON.stringify({ type: "stream_event", event: { type: "content_block_start", index: 1, content_block: { type: "text", text: "" } } }));
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_start", index: 2, content_block: { type: "tool_use", id: "tu1", name: "Read" } },
      }),
    );

    // Push a sentinel item after the active blocks; a backward scan would read its `kind`.
    let sentinelKindReads = 0;
    const sentinel = { kind: "notice" as const, id: "sentinel", turn: 1, tone: "info" as const, text: "marker" };
    Object.defineProperty(sentinel, "kind", {
      enumerable: true,
      configurable: true,
      get() {
        sentinelKindReads += 1;
        return "notice";
      },
    });
    state.items.push(sentinel);

    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "pondering" } },
      }),
    );
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", index: 1, delta: { type: "text_delta", text: "hello" } },
      }),
    );
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", index: 2, delta: { type: "input_json_delta", partial_json: '{"file_path":"a.ts"}' } },
      }),
    );

    expect(sentinelKindReads).toBe(0);
    expect(state.items.find((i) => i.id === "msg1:0")).toMatchObject({ kind: "thinking", text: "pondering" });
    expect(state.items.find((i) => i.id === "msg1:1")).toMatchObject({ kind: "assistant", text: "hello" });
    expect(state.items.find((i) => i.id === "tu1")).toMatchObject({ kind: "tool", partialInput: '{"file_path":"a.ts"}' });
  });
});

describe("rate_limit_event and recovery lifecycle", () => {
  it("populates structured rateLimit state and info notice, ignoring allowed status", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({ type: "rate_limit_event", rate_limit_info: { status: "allowed", resetsAt: 1_900_000_000 } }),
      1,
      1000,
    );
    expect(state.rateLimit).toBeNull();
    expect(state.items).toHaveLength(0);

    applyLine(
      state,
      JSON.stringify({
        type: "rate_limit_event",
        backend: "codex",
        rate_limit_info: { status: "rejected", resetsAt: 1_900_000_000, retry_after_seconds: 120, message: "Usage limit reached" },
      }),
      2,
      2000,
    );
    expect(state.rateLimit).toEqual({
      status: "rejected",
      resetAtMs: 1_900_000_000_000,
      retryAfterMs: 120_000,
      message: "Usage limit reached",
      backend: "codex",
      observedAtMs: 2000,
    });
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "Codex reached its usage limit. Auto-resume is scheduled.",
    });

    applyLine(state, JSON.stringify({ type: "mavi_rate_limit_resumed", manual: false }), 3, 3000);
    expect(state.rateLimit).toBeNull();
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "Usage limit cleared. Auto-resuming session.",
    });
  });

  it("clears rateLimit on cancel and emits error notice on exhaustion", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "rate_limit_event", rate_limit_info: { status: "rejected" } }), 1, 1000);
    expect(state.rateLimit).not.toBeNull();
    applyLine(state, JSON.stringify({ type: "mavi_rate_limit_cancelled" }), 2, 2000);
    expect(state.rateLimit).toBeNull();
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", tone: "info" });

    applyLine(state, JSON.stringify({ type: "rate_limit_event", rate_limit_info: { status: "rejected" } }), 3, 3000);
    applyLine(
      state,
      JSON.stringify({ type: "mavi_rate_limit_exhausted", attempts: 3, max_attempts: 3, message: "Limit still active." }),
      4,
      4000,
    );
    expect(state.rateLimit).toBeNull();
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "error",
      text: "Auto-resume stopped after 3 of 3 automatic retries. Limit still active.",
    });
  });
});

describe("Codex and ACP bare streaming deltas", () => {
  it("auto-opens implicit thinking and assistant blocks on bare deltas and finalizes them on result", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "explain", turn: 1 }));
    // Bare thinking_delta without message_start, content_block_start, or event.index
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", delta: { type: "thinking_delta", thinking: "Step 1. " } },
      }),
    );
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", delta: { type: "thinking_delta", thinking: "Step 2." } },
      }),
    );
    // Transition to bare text_delta at default index 0
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", delta: { type: "text_delta", text: "Hello " } },
      }),
    );
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", delta: { type: "text_delta", text: "world!" } },
      }),
    );

    const thinking = state.items.filter((i) => i.kind === "thinking");
    const assistants = state.items.filter((i) => i.kind === "assistant");
    expect(thinking).toHaveLength(1);
    expect(thinking[0]).toMatchObject({ text: "Step 1. Step 2.", streaming: false, final: false });
    expect(assistants).toHaveLength(1);
    expect(assistants[0]).toMatchObject({ text: "Hello world!", streaming: true, final: false });

    // ACP ends turn with result (without a separate assistant message)
    applyLine(state, JSON.stringify({ type: "result", subtype: "success", is_error: false }));
    expect(thinking[0]).toMatchObject({ text: "Step 1. Step 2.", streaming: false, final: true });
    expect(assistants[0]).toMatchObject({ text: "Hello world!", streaming: false, final: true });

    // Next turn bare deltas open a fresh assistant item instead of appending to turn 1
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "next", turn: 2 }));
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", delta: { type: "text_delta", text: "Turn two." } },
      }),
    );
    const allAssistants = state.items.filter((i) => i.kind === "assistant");
    expect(allAssistants).toHaveLength(2);
    expect(allAssistants[1]).toMatchObject({ turn: 2, text: "Turn two.", streaming: true, final: false });
  });

  it("finalizes an implicit streaming block in-place when Codex emits assistant without message.id", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "hi", turn: 1 }));
    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: { type: "content_block_delta", delta: { type: "text_delta", text: "Hi there" } },
      }),
    );
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: { role: "assistant", content: [{ type: "text", text: "Hi there!" }] },
      }),
    );
    const assistants = state.items.filter((i) => i.kind === "assistant");
    expect(assistants).toHaveLength(1);
    expect(assistants[0]).toMatchObject({ text: "Hi there!", streaming: false, final: true });
  });
});

describe("mavi_codex_diff synthetic lines", () => {
  it("parses unified diff hunks onto the matching Edit tool and marks it ok before result", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "fix it", turn: 1 }));
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: {
          role: "assistant",
          content: [
            {
              type: "tool_use",
              id: "fc_1",
              name: "Edit",
              input: { file_path: "/repo/src/app.ts", files: ["/repo/src/app.ts"] },
            },
          ],
        },
      }),
    );
    const diff = [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -10,2 +10,3 @@ export function run() {",
      " const a = 1;",
      "-const b = 2;",
      "+const b = 3;",
      "+const c = 4;",
    ].join("\n");
    applyLine(
      state,
      JSON.stringify({ type: "mavi_codex_diff", files: ["/repo/src/app.ts"], diff }),
    );
    applyLine(state, JSON.stringify({ type: "result", subtype: "success", is_error: false }));

    const edit = tools(state).find((t) => t.id === "fc_1")!;
    expect(edit.status).toBe("ok");
    expect(edit.patch).toEqual([
      {
        oldStart: 10,
        oldLines: 2,
        newStart: 10,
        newLines: 3,
        lines: [" const a = 1;", "-const b = 2;", "+const b = 3;", "+const c = 4;"],
      },
    ]);

    const changes = collectChanges(state, "/repo", { kind: "turn", turn: 1 });
    expect(changes).toHaveLength(1);
    expect(changes[0]).toMatchObject({
      path: "src/app.ts",
      attributed: true,
      latestState: "applied",
      added: 2,
      removed: 1,
    });
    expect(changes[0]!.edits[0]!.fromInput).toBe(false);
    expect(allTurnTotals(state, "/repo").get(1)).toEqual({ files: 1, added: 2, removed: 1 });
  });
});

describe("context telemetry and per-turn tokens", () => {
  it("tracks autocompact_state, stream/assistant usage, result modelUsage + turn tokens, rate_limit_event, and codex usage", () => {
    const state = emptyThread();

    applyLine(
      state,
      JSON.stringify({
        type: "autocompact_state",
        value: {
          effective_window: 200_000,
          threshold: 160_000,
          enabled: true,
        },
      }),
    );
    expect(state.contextTelemetry).toEqual({
      context_window: 200_000,
      autocompact_threshold: 160_000,
      autocompact_enabled: true,
    });

    applyLine(
      state,
      JSON.stringify({
        type: "stream_event",
        event: {
          type: "message_start",
          message: {
            usage: { input_tokens: 50_000, cache_read_input_tokens: 5_000, output_tokens: 200 },
          },
        },
      }),
    );
    expect(state.contextTelemetry?.used_tokens).toBe(55_000);

    applyLine(
      state,
      JSON.stringify({
        type: "result",
        subtype: "success",
        duration_ms: 1200,
        total_cost_usd: 0.15,
        usage: { input_tokens: 55_000, output_tokens: 1_400 },
        modelUsage: {
          "claude-sonnet": { contextWindow: 200_000, inputTokens: 60_000, outputTokens: 1_400 },
        },
      }),
    );
    expect(state.contextTelemetry?.context_window).toBe(200_000);
    expect(state.contextTelemetry?.used_tokens).toBe(55_000);
    const turnEnd = state.items.find((item) => item.kind === "turn_end");
    expect(turnEnd).toMatchObject({
      kind: "turn_end",
      inputTokens: 55_000,
      outputTokens: 1_400,
    });

    // Rate limit warning adds one notice without duplicating on repeat.
    const rateLimitLine = JSON.stringify({
      type: "rate_limit_event",
      rate_limit_info: { status: "allowed_warning", resetsAt: 1_750_000_000 },
    });
    applyLine(state, rateLimitLine);
    const noticesAfterFirst = state.items.filter((item) => item.kind === "notice").length;
    applyLine(state, rateLimitLine);
    expect(state.items.filter((item) => item.kind === "notice")).toHaveLength(noticesAfterFirst);
    expect(state.contextTelemetry?.rate_limit_status).toBe("allowed_warning");
    expect(state.contextTelemetry?.rate_limit_resets_at).toBe(1_750_000_000);

    // Codex usage updates used_tokens and context_window.
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_codex_usage",
        cost_usd: 0.42,
        token_usage: {
          modelContextWindow: 256_000,
          last: { totalTokens: 136_000, inputTokens: 120_000, cachedInputTokens: 8_000, outputTokens: 8_000 },
        },
      }),
    );
    expect(state.contextTelemetry?.used_tokens).toBe(128_000);
    expect(state.contextTelemetry?.context_window).toBe(256_000);
  });
});

describe("control_request permission_suggestions", () => {
  it("extracts read-only setMode hints from real fixtures and ignores non-setMode or malformed entries", () => {
    const allowed = applyAll(emptyThread(), fixture("allow-edit.jsonl"));
    const edit = tools(allowed).find((t) => t.name === "Edit")!;
    expect(edit.approval?.suggestedModes).toEqual(["edit"]);

    const denied = applyAll(emptyThread(), fixture("deny-interrupt.jsonl"));
    const write = tools(denied).find((t) => t.name === "Write")!;
    expect(write.approval?.suggestedModes).toEqual(["edit"]);

    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "control_request",
        request_id: "r-mix",
        request: {
          subtype: "can_use_tool",
          tool_name: "Edit",
          tool_use_id: "t-mix",
          input: { file_path: "/repo/a.ts" },
          permission_suggestions: [
            { type: "addRules", rules: [] },
            { type: "setMode", mode: "acceptEdits", destination: "session" },
            { type: "setMode", mode: "edit", destination: "session" },
            { type: "setMode", mode: "unknownMode" },
            { type: "setMode", mode: 42 },
            null,
          ],
        },
      }),
    );
    const [open] = openApprovals(state);
    expect(open!.approval?.suggestedModes).toEqual(["edit"]);
  });

  it("omits suggestedModes when no valid setMode suggestion is present", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "control_request",
        request_id: "r-none",
        request: {
          subtype: "can_use_tool",
          tool_name: "WebFetch",
          tool_use_id: "t-none",
          input: { url: "https://example.com" },
          permission_suggestions: [{ type: "addRules", behavior: "allow" }],
        },
      }),
    );
    const [open] = openApprovals(state);
    expect(open!.approval?.suggestedModes).toBeUndefined();
  });
});

describe("system/status", () => {
  it("maps system/status requesting, compacting, and null into state.activity", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "system", subtype: "status", status: "requesting" }));
    expect(state.activity).toBe("Requesting…");

    applyLine(state, JSON.stringify({ type: "system", subtype: "status", status: "compacting" }));
    expect(state.activity).toBe("Compacting context…");

    // Unknown status leaves existing activity intact.
    applyLine(state, JSON.stringify({ type: "system", subtype: "status", status: "custom_phase" }));
    expect(state.activity).toBe("Compacting context…");

    applyLine(state, JSON.stringify({ type: "system", subtype: "status", status: null }));
    expect(state.activity).toBeNull();
  });
});

describe("system/status and rate_limit_event wait phases", () => {
  const T0 = 1_795_890_000_000;

  it("tracks compacting status and clears on compact_boundary or status null", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "go", turn: 1, at: T0 }), 1, T0);
    expect(state.turnStartedAt).toBe(T0);

    applyLine(state, JSON.stringify({ type: "system", subtype: "status", status: "compacting", permissionMode: "bypassPermissions" }), 2, T0 + 2_000);
    expect(state.permissionMode).toBe("bypassPermissions");
    expect(state.wait).toMatchObject({
      kind: "compacting",
      label: "Compacting context",
      expected: true,
      since: T0 + 2_000,
    });

    applyLine(state, JSON.stringify({ type: "system", subtype: "compact_boundary" }), 3, T0 + 5_000);
    expect(state.wait).toBeNull();
  });

  it("tracks retrying status with attempt and countdown, and clears when streaming resumes", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "system",
        subtype: "status",
        status: "retrying",
        attempt: 2,
        max_attempts: 4,
        retry_after_ms: 14_000,
        detail: "HTTP 503",
      }),
      1,
      T0,
    );
    expect(state.wait).toMatchObject({
      kind: "retrying",
      label: "Trying again",
      attempt: 2,
      maxAttempts: 4,
      until: T0 + 14_000,
      expected: true,
    });

    applyLine(
      state,
      JSON.stringify({ type: "stream_event", event: { type: "message_start", message: { id: "m1" } } }),
      2,
      T0 + 14_500,
    );
    expect(state.wait).toBeNull();
  });

  it("preserves rate_limit_event reset time and limit type metadata", () => {
    const state = emptyThread();
    const resetsAtSec = Math.floor((T0 + 42_000) / 1000);
    applyLine(
      state,
      JSON.stringify({
        type: "rate_limit_event",
        rate_limit_info: {
          status: "rejected",
          rateLimitType: "five_hour",
          resetsAt: resetsAtSec,
        },
      }),
      1,
      T0,
    );
    expect(state.wait).toMatchObject({
      kind: "rate_limited",
      label: "Rate limited",
      detail: "five_hour",
      until: resetsAtSec * 1000,
      expected: true,
    });
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
    });
    const notice = state.items.at(-1);
    expect(notice?.kind === "notice" && notice.text).toContain("five_hour");
    // The reset countdown lives on the docked strip (wait.until), not in the notice text.
    expect(state.rateLimit?.resetAtMs).toBe(resetsAtSec * 1000);

    applyLine(state, JSON.stringify({ type: "rate_limit_event", rate_limit_info: { status: "allowed" } }), 2, T0 + 43_000);
    expect(state.wait).toBeNull();
  });
});

describe("mavi_reconnecting and mavi_reconnected", () => {
  it("voids open approvals, stops streaming, interrupts running tools, and posts notices", () => {
    const state = emptyThread();
    state.turn = 1;
    state.activity = "Reading file";
    state.items.push(
      { kind: "assistant", id: "a1", turn: 1, messageId: "m1", text: "Working...", streaming: true, final: false },
      { kind: "thinking", id: "th1", turn: 1, messageId: "m1", text: "hmm", streaming: true, final: false },
      {
        kind: "tool",
        id: "t1",
        turn: 1,
        name: "Bash",
        input: { command: "ls" },
        partialInput: "",
        status: "running",
        result: "",
        patch: null,
        parentId: null,
        approval: { requestId: "req-1", state: "open", reason: null },
        background: false,
        startedAt: 1000,
      },
    );

    applyLine(state, JSON.stringify({ type: "mavi_reconnecting", attempt: 1, max: 4 }));
    expect(state.activity).toBeNull();
    expect(state.items[0]).toMatchObject({ kind: "assistant", streaming: false });
    expect(state.items[1]).toMatchObject({ kind: "thinking", streaming: false });
    expect(state.items[2]).toMatchObject({
      kind: "tool",
      status: "interrupted",
      approval: { requestId: "req-1", state: "void" },
    });
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "warn",
      text: "SSH connection dropped; reconnecting (attempt 1 of 4)…",
    });

    applyLine(state, JSON.stringify({ type: "mavi_reconnected", attempt: 2 }));
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "SSH connection restored after 2 attempts.",
    });
  });
});
describe("mavi_model and mavi_effort", () => {
  it("updates model and appends info notices for model and effort changes", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_model", model: "claude-sonnet-5-5", at: 1000 }));
    expect(state.model).toBe("claude-sonnet-5-5");
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "Model changed to claude-sonnet-5-5.",
    });

    applyLine(state, JSON.stringify({ type: "mavi_model", model: null, at: 1500 }));
    expect(state.model).toBeNull();
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "Model reset to default.",
    });

    applyLine(state, JSON.stringify({ type: "mavi_effort", effort: "high", at: 2000 }));
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "Reasoning effort changed to high.",
    });

    const countBefore = state.items.length;
    applyLine(state, JSON.stringify({ type: "mavi_effort", at: 3000 }));
    expect(state.items).toHaveLength(countBefore);
  });
});
