// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { searchable, searchMessages, searchSaved, searchTimeline } from "./messageSearch";
import { applyAll, emptyThread } from "./reduce";
import type { ThreadRecord } from "./threads";
import type { MaviMessageHit, MaviSearchSessionsRequest, MaviSessionSearchHit } from "./types";

const line = (value: object) => JSON.stringify(value);
const said = (text: string, turn: number, at: number) => line({ type: "mavi_user", text, turn, at });
const answered = (id: string, content: object[]) => line({ type: "assistant", message: { id, content } });

const rec = (key: string, extra: Partial<ThreadRecord> = {}): ThreadRecord => ({
  key,
  sessionId: null,
  title: key,
  target: { kind: "local", root: `/repo/${key}` },
  mode: "ask",
  model: null,
  conversationId: `id-${key}`,
  createdAt: 1,
  lastActivityAt: 1,
  seenAt: 1,
  movedToTerminalAt: null,
  ...extra,
});

const hit = (key: string, at: number): MaviMessageHit => ({ key, turn: 1, role: "user", at, before: "", matched: "x", after: "" });

describe("a loaded timeline", () => {
  const timeline = applyAll(emptyThread(), [
    said("Why (a+b)\nfails?", 1, 10),
    answered("m1", [
      { type: "thinking", thinking: "maybe (a+b)" },
      { type: "text", text: "Because (A+B) is null." },
      { type: "tool_use", id: "t", name: "Bash", input: { command: "echo (a+b)" } },
    ]),
  ]);

  it("gives what was written and answered, as text on one line", () => {
    const hits = searchTimeline("k", timeline, " (a+b) ");
    expect(hits).toEqual([
      { key: "k", turn: 1, role: "assistant", at: 10, before: "Because ", matched: "(A+B)", after: " is null." },
      { key: "k", turn: 1, role: "user", at: 10, before: "Why ", matched: "(a+b)", after: " fails?" },
    ]);
  });

  it("gives the three newest hits and never cuts a character", () => {
    const many = applyAll(emptyThread(), [1, 2, 3, 4, 5].map((n) => said(`${"😀".repeat(100)}x${"😀".repeat(100)}`, n, n)));
    const hits = searchTimeline("k", many, "x");
    expect(hits.map((h) => h.turn)).toEqual([5, 4, 3]);
    expect(hits[0]!.before).toBe("😀".repeat(70));
    expect(hits[0]!.after).toBe("😀".repeat(70));
  });
});

describe("every thread", () => {
  it("asks the host only for local Claude Code threads that are not loaded", async () => {
    const timeline = applyAll(emptyThread(), [said("x", 1, 5)]);
    const ask = vi.fn(async () => ({ hits: [hit("saved", 9)], searched: 1, unread: [{ key: "gone", reason: "No." }], partial: false }));
    const result = await searchMessages(
      " x ",
      [
        rec("loaded", { backend: "codex" }),
        rec("saved", { lastActivityAt: 2 }),
        rec("gone"),
        rec("remote", { target: { kind: "ssh", host: "box", dir: "~" } }),
        rec("codex", { backend: "codex" }),
        rec("new", { conversationId: null }),
      ],
      (key) => (key === "loaded" ? timeline : null),
      ask,
    );
    expect(ask).toHaveBeenCalledExactlyOnceWith({
      query: "x",
      threads: [
        { key: "saved", repoPath: "/repo/saved", conversationId: "id-saved" },
        { key: "gone", repoPath: "/repo/gone", conversationId: "id-gone" },
      ],
    });
    expect(result.hits.map((h) => h.key)).toEqual(["saved", "loaded"]);
    expect(result).toMatchObject({ skipped: 4, partial: false });
  });

  it("asks nothing when every thread is loaded, and says when the list was cut", async () => {
    const ask = vi.fn(async (_request: { threads: readonly unknown[] }) => ({ hits: [], searched: 0, unread: [], partial: false }));
    await searchMessages("x", [rec("a")], () => emptyThread(), ask);
    expect(ask).not.toHaveBeenCalled();
    const result = await searchMessages("x", Array.from({ length: 61 }, (_, i) => rec(`t${i}`)), () => null, ask);
    expect(ask.mock.calls[0]![0].threads).toHaveLength(60);
    expect(result.partial).toBe(true);
  });

  it("leaves out saved sessions that are threads here, which were searched as such", async () => {
    const hit = (resumeId: string, backend: "claude" | "codex"): MaviSessionSearchHit => ({
      resumeId, backend, repoRoot: "/repo/a", title: "T", sourcePath: resumeId, updatedAtMs: 1, turnCount: 1, model: null, snippet: "[[x]]", score: 1,
    });
    const ask = vi.fn(async (_request: MaviSearchSessionsRequest) => [hit("ID-A", "claude"), hit("id-a", "codex"), hit("new", "claude")]);
    const found = await searchSaved(" x ", "/repo/a", [rec("a")], ask);
    expect(ask).toHaveBeenCalledExactlyOnceWith({ query: "x", repoPath: "/repo/a" });
    expect(found.map((h) => [h.backend, h.resumeId])).toEqual([["codex", "id-a"], ["claude", "new"]]);
  });

  it("needs two characters and takes at most 200", () => {
    expect([" a ", "ab", "a".repeat(200), "a".repeat(201)].map(searchable)).toEqual([false, true, true, false]);
  });
});
