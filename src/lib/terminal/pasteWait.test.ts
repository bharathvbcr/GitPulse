// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { WriteBuffer } from "../../../node_modules/@xterm/xterm/src/common/input/WriteBuffer";
import { createPasteWait } from "./pasteWait";

/** xterm's own write queue, with output that turns bracketed paste on or off. */
function pane() {
  let unread = 0;
  const state = { bracketed: true, sent: [] as string[] };
  const buffer = new WriteBuffer((data) => {
    if (data === "on") state.bracketed = true;
    if (data === "off") state.bracketed = false;
  });
  const failures: unknown[] = [];
  return {
    state,
    buffer,
    failures,
    wait: createPasteWait(() => unread, () => {}, (error) => failures.push(error)),
    output(data: string) {
      unread += 1;
      buffer.write(data, () => { unread -= 1; });
    },
  };
}

describe("what goes into a pane while its paste waits", () => {
  it("goes at once when all output has been read", () => {
    const { wait, buffer, state } = pane();
    expect(wait.inTurn(buffer, () => { state.sent.push("paste"); return "taken"; })).toBe("taken");
    expect(wait.hold(() => {})).toBe(false);
  });

  it("decides the paste after the output, then lets in what waited, once and in order", async () => {
    const { wait, buffer, state, output } = pane();
    output("off");
    const end = wait.inTurn(buffer, () => { state.sent.push(`paste ${state.bracketed}`); return "taken"; });
    expect(wait.hold(() => state.sent.push("typed"))).toBe(true);
    const next = wait.inTurn(null, () => { state.sent.push("broadcast Return"); return true; });
    expect(state.sent).toEqual([]);
    await expect(end).resolves.toBe("taken");
    await expect(next).resolves.toBe(true);
    expect(state.sent).toEqual(["paste false", "typed", "broadcast Return"]);
    expect(wait.hold(() => {})).toBe(false);
  });

  it("keeps the order when a queued paste waits for newer output", async () => {
    const { wait, buffer, state, output } = pane();
    output("off");
    void wait.inTurn(buffer, () => state.sent.push("first"));
    void wait.inTurn(buffer, () => state.sent.push("second"));
    const last = wait.inTurn(null, () => state.sent.push("Return"));
    output("on");
    await last;
    expect(state.sent).toEqual(["first", "second", "Return"]);
    expect(wait.hold(() => {})).toBe(false);
  });

  it("keeps the place of a paste that is planned anew", async () => {
    const { wait, buffer, state, output } = pane();
    output("on");
    void wait.inTurn(buffer, () => wait.inTurn(buffer, () => state.sent.push("planned again")));
    await new Promise<void>((done) => wait.hold(() => { state.sent.push("Return"); done(); }));
    expect(state.sent).toEqual(["planned again", "Return"]);
  });

  it("reports a step that throws, and goes on reading output and letting input in", async () => {
    const { wait, buffer, state, failures, output } = pane();
    output("off");
    const end = wait.inTurn(buffer, () => { throw new Error("paste failed"); });
    wait.hold(() => { throw new Error("typing failed"); });
    const queued = wait.inTurn(null, () => { throw new Error("broadcast failed"); });
    const last = wait.inTurn(null, () => state.sent.push("Return"));
    await expect(end).rejects.toThrow("paste failed");
    await expect(queued).rejects.toThrow("broadcast failed");
    await last;
    expect(failures.map((error) => (error as Error).message)).toEqual(["paste failed", "typing failed", "broadcast failed"]);
    output("on");
    await new Promise<void>((done) => buffer.write("", done));
    expect(state.bracketed).toBe(true);
    expect(wait.hold(() => {})).toBe(false);
  });
});

/** The component cannot be mounted here: its ways into the shell are read from its source. */
describe("the ways into a pane go through the wait", () => {
  const session = readFileSync(new URL("../components/TerminalSession.svelte", import.meta.url), "utf8");
  const from = (start: string, end: string) => session.slice(session.indexOf(start), session.indexOf(end, session.indexOf(start)));

  it("holds broadcast input, typing, mouse reports and pastes", () => {
    expect(from("export function sendRawInput(", "return true;")).toContain("const sent = pasteWait.inTurn(");
    expect(from("created.onData(", "lifecycle?.write(data)")).toContain("if (pasteWait.hold(() => created.input(data, false))) return;");
    expect(from("created.onBinary(", "send();")).toContain("if (pasteWait.hold(send)) return;");
    expect(from("function pasteInto(", "\n  }\n")).toContain("pasteWait.inTurn(current,");
  });
});
