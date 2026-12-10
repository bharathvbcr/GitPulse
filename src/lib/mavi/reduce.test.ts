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
});

describe("O(1) reducer lookup across TRIM_CHUNK eviction", () => {
  it("evicts trimmed tools from the index while keeping retained tools and approvals O(1) reachable", () => {
    const state = emptyThread();
    // Create an early tool that will be evicted once MAX_ITEMS is exceeded.
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "start", turn: 1 }));
    applyLine(state, JSON.stringify({
      type: "assistant",
      message: { id: "m0", content: [{ type: "tool_use", id: "early-tool", name: "Bash", input: { command: "echo 1" } }] },
    }));
    applyLine(state, JSON.stringify({
      type: "control_request",
      request_id: "early-req",
      request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "early-tool", input: { command: "echo 1" } },
    }));

    // Push enough notices to trigger TRIM_CHUNK eviction past MAX_ITEMS.
    for (let i = 0; i < MAX_ITEMS + 50; i++) {
      applyLine(state, JSON.stringify({ type: "mavi_truncated", bytes: i + 1 }));
    }
    expect(state.items.length).toBeLessThanOrEqual(MAX_ITEMS);
    expect(state.items.some((i) => i.kind === "tool" && i.id === "early-tool")).toBe(false);

    // An approval answer for the evicted request must be a clean no-op.
    applyLine(state, JSON.stringify({ type: "mavi_answered", request_id: "early-req", decision: "allow" }));

    // A tool_result for the evicted id should create a fresh placeholder tool rather than mutating an evicted one.
    applyLine(state, JSON.stringify({
      type: "user",
      message: { content: [{ type: "tool_result", tool_use_id: "early-tool", content: "late", is_error: false }] },
    }));
    expect(state.items.at(-1)).toMatchObject({ kind: "tool", id: "early-tool", result: "late", status: "ok" });

    // A retained tool and its approval still resolve and update cleanly in O(1).
    applyLine(state, JSON.stringify({
      type: "assistant",
      message: { id: "m-late", content: [{ type: "tool_use", id: "late-tool", name: "Edit", input: { file_path: "/repo/a.ts" } }] },
    }));
    applyLine(state, JSON.stringify({
      type: "control_request",
      request_id: "late-req",
      request: { subtype: "can_use_tool", tool_name: "Edit", tool_use_id: "late-tool", input: { file_path: "/repo/a.ts" } },
    }));
    applyLine(state, JSON.stringify({ type: "mavi_answered", request_id: "late-req", decision: "allow" }));
    applyLine(state, JSON.stringify({
      type: "user",
      message: { content: [{ type: "tool_result", tool_use_id: "late-tool", content: "ok", is_error: false }] },
    }));
    const retained = state.items.find((i): i is ToolItem => i.kind === "tool" && i.id === "late-tool");
    expect(retained?.approval?.state).toBe("allowed");
    expect(retained?.status).toBe("ok");
  });
});

describe("incremental toRows and allTurnTotals caching", () => {
  it("reuses finalized prefix Row instances during active-tail streaming and skips trim() while thinking streams", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "first", turn: 1 }));
    applyLine(state, JSON.stringify({
      type: "assistant",
      message: { id: "m1", content: [{ type: "tool_use", id: "t1", name: "Read", input: { file_path: "/repo/a.ts" } }] },
    }));
    applyLine(state, JSON.stringify({
      type: "user",
      message: { content: [{ type: "tool_result", tool_use_id: "t1", content: "ok", is_error: false }] },
    }));
    applyLine(state, JSON.stringify({
      type: "assistant",
      message: { id: "m1b", content: [{ type: "text", text: "Done turn 1." }] },
    }));
    applyLine(state, JSON.stringify({ type: "result", subtype: "success", total_cost_usd: 0.01 }));

    // Turn 2 starts streaming a thinking block.
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "second", turn: 2 }));
    applyLine(state, JSON.stringify({ type: "stream_event", event: { type: "message_start", message: { id: "m2" } } }));
    applyLine(state, JSON.stringify({ type: "stream_event", event: { type: "content_block_start", index: 0, content_block: { type: "thinking" } } }));

    const before = toRows(state.items, "/repo");
    // Stream thinking deltas (still whitespace-only, streaming: true) and verify prefix rows keep identity.
    applyLine(state, JSON.stringify({ type: "stream_event", event: { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "   " } } }));
    const during = toRows(state.items, "/repo");

    expect(during[0]).toBe(before[0]);
    expect(during[1]).toBe(before[1]);
    expect(during[2]).toBe(before[2]);
    // Streaming thinking row is kept even when whitespace-only.
    const lastDuring = during.at(-1);
    expect(lastDuring?.kind).toBe("item");
    if (lastDuring?.kind === "item") {
      expect(lastDuring.item.kind).toBe("thinking");
    }

    // Once thinking finishes empty, it folds out cleanly.
    applyLine(state, JSON.stringify({ type: "stream_event", event: { type: "content_block_stop", index: 0 } }));
    const afterStop = toRows(state.items, "/repo");
    expect(afterStop[0]).toBe(before[0]);
    const lastAfterStop = afterStop.at(-1);
    expect(lastAfterStop?.kind).toBe("item");
    if (lastAfterStop?.kind === "item") {
      expect(lastAfterStop.item.kind).toBe("user");
    }
  });

  it("caches finalized turn totals and updates incrementally on active-turn edits and late mavi_turn_files", () => {
    const state = emptyThread();
    // Turn 1: finalized edit on a.ts
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "t1", turn: 1 }));
    applyLine(state, JSON.stringify({
      type: "assistant",
      message: { id: "m1", content: [{ type: "tool_use", id: "e1", name: "Edit", input: { file_path: "/repo/a.ts", old_string: "a", new_string: "b" } }] },
    }));
    applyLine(state, JSON.stringify({
      type: "user",
      message: { content: [{ type: "tool_result", tool_use_id: "e1", content: "ok", is_error: false }] },
      tool_use_result: { structuredPatch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ["-a", "+b"] }] },
    }));
    applyLine(state, JSON.stringify({ type: "result", subtype: "success", total_cost_usd: 0.01 }));

    // Turn 2 starts so Turn 1 becomes eligible for finalized caching.
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "t2", turn: 2 }));
    const firstPass = allTurnTotals(state, "/repo");
    const turn1Before = firstPass.get(1);
    expect(turn1Before).toEqual({ files: 1, added: 1, removed: 1 });

    // Active turn 2 edit arrives; turn 1's cached TurnTotals object is reused.
    applyLine(state, JSON.stringify({
      type: "assistant",
      message: { id: "m2", content: [{ type: "tool_use", id: "e2", name: "Write", input: { file_path: "/repo/c.ts", content: "x\ny\n" } }] },
    }));
    const secondPass = allTurnTotals(state, "/repo");
    expect(secondPass.get(1)).toBe(turn1Before);
    expect(secondPass.get(2)).toEqual({ files: 1, added: 2, removed: 0 });

    // Late mavi_turn_files arrives for finalized turn 1: updates turn 1 file count incrementally.
    applyLine(state, JSON.stringify({
      type: "mavi_turn_files",
      turn: 1,
      available: true,
      partial: false,
      moved: [{ path: "generated.txt", code: "??" }],
    }));
    const thirdPass = allTurnTotals(state, "/repo");
    expect(thirdPass.get(1)).toEqual({ files: 2, added: 1, removed: 1 });
  });
});
