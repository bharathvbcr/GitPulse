// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { canContinueInTerminal, canRestartAgent, restartAgent, terminalHolding } from "./handoff";
import { maviStore } from "./store.svelte";
import type { ThreadRecord } from "./threads";
import type { TerminalSessionRecord } from "../terminal/sessionRegistry";

const UUID = "0d235a3d-03cf-44a9-ad04-effb59321456";

const tab = (key: string, extra: Partial<TerminalSessionRecord> = {}): TerminalSessionRecord => ({
  key,
  repoPath: "/r",
  label: "Claude",
  launcher: "claude",
  status: "running",
  sessionId: `pty-${key}`,
  close: async () => {},
  ...extra,
});

const record = (extra: Partial<ThreadRecord> = {}): ThreadRecord => ({
  key: "k",
  sessionId: null,
  title: "t",
  target: { kind: "local", root: "/r" },
  mode: "ask",
  model: null,
  conversationId: UUID,
  createdAt: 0,
  lastActivityAt: 0,
  seenAt: 0,
  movedToTerminalAt: null,
  ...extra,
});

describe("terminalHolding", () => {
  it("finds the live Claude tab running a conversation, by its hosted record", () => {
    const hosted = new Map([["pty-b", { sessionId: UUID.toUpperCase() }]]);
    const tabs = [tab("a"), tab("b"), tab("c", { launcher: "shell", sessionId: "pty-c" })];
    expect(terminalHolding(UUID, tabs, (id) => hosted.get(id))?.key).toBe("b");
  });

  it("ignores tabs that have not spawned, shells, and other conversations", () => {
    const hosted = new Map([["pty-a", { sessionId: "11111111-1111-4111-8111-111111111111" }]]);
    const tabs = [tab("a"), tab("b", { sessionId: undefined })];
    expect(terminalHolding(UUID, tabs, (id) => hosted.get(id))).toBeNull();
  });
});

describe("canContinueInTerminal", () => {
  it("offers the move only for a local thread with a saved conversation that is not already moved", () => {
    expect(canContinueInTerminal(record())).toEqual({ ok: true });
    expect(canContinueInTerminal(record({ target: { kind: "ssh", host: "h", dir: "~" } })).ok).toBe(false);
    expect(canContinueInTerminal(record({ conversationId: null })).ok).toBe(false);
    expect(canContinueInTerminal(record({ movedToTerminalAt: 1 })).ok).toBe(false);
  });
});

describe("restartAgent", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    maviStore.records = [];
    maviStore.queues = {};
  });

  const phase = (value: string) =>
    vi.spyOn(maviStore, "summaryOf").mockReturnValue({ phase: value } as ReturnType<typeof maviStore.summaryOf>);

  it("never confirms Bypass mode for the person, and stops nothing then", async () => {
    maviStore.records = [record({ mode: "bypass" })];
    phase("idle");
    const stop = vi.spyOn(maviStore, "stop").mockResolvedValue();
    const resume = vi.spyOn(maviStore, "resume").mockResolvedValue();
    expect((await restartAgent("k")).ok).toBe(false);
    expect(stop).not.toHaveBeenCalled();
    expect(resume).not.toHaveBeenCalled();
  });

  it("waits for a running turn, queued messages and another backend's thread", () => {
    phase("working");
    expect(canRestartAgent(record()).ok).toBe(false);
    phase("idle");
    expect(canRestartAgent(record())).toEqual({ ok: true });
    expect(canRestartAgent(record({ backend: "codex" })).ok).toBe(false);
    maviStore.queues = { k: [{}] } as unknown as typeof maviStore.queues;
    expect(canRestartAgent(record()).ok).toBe(false);
  });

  it("resumes only once the old agent has ended", async () => {
    maviStore.records = [record()];
    phase("idle");
    vi.spyOn(maviStore, "stop").mockResolvedValue();
    const resume = vi.spyOn(maviStore, "resume").mockResolvedValue();
    const ended = vi.spyOn(maviStore, "waitForEnd").mockResolvedValue(false);
    expect((await restartAgent("k")).ok).toBe(false);
    expect(resume).not.toHaveBeenCalled();
    ended.mockResolvedValue(true);
    expect(await restartAgent("k")).toEqual({ ok: true });
    expect(resume).toHaveBeenCalledWith("k", false);
  });
});

describe("terminalConversation", () => {
  const hosted = (startDir: string | null, mode: "ask" | "edit" | "bypass" | null = "edit") => () => ({ sessionId: UUID.toUpperCase(), repoPath: "/r", startDir, mode });

  it("reads the conversation, where it ran, and its mode before anything ends", async () => {
    const { terminalConversation } = await import("./handoff");
    expect(terminalConversation("a", [tab("a", { title: "Fix CI" })], hosted(null))).toEqual({
      tabKey: "a",
      conversationId: UUID,
      cwd: "/r",
      mode: "edit",
      title: "Fix CI",
    });
    expect(terminalConversation("a", [tab("a")], hosted("pkg/web"))).toMatchObject({ cwd: "/r/pkg/web" });
  });

  it("refuses shells, unknown tabs and unidentified conversations", async () => {
    const { terminalConversation } = await import("./handoff");
    expect(terminalConversation("x", [tab("a")], hosted(null))).toHaveProperty("reason");
    expect(terminalConversation("a", [tab("a", { launcher: "shell" })], hosted(null))).toHaveProperty("reason");
    expect(terminalConversation("a", [tab("a")], () => undefined)).toHaveProperty("reason");
  });

  it("does not count an ended tab as holding the conversation", () => {
    const map = new Map([["pty-a", { sessionId: UUID }]]);
    expect(terminalHolding(UUID, [tab("a", { status: "exited" })], (id) => map.get(id))).toBeNull();
  });
});
