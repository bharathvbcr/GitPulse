import { describe, expect, it } from "vitest";
import { canContinueInTerminal, terminalHolding } from "./handoff";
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

  it("supports Codex tabs in terminalHolding, canContinueInTerminal, and terminalConversation while refusing ACP", async () => {
    const { terminalConversation } = await import("./handoff");
    const codexId = "thr_01J9CODEX_42";
    const codexTab = tab("cx", { launcher: "codex", label: "Codex", title: "Fix Codex" });
    const hostedMap = new Map([["pty-cx", { sessionId: codexId, repoPath: "/r", startDir: null, mode: "ask" as const }]]);

    expect(terminalHolding(codexId, [codexTab], (id) => hostedMap.get(id))?.key).toBe("cx");
    expect(canContinueInTerminal(record({ backend: "codex", conversationId: codexId }))).toEqual({ ok: true });
    expect(canContinueInTerminal(record({ backend: "acp", conversationId: "ses_1" })).ok).toBe(false);
    expect(terminalConversation("cx", [codexTab], (id) => hostedMap.get(id))).toEqual({
      tabKey: "cx",
      conversationId: codexId,
      cwd: "/r",
      mode: "ask",
      title: "Fix Codex",
      backend: "codex",
    });
  });
});
