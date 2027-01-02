// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { applyAll, applyLine, carryScratch, continueInNewSession, emptyThread, MAX_ITEMS, openApprovals } from "./reduce";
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

describe("what the agent says it offers", () => {
  it("keeps the MCP servers an init lists, and only well-formed ones", () => {
    const thread = emptyThread();
    expect(thread.mcpServers).toEqual([]);
    const init = (servers: unknown) => applyLine(thread, JSON.stringify({ type: "system", subtype: "init", mcp_servers: servers }));
    init([{ name: "devmap", status: "connected" }, { name: "x" }, null, "y"]);
    expect(thread.mcpServers).toEqual([{ name: "devmap", status: "connected" }]);
    applyLine(thread, JSON.stringify({ type: "system", subtype: "init" }));
    expect(thread.mcpServers).toHaveLength(1);
    init([]);
    expect(thread.mcpServers).toEqual([]);
  });

  it("keeps the names from its last turn, and only names", () => {
    const thread = emptyThread();
    const init = (extra: object) => applyLine(thread, JSON.stringify({ type: "system", subtype: "init", ...extra }));
    init({ slash_commands: ["compact", 7, "deploy"], skills: ["deploy"] });
    expect(thread.slashCommands).toEqual(["compact", "deploy"]);
    expect(thread.skills).toEqual(["deploy"]);
    // An older host leaves them out.
    init({ model: "m" });
    expect(thread.slashCommands).toEqual(["compact", "deploy"]);
    init({ slash_commands: [], skills: [] });
    expect(thread.skills).toEqual([]);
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

  it("shows a line of Waylode's own as a warning in the thread", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_notice", text: "Not enforced here." }), 1);
    expect(state.items).toMatchObject([{ kind: "notice", tone: "warn", text: "Not enforced here." }]);
  });

  it("shows a turn refused at the spend caps as an error, and what wasn't checked as a warning", () => {
    const state = emptyThread();
    const line = { type: "mavi_guardrail_refusal", kind: "spend_breaker" };
    applyLine(state, JSON.stringify({ ...line, reason: "Cap reached.", advisory: false }), 1);
    applyLine(state, JSON.stringify({ ...line, reason: "Not checked.", advisory: true }), 2);
    applyLine(state, JSON.stringify(line), 3);
    expect(state.items).toMatchObject([
      { kind: "notice", tone: "error", text: "Cap reached." },
      { kind: "notice", tone: "warn", text: "Not checked." },
    ]);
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

  it("keeps what a request says beside its input, and nothing the host never uses", () => {
    const state = emptyThread();
    const ask = (request: Record<string, unknown>) =>
      applyLine(state, JSON.stringify({ type: "control_request", request_id: `r-${String(request.tool_use_id)}`, request: { subtype: "can_use_tool", tool_name: "Bash", input: { command: "ls" }, ...request } }));
    ask({ tool_use_id: "a", description: "List it", decision_reason: "Outside the folder", blocked_path: "/etc", permission_suggestions: [{ type: "addRules" }] });
    ask({ tool_use_id: "b", decision_reason: "Asked by a rule", permission_suggestions: [], blocked_path: null });
    const approvals = state.items.flatMap((item) => (item.kind === "tool" && item.approval ? [item.approval] : []));
    expect(approvals[0]).toMatchObject({ reason: "List it", beside: { decision_reason: "Outside the folder", blocked_path: "/etc" } });
    expect(approvals[0]!.beside).not.toHaveProperty("permission_suggestions");
    // Shown as the reason already, so it is not said twice.
    expect(approvals[1]!.reason).toBe("Asked by a rule");
    expect(approvals[1]!.beside).toBeUndefined();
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

  it("shows what the host's checks said of an open request, and why it denied one", () => {
    const state = withOpenEdit();
    const policy = (outcome: string, text: string | null, request_id = "r1") =>
      applyLine(state, JSON.stringify({ type: "mavi_policy", request_id, outcome, text }));
    policy("passed", null);
    expect(openApprovals(state)[0]?.approval?.policy).toEqual({ outcome: "passed", text: "" });
    policy("noted", "other request", "r9");
    policy("allowed", "not an outcome");
    expect(openApprovals(state)[0]?.approval?.policy?.outcome).toBe("passed");
    policy("refused", "Outside the plan.");
    applyLine(state, JSON.stringify({ type: "mavi_answered", request_id: "r1", decision: "deny" }));
    expect(openApprovals(state)).toHaveLength(0);
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", tone: "warn", text: "Waylode denied this request. Outside the plan." });
  });

  it("settles what a dropped connection left open, in one notice that follows the reconnect", () => {
    const state = withOpenEdit();
    applyLine(state, JSON.stringify({ type: "system", subtype: "background_tasks_changed", tasks: [{ task_id: "b1", description: "dev server" }] }));
    applyLine(state, JSON.stringify({ type: "system", subtype: "task_summary", detail: "Editing" }));
    const notices = () => state.items.filter((i) => i.kind === "notice");
    applyLine(state, JSON.stringify({ type: "mavi_reconnecting", attempt: 1, max: 4 }));
    expect(openApprovals(state)).toHaveLength(0);
    expect(state.items.some((i) => i.kind === "tool" && i.status === "running")).toBe(false);
    expect(state.backgroundTasks).toEqual([]);
    expect(state.activity).toBeNull();
    expect(state.ended).toBeNull();
    expect(notices()).toMatchObject([
      { tone: "warn", text: "Connection to the host lost; reconnecting (1 of 4). The running turn was interrupted." },
    ]);
    const id = notices()[0]!.id;
    applyLine(state, JSON.stringify({ type: "mavi_reconnecting", attempt: 2, max: 4 }));
    expect(notices()).toMatchObject([
      { id, text: "Connection to the host lost; reconnecting (2 of 4). The running turn was interrupted." },
    ]);
    applyLine(state, JSON.stringify({ type: "mavi_reconnected", attempt: 2 }));
    expect(notices()).toMatchObject([
      { id, tone: "info", text: "Reconnected to the host. The running turn was interrupted." },
    ]);
    // A later drop is its own, and between turns it interrupts nothing.
    applyLine(state, JSON.stringify({ type: "mavi_reconnecting", attempt: 1, max: 4 }));
    expect(notices()).toHaveLength(2);
    expect(notices()[1]).toMatchObject({ text: "Connection to the host lost; reconnecting (1 of 4)." });
    // Given up: the notice no longer says it is being retried.
    applyLine(state, JSON.stringify({ type: "mavi_exit", exit: "exited with code 255", ok: false, stderr: [] }));
    expect(notices()[1]).toMatchObject({ tone: "warn", text: "Connection to the host lost." });
    expect(notices()).toHaveLength(3);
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

  it("names unknown MCP tools as server:tool", () => {
    const tool = { name: "mcp__github__create_issue", input: {} } as unknown as ToolItem;
    expect(summarize([tool])).toBe("Used github:create_issue");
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
    expect(kept[0]).not.toHaveProperty("endBreak");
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
    expect(threadStatus({ seenAt: 20 }, summary, null, false, 1)).toBe("needs_you");
    expect(threadStatus({ seenAt: 20 }, null, null, false, 1)).toBe("needs_you");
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
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", text: "Continues in Manvi from here." });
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

describe("mavi_model", () => {
  it("shows the model a running thread was switched to", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_model", model: "opus", at: 1000 }));
    expect(state.model).toBe("opus");
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", tone: "info", text: "Model changed to opus." });

    applyLine(state, JSON.stringify({ type: "mavi_model", model: null, at: 2000 }));
    expect(state.model).toBeNull();
    expect(state.items.at(-1)).toMatchObject({ text: "Model changed to the agent's default." });
  });
});

describe("mavi_effort", () => {
  it("shows the reasoning effort a running thread was switched to", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_effort", effort: "high", at: 1000 }));
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", tone: "info", text: "Reasoning effort changed to high." });

    applyLine(state, JSON.stringify({ type: "mavi_effort", effort: null, at: 2000 }));
    expect(state.items.at(-1)).toMatchObject({ text: "Reasoning effort changed to the agent's default." });
  });
});

describe("carryScratch", () => {
  const event = (value: unknown) => JSON.stringify({ type: "stream_event", event: value });
  const delta = (text: string) => event({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text } });

  it("lets a copy go on with a message under way, leaving the original as it was", () => {
    const state = applyAll(emptyThread(), [
      event({ type: "message_start", message: { id: "m1" } }),
      event({ type: "content_block_start", index: 0, content_block: { type: "text", text: "hello " } }),
    ]);
    const copy = structuredClone(state);
    carryScratch(state, copy);
    applyAll(copy, [delta("copy"), event({ type: "message_start", message: { id: "m2" } })]);
    applyLine(state, delta("original"));
    expect(copy.items).toMatchObject([{ text: "hello copy" }]);
    expect(state.items).toMatchObject([{ text: "hello original" }]);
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

    applyLine(state, JSON.stringify({ type: "mavi_mode", mode: "edit", at: 3500, next_turn: true }));
    expect(state.items.at(-1)).toMatchObject({ text: "Permission mode changed to Edit files, from the next turn on." });

    const countBefore = state.items.length;
    applyLine(state, JSON.stringify({ type: "mavi_mode", at: 4000 }));
    expect(state.items).toHaveLength(countBefore);
  });
});

describe("a Codex or ACP thread, whose deltas come without block starts", () => {
  const delta = (delta: Record<string, unknown>) =>
    JSON.stringify({ type: "stream_event", event: { type: "content_block_delta", delta } });
  const text = (value: string) => delta({ type: "text_delta", text: value });
  const thinking = (value: string) => delta({ type: "thinking_delta", thinking: value });
  const assistant = (content: unknown[]) => JSON.stringify({ type: "assistant", message: { role: "assistant", content } });
  const result = JSON.stringify({ type: "result", subtype: "success", is_error: false, backend: "codex" });
  const prose = (state: ThreadState) =>
    state.items.filter((i) => i.kind === "assistant" || i.kind === "thinking").map((i) => [i.kind, i.text, i.streaming, i.final]);

  it("builds the reply from deltas and finishes it with the complete message", () => {
    const state = emptyThread();
    applyAll(state, [thinking("Let me "), thinking("look."), text("Hel"), text("lo")]);
    expect(prose(state)).toEqual([
      ["thinking", "Let me look.", false, true],
      ["assistant", "Hello", true, false],
    ]);
    applyAll(state, [assistant([{ type: "text", text: "Hello there" }])]);
    expect(prose(state)).toEqual([
      ["thinking", "Let me look.", false, true],
      ["assistant", "Hello there", false, true],
    ]);
  });

  it("starts a new item after a tool call and after the turn ends", () => {
    const state = emptyThread();
    applyAll(state, [
      text("Running it."),
      assistant([{ type: "tool_use", id: "cmd-1", name: "Bash", input: { command: "ls" } }]),
      text("Done."),
      result,
      text("Next turn."),
    ]);
    expect(prose(state)).toEqual([
      ["assistant", "Running it.", false, true],
      ["assistant", "Done.", false, true],
      ["assistant", "Next turn.", true, false],
    ]);
    expect(new Set(state.items.map((i) => i.id)).size).toBe(state.items.length);
  });

  it("marks a reported file change done and keeps a one-file diff as its patch", () => {
    const state = emptyThread();
    const edit = (id: string, path: string) =>
      assistant([{ type: "tool_use", id, name: "Edit", input: { file_path: path, files: [path] } }]);
    const diff = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
    applyAll(state, [
      edit("e1", "a.txt"),
      edit("e2", "b.txt"),
      JSON.stringify({ type: "mavi_codex_diff", files: ["a.txt"], diff }),
    ]);
    const [first, second] = tools(state);
    expect(first).toMatchObject({ status: "ok" });
    expect(first!.patch?.[0]?.lines).toEqual(["-old", "+new"]);
    expect(second).toMatchObject({ status: "running", patch: null });

    // A diff of the whole turn finishes the open call without becoming its patch.
    applyLine(state, JSON.stringify({ type: "mavi_codex_diff", files: [], diff: `${diff}diff --git a/b.txt b/b.txt\n@@ -1 +1 @@\n-x\n+y\n` }));
    expect(tools(state)[1]).toMatchObject({ status: "ok", patch: null });
  });

  const editCall = (id: string, path: string) =>
    assistant([{ type: "tool_use", id, name: "Edit", input: { file_path: path, files: [path] } }]);
  const askEdit = (id: string) =>
    JSON.stringify({ type: "control_request", request_id: id, request: { subtype: "can_use_tool", tool_name: "Edit", input: { summary: "edit" }, tool_use_id: id } });
  const answer = (id: string, decision: string) => JSON.stringify({ type: "mavi_answered", request_id: id, decision });
  const turnDiff = (path: string) =>
    JSON.stringify({ type: "mavi_codex_diff", files: [], diff: `diff --git a/${path} b/${path}\n--- a/${path}\n+++ b/${path}\n@@ -1 +1 @@\n-x\n+y\n` });

  it.each([
    ["denied", [answer("e1", "deny")]],
    ["open", []],
    ["void", [JSON.stringify({ type: "mavi_interrupt" })]],
  ])("never marks an edit whose approval is %s done from a diff of the turn", (approval, lines) => {
    for (const path of ["a.txt", "b.txt"]) {
      const state = emptyThread();
      applyAll(state, [askEdit("e1"), ...lines, editCall("e1", "a.txt"), turnDiff(path)]);
      expect(tools(state)[0]).toMatchObject({ status: "running", approval: { state: approval }, patch: null });
    }
  });

  it("gives a diff of the turn only to the edit of the file it names", () => {
    const state = emptyThread();
    applyAll(state, [askEdit("e1"), answer("e1", "allow"), editCall("e1", "/repo/a.txt"), editCall("e2", "c.txt"), turnDiff("b.txt")]);
    expect(tools(state).map((t) => [t.status, t.patch])).toEqual([["running", null], ["running", null]]);
    applyLine(state, turnDiff("a.txt"));
    const [first, second] = tools(state);
    expect(first).toMatchObject({ status: "ok", approval: { state: "allowed" } });
    expect(first!.patch?.[0]?.lines).toEqual(["-x", "+y"]);
    expect(second).toMatchObject({ status: "running", patch: null });
  });

  it("leaves a Claude Code delta for an unknown block alone", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "stream_event", event: { type: "content_block_delta", index: 3, delta: { type: "text_delta", text: "stray" } } }));
    expect(state.items).toHaveLength(0);
  });
});

describe("an SSH connection that drops and comes back", () => {
  const apply = (state: ThreadState, value: unknown) => applyLine(state, JSON.stringify(value));

  function dropped(): ThreadState {
    const state = emptyThread();
    apply(state, { type: "mavi_user", text: "deploy", turn: 1 });
    apply(state, { type: "assistant", message: { id: "m0", content: [{ type: "tool_use", id: "bg", name: "Bash", input: { command: "serve" } }] } });
    apply(state, { type: "user", message: { content: [{ type: "tool_result", tool_use_id: "bg", content: "started" }] }, tool_use_result: { backgroundTaskId: "b1" } });
    apply(state, { type: "system", subtype: "background_tasks_changed", tasks: [{ task_id: "b1", task_type: "local_bash", description: "serve" }] });
    expect(state.backgroundTasks).toHaveLength(1);
    apply(state, { type: "stream_event", event: { type: "message_start", message: { id: "m1" } } });
    apply(state, { type: "stream_event", event: { type: "content_block_start", index: 0, content_block: { type: "text", text: "Working" } } });
    apply(state, {
      type: "control_request",
      request_id: "r1",
      request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "t1", input: { command: "ls" } },
    });
    apply(state, { type: "system", subtype: "task_summary", detail: "Listing files" });
    expect(openApprovals(state)).toHaveLength(1);
    apply(state, { type: "mavi_reconnecting", attempt: 1, max: 3 });
    return state;
  }

  it("closes the request nobody can answer, and stops what looked live", () => {
    const state = dropped();
    expect(openApprovals(state)).toEqual([]);
    expect(tools(state).map((t) => [t.id, t.status, t.approval?.state ?? null])).toEqual([
      ["bg", "ok", null],
      ["t1", "interrupted", "void"],
    ]);
    expect(state.items.find((i) => i.kind === "assistant")).toMatchObject({ text: "Working", streaming: false, final: true });
    expect(state.activity).toBeNull();
    // The strip above the composer must not go on saying these run.
    expect(state.backgroundTasks).toEqual([]);
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", tone: "warn", text: "Connection to the host lost; reconnecting (1 of 3). The running turn was interrupted." });
  });

  it("says when the agent runs again, and shows what it writes next as new", () => {
    const state = dropped();
    apply(state, { type: "mavi_reconnected", attempt: 1 });
    expect(state.items.at(-1)).toMatchObject({ kind: "notice", tone: "info", text: "Reconnected to the host. The running turn was interrupted." });
    // A delta for the block the drop cut off belongs to nothing now.
    apply(state, { type: "stream_event", event: { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: " late" } } });
    apply(state, { type: "assistant", message: { id: "m2", content: [{ type: "text", text: "Back" }] } });
    expect(state.items.flatMap((i) => (i.kind === "assistant" ? [i.text] : []))).toEqual(["Working", "Back"]);
  });
});

describe("session allowlist rules and previews", () => {
  const apply = (state: ThreadState, value: unknown) => applyLine(state, JSON.stringify(value));

  it("attaches host-derived rulePreview on open requests and ignores it on hidden input or questions", () => {
    const state = emptyThread();
    apply(state, {
      type: "control_request",
      request_id: "r1",
      mavi_ask: 1,
      mavi_rule_preview: {
        tool: "Bash",
        kind: "bash_prefix",
        pattern: "cargo test",
        label: "Allow `cargo test` with ordinary options in this workspace",
      },
      request: { subtype: "can_use_tool", tool_name: "Bash", tool_use_id: "t1", input: { command: "cargo test" } },
    });
    expect(openApprovals(state)[0]!.approval!.rulePreview).toEqual({
      tool: "Bash",
      kind: "bash_prefix",
      pattern: "cargo test",
      label: "Allow `cargo test` with ordinary options in this workspace",
    });

    apply(state, {
      type: "control_request",
      request_id: "r2",
      mavi_ask: 2,
      mavi_rule_preview: {
        tool: "Bash",
        kind: "bash_prefix",
        pattern: "cargo test",
        label: "Allow `cargo test` with ordinary options in this workspace",
      },
      request: {
        subtype: "can_use_tool",
        tool_name: "Bash",
        tool_use_id: "t2",
        input: { mavi_input_hidden: "too_large", bytes: 500_000 },
      },
    });
    expect(openApprovals(state)[1]!.approval!.rulePreview).toBeUndefined();

    apply(state, {
      type: "control_request",
      request_id: "r3",
      mavi_ask: 3,
      mavi_rule_preview: {
        tool: "AskUserQuestion",
        kind: "bash_prefix",
        pattern: "x",
        label: "x",
      },
      request: { subtype: "can_use_tool", tool_name: "AskUserQuestion", tool_use_id: "t3", input: { questions: [] } },
    });
    expect(openApprovals(state)[2]!.approval!.rulePreview).toBeUndefined();
  });

  it("records audited notice on session_rule auto-approval and updates active sessionRules on add, revoke, and exit", () => {
    const state = emptyThread();
    const rule = {
      id: "rule-1",
      tool: "Edit",
      kind: "path_prefix",
      pattern: "src/lib/mavi/",
      label: "Allow Edit under src/lib/mavi/",
    };
    apply(state, { type: "mavi_rules", rules: [rule] });
    expect(state.sessionRules).toEqual([rule]);

    apply(state, {
      type: "control_request",
      request_id: "r2",
      mavi_ask: 2,
      request: { subtype: "can_use_tool", tool_name: "Edit", tool_use_id: "t2", input: { file_path: "src/lib/mavi/reduce.ts" } },
    });
    apply(state, {
      type: "mavi_answered",
      request_id: "r2",
      ask: 2,
      decision: "allow",
      source: "session_rule",
      rule_id: "rule-1",
      rule_label: rule.label,
    });
    expect(openApprovals(state)).toHaveLength(0);
    expect(tools(state)[0]!.approval).toMatchObject({
      state: "allowed",
      source: "session_rule",
      ruleId: "rule-1",
      ruleLabel: rule.label,
    });
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "info",
      text: "Auto-allowed by session rule (Allow Edit under src/lib/mavi/).",
    });

    // Revoking removes it from active session rules.
    apply(state, { type: "mavi_rules", rules: [] });
    expect(state.sessionRules).toEqual([]);

    // Re-adding and exiting clears sessionRules.
    apply(state, { type: "mavi_rules", rules: [rule] });
    expect(state.sessionRules).toHaveLength(1);
    apply(state, { type: "mavi_exit", exit: "exited with code 0", ok: true, stderr: [] });
    expect(state.sessionRules).toEqual([]);
  });
});

describe("system/init extensibility catalog and mavi_mcp_update", () => {
  const apply = (state: ThreadState, value: unknown) => applyLine(state, JSON.stringify(value));

  it("populates all 5 extensibility fields from system/init and preserves them across deduplicated repeats", () => {
    const state = emptyThread();
    apply(state, {
      type: "system",
      subtype: "init",
      session_id: "sess-1",
      model: "claude-sonnet-4-6",
      slash_commands: ["compact", "review"],
      terminal_slash_commands: ["mcp", "plugin"],
      skills: ["simplify", "playwright:browse"],
      plugins: [{ name: "playwright", source: "plugin", version: "1.0.0" }],
      mcp_servers: [
        { name: "github", status: "connected", source: "user" },
        { name: "linear", status: "needs-auth", source: "plugin" },
      ],
    });

    expect(state.slashCommands).toEqual(["compact", "review"]);
    expect(state.terminalSlashCommands).toEqual(["mcp", "plugin"]);
    expect(state.skills).toEqual(["simplify", "playwright:browse"]);
    expect(state.plugins).toEqual([{ name: "playwright", source: "plugin", version: "1.0.0" }]);
    expect(state.mcpServers).toEqual([
      { name: "github", status: "connected", source: "user" },
      { name: "linear", status: "needs-auth", source: "plugin" },
    ]);

    // Deduplicated repeat init omits the unchanged catalog keys; existing state must stay intact.
    apply(state, {
      type: "system",
      subtype: "init",
      session_id: "sess-1",
      model: "claude-opus-4-6",
    });
    expect(state.model).toBe("claude-opus-4-6");
    expect(state.skills).toEqual(["simplify", "playwright:browse"]);
    expect(state.mcpServers).toHaveLength(2);
  });

  it("updates mcpServers and skills live on mavi_mcp_update without restarting", () => {
    const state = emptyThread();
    apply(state, {
      type: "system",
      subtype: "init",
      mcp_servers: [{ name: "github", status: "failed", error: "connection refused" }],
    });
    expect(state.mcpServers[0]?.status).toBe("failed");

    apply(state, {
      type: "mavi_mcp_update",
      mcp_servers: [{ name: "github", status: "connected", source: "workspace" }],
      skills: ["new-skill"],
    });
    expect(state.mcpServers).toEqual([{ name: "github", status: "connected", source: "workspace" }]);
    expect(state.skills).toEqual(["new-skill"]);
  });

  it("preserves in-flight turns and approvals on relay-backed mavi_reconnecting and deduplicates reattach replay", () => {
    const state = emptyThread();
    // Sequence 1..4: start turn with an assistant text block and a running tool call.
    const seq1 = JSON.stringify({ type: "mavi_user", turn: 1, text: "Run the build" });
    const seq2 = JSON.stringify({
      type: "assistant",
      message: { id: "msg-1", content: [{ type: "text", text: "Starting the build now." }] },
    });
    const seq3 = JSON.stringify({
      type: "assistant",
      message: {
        id: "msg-1",
        content: [{ type: "tool_use", id: "tool-1", name: "Bash", input: { command: "sleep 3 && echo ok" } }],
      },
    });
    const seq4 = JSON.stringify({
      type: "control_request",
      request_id: "req-1",
      request: { subtype: "can_use_tool", tool_use_id: "tool-1", tool_name: "Bash", input: { command: "sleep 3 && echo ok" } },
    });

    applyLine(state, seq1, 1);
    applyLine(state, seq2, 2);
    applyLine(state, seq3, 3);
    applyLine(state, seq4, 4);
    expect(state.lastSeq).toBe(4);
    expect(openApprovals(state)).toHaveLength(1);
    expect(state.items.filter((i) => i.kind === "assistant")).toHaveLength(1);
    expect(state.items.filter((i) => i.kind === "tool")).toHaveLength(1);

    // Relay-backed SSH drop: streaming pauses without settling open tools or voiding approvals.
    applyLine(state, JSON.stringify({ type: "mavi_reconnecting", attempt: 1, max: 4, relay: true }), 5);
    expect(openApprovals(state)).toHaveLength(1);
    expect(state.items.filter((i) => i.kind === "tool" && i.status === "running")).toHaveLength(1);
    expect(state.items.at(-1)).toMatchObject({
      kind: "notice",
      tone: "warn",
      text: "Connection to the host lost; reconnecting (1 of 4).",
    });

    // Fast retries exhaust -> parked in disconnected, still non-destructive for relay-backed sessions.
    applyLine(state, JSON.stringify({ type: "mavi_disconnected", relay: true }), 6);
    expect(openApprovals(state)).toHaveLength(1);
    expect(state.items.filter((i) => i.kind === "tool" && i.status === "running")).toHaveLength(1);

    // Reattach to live relay: overlapping replay of seq 2..4 must be deduplicated,
    // and new seq 8..10 complete the turn cleanly with zero duplicate assistant/tool items.
    applyLine(state, JSON.stringify({ type: "mavi_reconnected", attempt: 1, relay: true }), 7);
    applyLine(state, seq2, 2);
    applyLine(state, seq3, 3);
    applyLine(state, seq4, 4);
    applyLine(state, JSON.stringify({ type: "mavi_answered", request_id: "req-1", decision: "allow" }), 8);
    applyLine(
      state,
      JSON.stringify({
        type: "user",
        message: { role: "user", content: [{ type: "tool_result", tool_use_id: "tool-1", content: "ok" }] },
      }),
      9,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: { id: "msg-2", content: [{ type: "text", text: "Build succeeded." }] },
      }),
      10,
    );
    applyLine(state, JSON.stringify({ type: "result", subtype: "success", is_error: false }), 11);

    expect(state.items.filter((i) => i.kind === "assistant")).toHaveLength(2);
    expect(state.items.filter((i) => i.kind === "tool")).toHaveLength(1);
    expect(state.items.find((i) => i.kind === "tool")).toMatchObject({ status: "ok", result: "ok" });
    expect(state.items.filter((i) => i.kind === "notice").at(-1)).toMatchObject({
      tone: "info",
      text: "Reconnected to the host.",
    });
  });

  it("settles an open turn if a relay-backed session reattaches to a respawned non-live agent", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", turn: 1, text: "Edit file" }), 1);
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: {
          id: "msg-1",
          content: [{ type: "tool_use", id: "tool-1", name: "Edit", input: { file_path: "a.ts" } }],
        },
      }),
      2,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "control_request",
        request_id: "req-1",
        request: { subtype: "can_use_tool", tool_use_id: "tool-1", tool_name: "Edit", input: { file_path: "a.ts" } },
      }),
      3,
    );
    expect(openApprovals(state)).toHaveLength(1);
    applyLine(state, JSON.stringify({ type: "mavi_reconnecting", attempt: 1, max: 4, relay: true }), 4);
    expect(openApprovals(state)).toHaveLength(1);
    // Remote relay expired during sleep and respawned a fresh agent (relay: false).
    applyLine(state, JSON.stringify({ type: "mavi_reconnected", attempt: 1, relay: false }), 5);
    expect(openApprovals(state)).toHaveLength(0);
    expect(state.items.some((i) => i.kind === "tool" && i.status === "running")).toBe(false);
    expect(state.items.filter((i) => i.kind === "notice").at(-1)).toMatchObject({
      tone: "info",
      text: "Reconnected to the host. The running turn was interrupted.",
    });
  });
});
