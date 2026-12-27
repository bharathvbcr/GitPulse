// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { answerHandle, readAnswerHandle } from "./answerHandle";
import { applyLine, emptyThread, openApprovals } from "./reduce";
import type { ThreadState } from "./types";

const apply = (state: ThreadState, line: object) => applyLine(state, JSON.stringify(line));

function ask(state: ThreadState, number: number, input: object, tool = "Bash") {
  apply(state, {
    type: "control_request",
    request_id: "item-1",
    mavi_ask: number,
    request: { subtype: "can_use_tool", tool_name: tool, tool_use_id: "item-1", input },
  });
}

function call(state: ThreadState, input: object) {
  apply(state, { type: "assistant", message: { id: "m1", content: [{ type: "tool_use", id: "item-1", name: "Bash", input }] } });
}

describe("a request id an agent uses again", () => {
  it("shows the newest request, and its answer names it", () => {
    const state = emptyThread();
    call(state, { command: "ls" });
    ask(state, 1, { command: "ls" });
    ask(state, 2, { command: "rm -rf build" });
    const [open] = openApprovals(state);
    expect(openApprovals(state)).toHaveLength(1);
    expect(open!.input).toEqual({ command: "rm -rf build" });
    expect(readAnswerHandle(answerHandle(open!.approval!))).toEqual({ requestId: "item-1", ask: 2 });
  });

  it("is not closed by the answer to the earlier request arriving late", () => {
    const state = emptyThread();
    ask(state, 1, { command: "ls" });
    ask(state, 2, { command: "rm -rf build" });
    apply(state, { type: "mavi_policy", request_id: "item-1", ask: 1, outcome: "passed" });
    apply(state, { type: "mavi_answered", request_id: "item-1", ask: 1, decision: "allow" });
    expect(openApprovals(state)).toHaveLength(1);
    expect(openApprovals(state)[0]!.approval!.policy).toBeUndefined();
    apply(state, { type: "mavi_answered", request_id: "item-1", ask: 2, decision: "deny" });
    expect(openApprovals(state)).toHaveLength(0);
  });

  it("asks again after its answer with nothing of the first left on the card", () => {
    const state = emptyThread();
    call(state, { command: "ls", changes: ["a.ts"] });
    ask(state, 1, { command: "ls" });
    apply(state, { type: "mavi_answered", request_id: "item-1", ask: 1, decision: "allow" });
    apply(state, { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "item-1", content: "a.ts" }] } });
    ask(state, 2, { command: "rm -rf build" });
    const [open] = openApprovals(state);
    expect(open!.input).toEqual({ command: "rm -rf build" });
    expect(open!.result).toBe("");
  });

  it("keeps what was asked on the card when a call line with the same id follows", () => {
    const state = emptyThread();
    call(state, { command: "ls" });
    ask(state, 1, { command: "ls" });
    call(state, { command: "rm -rf build" });
    expect(openApprovals(state)[0]!.input).toEqual({ command: "ls" });
  });

  it("fills a request that came before its call once", () => {
    const state = emptyThread();
    ask(state, 1, { reason: "write" }, "Edit");
    call(state, { changes: ["a.ts"], reason: "other" });
    call(state, { changes: ["b.ts"] });
    expect(openApprovals(state)[0]!.input).toEqual({ changes: ["a.ts"], reason: "write" });
  });

  // The host passes on a line its own parser refuses, and the page's reads it.
  const unreadable = String.raw`{"type":"control_request","request_id":"item-1","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"item-1","input":{"command":"ls","x":"\ud800"}}}`;

  it("draws a request the host could not read without a number", () => {
    const state = emptyThread();
    applyLine(state, unreadable);
    const [open] = openApprovals(state);
    expect(open!.approval!.ask).toBeUndefined();
    expect(readAnswerHandle(answerHandle(open!.approval!))).toEqual({ requestId: "item-1" });
  });

  it("does not let such a line replace a request the host holds", () => {
    const state = emptyThread();
    ask(state, 1, { command: "rm -rf build" });
    applyLine(state, unreadable);
    const [open] = openApprovals(state);
    expect(open!.input).toEqual({ command: "rm -rf build" });
    expect(open!.approval!.ask).toBe(1);
  });
});
