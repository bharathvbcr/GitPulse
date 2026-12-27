// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { groupDiscoveredSessions, parseSnippetParts, railGroups } from "./rail";
import type { ThreadRecord, ThreadStatus } from "./threads";
import type { MaviDiscoveredSession } from "./types";

const rec = (key: string, root: string, at: number, parentKey?: string): ThreadRecord => ({
  key, sessionId: null, title: `Thread ${key}`, target: { kind: "local", root }, mode: "ask", model: null,
  conversationId: null, createdAt: 1, lastActivityAt: at, seenAt: 1, movedToTerminalAt: null, ...(parentKey ? { parentKey } : {}),
});
const records = [
  rec("p", "/code/app", 10),
  rec("q", "/code/app", 20),
  rec("c1", "/code/app-mavi-tests", 5, "p"),
  rec("c2", "/code/app-mavi-docs", 6, "p"),
  rec("lost", "/code/app-mavi-old", 1, "gone"),
];
const keys = (groups: ReturnType<typeof railGroups>) => groups.map((g) => [g.label, g.rows.map((r) => (r.child ? "  " : "") + r.record.key)]);

describe("railGroups", () => {
  it("lists children under their parent, whatever their worktree's folder is called", () => {
    expect(keys(railGroups(records, () => "idle"))).toEqual([
      ["app", ["q", "p", "  c2", "  c1"]],
      ["app-mavi-old", ["lost"]],
    ]);
  });

  it("raises the whole family when a child needs the person", () => {
    const status = (r: ThreadRecord): ThreadStatus => (r.key === "c1" ? "needs_you" : "idle");
    expect(keys(railGroups(records, status))[0]).toEqual(["app", ["p", "  c1", "  c2", "q"]]);
  });

  it("keeps a matching child's parent in view while filtering", () => {
    expect(keys(railGroups(records, () => "idle", "c1"))).toEqual([["app", ["p", "  c1"]]]);
    expect(railGroups(records, () => "idle", "nothing here")).toEqual([]);
  });
});

describe("discovered CLI sessions and FTS5 snippets", () => {
  const ext = (overrides: Partial<MaviDiscoveredSession>): MaviDiscoveredSession => ({
    resumeId: "11111111-2222-3333-4444-555555555555",
    backend: "claude",
    repoRoot: "/code/payments",
    title: "Fix stripe webhook",
    sourcePath: "/home/.claude/projects/-code-payments/11111111.jsonl",
    updatedAtMs: 100,
    turnCount: 3,
    model: "claude-sonnet-4-6",
    launcherId: null,
    ...overrides,
  });

  it("groups discovered sessions by repository and omits sessions already tracked in Mavi", () => {
    const existing = [
      rec("tracked", "/code/payments", 50),
    ];
    existing[0]!.conversationId = "11111111-2222-3333-4444-555555555555";
    const discovered: MaviDiscoveredSession[] = [
      ext({ resumeId: "11111111-2222-3333-4444-555555555555", sourcePath: "/a.jsonl", updatedAtMs: 500 }),
      ext({ resumeId: "codex-rollout-1", backend: "codex", repoRoot: "/code/payments", title: "Retry backoff", sourcePath: "/b.jsonl", updatedAtMs: 300 }),
      ext({ resumeId: "manvi-sess-01", backend: "acp", launcherId: "manvi", repoRoot: "/code/search", title: "Tune BM25", sourcePath: "/c.jsonl", updatedAtMs: 400 }),
    ];
    const grouped = groupDiscoveredSessions(discovered, existing);
    expect(grouped.map((g) => [g.label, g.sessions.map((s) => s.resumeId)])).toEqual([
      ["search", ["manvi-sess-01"]],
      ["payments", ["codex-rollout-1"]],
    ]);
    expect(groupDiscoveredSessions(discovered, existing, "bm25").map((g) => g.label)).toEqual(["search"]);
  });

  it("splits FTS5 [[...]] markers into plain and highlighted snippet segments", () => {
    expect(parseSnippetParts("Fixed [[HMAC]] verification in [[webhook]] handler")).toEqual([
      { text: "Fixed ", hit: false },
      { text: "HMAC", hit: true },
      { text: " verification in ", hit: false },
      { text: "webhook", hit: true },
      { text: " handler", hit: false },
    ]);
    expect(parseSnippetParts("")).toEqual([]);
  });
});
