// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Which agent a stored thread runs, and which records survive the bound. */
import { describe, expect, it } from "vitest";
import { backendOf, boundedRecords, readThreadRecords, THREADS_STORAGE_KEY, writeThreadRecords, type ThreadRecord } from "./threads";
import {
  canResumeConversation,
  canSwitchModeLive,
  canSwitchModelLive,
  conversationKeptBy,
  providerLabel,
  takesAttachments,
} from "./providers";
import type { MaviCapabilities } from "./types";

function box(raw?: unknown) {
  const map = new Map<string, string>();
  if (raw !== undefined) map.set(THREADS_STORAGE_KEY, JSON.stringify(raw));
  return { getItem: (k: string) => map.get(k) ?? null, setItem: (k: string, v: string) => void map.set(k, v), removeItem: (k: string) => void map.delete(k) } as unknown as Storage;
}
const rec = (key: string, at: number, extra: Partial<ThreadRecord> = {}): ThreadRecord => ({
  key, sessionId: null, title: key, target: { kind: "local", root: "/r" }, mode: "ask", model: null,
  conversationId: null, createdAt: 1, lastActivityAt: at, seenAt: 1, movedToTerminalAt: null, ...extra,
});

describe("a record's agent", () => {
  it("reads records from before the choice as Claude Code", () => {
    const [old] = readThreadRecords(box([rec("old", 1)]));
    expect(backendOf(old!)).toBe("claude");
    expect(old).not.toHaveProperty("backend");
  });

  it("round-trips the agent, its profile and the links between threads", () => {
    const storage = box();
    const stored = [
      rec("a", 3, { backend: "acp", launcherId: "goose", parentKey: "p", delegationId: "d1" }),
      rec("b", 2, { backend: "codex", handedOffFrom: "x", handedOffTo: "y" }),
    ];
    writeThreadRecords(storage, stored);
    expect(readThreadRecords(storage)).toEqual(stored);
  });

  it("drops a record whose agent it does not know instead of resuming it as another", () => {
    expect(readThreadRecords(box([{ ...rec("new", 1), backend: "someday" }, rec("ok", 1)])).map((r) => r.key)).toEqual(["ok"]);
  });

  it("names agents, and says what keeps each one's conversation", () => {
    expect(providerLabel("acp", "goose", [{ id: "goose", label: "Goose" }])).toBe("Goose");
    expect(providerLabel("acp", "removed", [])).toBe("removed");
    expect(conversationKeptBy({ backend: "codex", conversationId: "t-1" })).not.toContain("Claude");
    expect(conversationKeptBy({ backend: "acp", conversationId: null })).toContain("no conversation");
    expect(
      conversationKeptBy({
        backend: "acp",
        conversationId: "acp-sess-1",
        capabilities: {
          attachments: true,
          image_attachments: true,
          live_mode: true,
          live_model: true,
          resume: true,
        },
      }),
    ).toContain("acp-sess-1");
    expect(conversationKeptBy({ conversationId: "u" })).toContain("terminal with its id u");
  });

  it("gates attachments, resume, and live switches by backend defaults and advertised capabilities", () => {
    expect(takesAttachments("claude")).toBe(true);
    expect(takesAttachments("codex")).toBe(true);
    expect(takesAttachments("acp")).toBe(true);
    expect(takesAttachments("manvi")).toBe(false);

    expect(canResumeConversation("claude")).toBe(true);
    expect(canResumeConversation("codex")).toBe(true);
    expect(canResumeConversation("acp")).toBe(false);
    expect(canResumeConversation("manvi")).toBe(false);

    expect(canSwitchModeLive("claude")).toBe(true);
    expect(canSwitchModeLive("codex")).toBe(true);
    expect(canSwitchModeLive("acp")).toBe(false);
    expect(canSwitchModelLive("codex")).toBe(true);
    expect(canSwitchModelLive("acp")).toBe(false);

    const capableAcp: MaviCapabilities = {
      attachments: true,
      image_attachments: true,
      live_mode: true,
      live_model: true,
      resume: true,
      available_models: ["acp-pro"],
      available_modes: ["code", "ask"],
    };
    expect(canResumeConversation("acp", capableAcp)).toBe(true);
    expect(canSwitchModeLive("acp", capableAcp)).toBe(true);
    expect(canSwitchModelLive("acp", capableAcp)).toBe(true);
    expect(takesAttachments("acp", capableAcp)).toBe(true);

    const limitedAcp: MaviCapabilities = {
      attachments: false,
      image_attachments: false,
      live_mode: false,
      live_model: false,
      resume: false,
    };
    expect(canResumeConversation("acp", limitedAcp)).toBe(false);
    expect(canSwitchModeLive("acp", limitedAcp)).toBe(false);
    expect(canSwitchModelLive("acp", limitedAcp)).toBe(false);
    expect(takesAttachments("acp", limitedAcp)).toBe(false);

    // Persists ACP capabilities across reload so stopped threads remember loadSession support.
    const storage = box();
    const stored = [rec("acp-cap", 5, { backend: "acp", launcherId: "goose", conversationId: "sess-42", capabilities: capableAcp })];
    writeThreadRecords(storage, stored);
    expect(readThreadRecords(storage)).toEqual(stored);
  });
});

describe("boundedRecords", () => {
  it("never keeps a parent while dropping its children, nor the reverse", () => {
    const records = [
      rec("parent", 100),
      rec("child-old", 1, { parentKey: "parent" }),
      ...Array.from({ length: 5 }, (_, i) => rec(`n${i}`, 50 + i)),
    ];
    const kept = boundedRecords(records, 4).map((r) => r.key);
    expect(kept).toEqual(["parent", "n4", "n3", "child-old"]);
    // An active child keeps the parent that explains it.
    const family = [rec("p", 1), rec("c", 99, { parentKey: "p" }), rec("x", 50), rec("y", 40)];
    expect(boundedRecords(family, 3).map((r) => r.key)).toEqual(["c", "x", "p"]);
  });

  it("trims a family larger than the bound from its oldest children, never its parent", () => {
    const family = [rec("p", 1), ...Array.from({ length: 5 }, (_, i) => rec(`c${i}`, 10 + i, { parentKey: "p" }))];
    expect(boundedRecords(family, 3).map((r) => r.key)).toEqual(["c4", "c3", "p"]);
  });
});
