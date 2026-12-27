// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { ApprovalTicket, SignedApprovalDecision } from "../src/protocol/types";
import {
  PTY_GAP_MARKER,
  PTY_MAX_COLUMNS,
  PTY_MAX_LINES,
  PtyTextBuffer,
} from "../src/state/ptyTextBuffer";
import { bindConnectionToAppState } from "../src/state/appLifecycle";
import { PendingDenials, type DenialLinkState } from "../src/state/pendingDenials";

const b64 = (text: string | Buffer) => Buffer.from(text as string).toString("base64");
function shown(...chunks: Array<string | Buffer>): string {
  const buffer = new PtyTextBuffer();
  for (const chunk of chunks) buffer.push(b64(chunk));
  return buffer.text();
}

describe("PtyTextBuffer", () => {
  it("gives the same text however the stream is cut", () => {
    const stream = Buffer.from(
      "\x1b]0;title\x07\x1b[1;32m╭─ ✳ Working…\x1b[0m\r\n│ 日本語 🚀\x1b[K\r\n50%\r100%\r\n\x1b]52;c;c2VjcmV0\x1b\\done",
    );
    const whole = shown(stream);
    expect(whole).toBe("╭─ ✳ Working…\n│ 日本語 🚀\n100%\ndone");
    for (let size = 1; size <= 9; size += 1) {
      const parts: Buffer[] = [];
      for (let i = 0; i < stream.length; i += size) parts.push(stream.subarray(i, i + size));
      expect(shown(...parts), `cut every ${size} bytes`).toBe(whole);
    }
  });

  it("stays bounded under a flood, with and without newlines", () => {
    const buffer = new PtyTextBuffer();
    for (let i = 0; i < 2_000; i += 1) buffer.push(b64(`line ${i}\n`.repeat(50)));
    expect(buffer.text().split("\n").length).toBeLessThanOrEqual(PTY_MAX_LINES * 2);
    expect(buffer.text()).toContain("line 1999");
    const endless = new PtyTextBuffer();
    for (let i = 0; i < 200; i += 1) endless.push(b64("x".repeat(1_000)));
    expect(endless.text().length).toBeLessThanOrEqual(PTY_MAX_COLUMNS);
  });

  it("marks a hole, and does not glue the halves of a cut sequence across it", () => {
    const buffer = new PtyTextBuffer();
    buffer.push(b64("before\x1b[3"));
    buffer.markGap();
    buffer.push(b64("1mafter"));
    expect(buffer.text()).toBe(`before\n${PTY_GAP_MARKER}\n1mafter`);
    buffer.push("%%% not base64 %%%");
    expect(buffer.text().split(PTY_GAP_MARKER)).toHaveLength(3);
  });

  it("starts clean for a full-screen program and a cleared screen", () => {
    expect(shown("old\r\n\x1b[?1049hnew")).toBe("new");
    expect(shown("old\r\n\x1b[2J\x1b[Hnew")).toBe("new");
  });
});

describe("bindConnectionToAppState", () => {
  it("hangs up in the background, stays up for a prompt, and dials again in front", () => {
    let listener: (s: string) => void = () => {};
    const remove = vi.fn();
    const client = { connect: vi.fn(), disconnect: vi.fn() };
    const stop = bindConnectionToAppState(client, {
      currentState: undefined,
      addEventListener: (_type, fn) => {
        listener = fn;
        return { remove };
      },
    });
    expect(client.connect).not.toHaveBeenCalled();
    listener("active");
    expect(client.connect).toHaveBeenCalledTimes(1);
    // Face ID and the notification shade report "inactive".
    listener("inactive");
    expect(client.disconnect).not.toHaveBeenCalled();
    listener("background");
    expect(client.disconnect).toHaveBeenCalledTimes(1);
    stop();
    expect(remove).toHaveBeenCalled();
    expect(client.disconnect).toHaveBeenCalledTimes(2);
  });
});

describe("PendingDenials", () => {
  const ticket = {
    ticket_id: "t1",
    host_id: "mac-1",
    input_sha256: "b".repeat(64),
    expires_at: 99,
  } as ApprovalTicket;
  const online = (tickets: ApprovalTicket[]): DenialLinkState => ({
    connectionState: "connected",
    resyncing: false,
    openTickets: tickets,
  });
  const actions = () => ({
    sign: vi.fn(async (r: unknown) => r as SignedApprovalDecision),
    submit: vi.fn(),
    report: vi.fn(),
    forget: vi.fn(),
  });

  it("waits for a fresh snapshot, then signs what the host's ticket says", async () => {
    const denials = new PendingDenials();
    const act = actions();
    denials.add({ ticket_id: "t1", decision: "deny_and_interrupt" });
    denials.add({ ticket_id: "t1", decision: "deny" });
    await denials.drain(() => ({ ...online([]), connectionState: "disconnected" }), act);
    await denials.drain(() => ({ ...online([]), resyncing: true }), act);
    expect(denials.size).toBe(1);
    expect(act.report).not.toHaveBeenCalled();

    await denials.drain(() => online([ticket]), act);
    expect(act.sign).toHaveBeenCalledWith({
      host_id: "mac-1",
      ticket_id: "t1",
      input_sha256: "b".repeat(64),
      decision: "deny_and_interrupt",
      expires_at: 99,
    });
    expect(act.submit).toHaveBeenCalledTimes(1);
    expect(act.forget).toHaveBeenCalledWith("t1");
    expect(denials.size).toBe(0);
  });

  it("says so when the request closed or signing was refused, and goes on to the next", async () => {
    const denials = new PendingDenials();
    const act = actions();
    act.sign.mockRejectedValueOnce(new Error("cancelled"));
    denials.add({ ticket_id: "gone", decision: "deny" });
    denials.add({ ticket_id: "t1", decision: "deny" });
    denials.add({ ticket_id: "t2", decision: "deny" });
    await denials.drain(() => online([ticket, { ...ticket, ticket_id: "t2" }]), act);
    expect(act.report.mock.calls.map(([id]) => id)).toEqual(["gone", "t1"]);
    expect(act.submit).toHaveBeenCalledTimes(1);
  });

  it("shows one signing prompt at a time", async () => {
    const denials = new PendingDenials();
    const act = actions();
    denials.add({ ticket_id: "t1", decision: "deny" });
    await Promise.all([
      denials.drain(() => online([ticket]), act),
      denials.drain(() => online([ticket]), act),
    ]);
    expect(act.sign).toHaveBeenCalledTimes(1);
  });
});
