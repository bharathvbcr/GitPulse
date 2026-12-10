import { beforeEach, describe, expect, it, vi } from "vitest";
import type { LedgerEvent } from "../ledger/types";
import {
  ALL_NON_STANDARD_NAMESPACES,
  fetchActionLogPage,
  formatByteSize,
  formatRelativeAge,
  groupEventsBySession,
  listPastTranscripts,
  listSavedTranscripts,
  mergeActionLogPages,
  readPastTranscript,
} from "./client";
import { agentHistoryNav, openConversationInHistory } from "./navigation";
import { get } from "svelte/store";

const invokeMock = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

function makeEvent(overrides: Partial<LedgerEvent> & { id: number }): LedgerEvent {
  return {
    ulid: `01H${overrides.id}`,
    ts_utc: `2026-12-10T10:00:${String(overrides.id % 60).padStart(2, "0")}Z`,
    schema_version: 1,
    repo_path: "/tmp/repo",
    worktree_path: null,
    actor_kind: "agent",
    actor_id: "claude",
    session_id: "sess-1",
    task_id: null,
    action: "tool_edit",
    object: "src/main.rs",
    argv_json: null,
    outcome: "ok",
    verdict_json: null,
    before_ref: null,
    after_ref: null,
    duration_ms: 12,
    detail_json: null,
    ...overrides,
  };
}

describe("agentHistory client & projections", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("invokes read-only terminal transcript listing", async () => {
    invokeMock.mockResolvedValueOnce({ available: true, reason: null, truncated: false, entries: [] });
    const res = await listSavedTranscripts();
    expect(invokeMock).toHaveBeenCalledWith("cmd_terminal_transcripts_list");
    expect(res.available).toBe(true);
  });

  it("invokes cmd_ledger_tail with before cursor, session filter, and action filter", async () => {
    invokeMock.mockResolvedValueOnce([]);
    await fetchActionLogPage({
      repoPath: "/tmp/repo",
      before: 420,
      limit: 200,
      sessionId: "sess-alpha",
      action: "git_commit",
    });
    expect(invokeMock).toHaveBeenCalledWith("cmd_ledger_tail", {
      repoPath: "/tmp/repo",
      cursor: 0,
      limit: 200,
      newest: true,
      sessionIds: ["sess-alpha"],
      action: "git_commit",
      before: 420,
    });
  });

  it("invokes read-only MAVI transcript listing and reading", async () => {
    invokeMock.mockResolvedValueOnce({ entries: [], truncated: false, warnings: [] });
    await listPastTranscripts("/tmp/repo");
    expect(invokeMock).toHaveBeenCalledWith("cmd_mavi_transcript_list", { repoPath: "/tmp/repo" });

    invokeMock.mockResolvedValueOnce({
      session_id: "abc",
      source: "claude",
      found: true,
      in_checkout_project: true,
      truncated: false,
      bytes: 120,
      total_lines: 3,
      entries: [],
      notice: null,
    });
    await readPastTranscript("/tmp/repo", "abc", "claude");
    expect(invokeMock).toHaveBeenCalledWith("cmd_mavi_transcript_read", {
      repoPath: "/tmp/repo",
      sessionId: "abc",
      source: "claude",
    });
  });

  it("merges paginated ledger pages beyond 200 rows without duplicates", () => {
    const page1 = Array.from({ length: 200 }, (_, i) => makeEvent({ id: 400 - i }));
    const page2 = Array.from({ length: 150 }, (_, i) => makeEvent({ id: 205 - i }));
    const merged = mergeActionLogPages(page1, page2);
    expect(merged.length).toBe(345);
    expect(merged[0].id).toBe(400);
    expect(merged[merged.length - 1].id).toBe(56);
  });

  it("groups ledger rows by session sorted by newest event id", () => {
    const events = [
      makeEvent({ id: 10, session_id: "sess-a", outcome: "ok" }),
      makeEvent({ id: 25, session_id: "sess-b", outcome: "failed" }),
      makeEvent({ id: 15, session_id: "sess-a", outcome: "blocked" }),
      makeEvent({ id: 5, session_id: null, outcome: "ok" }),
    ];
    const groups = groupEventsBySession(events);
    expect(groups.map((g) => g.sessionId)).toEqual(["sess-b", "sess-a", "Unassigned session"]);
    expect(groups[0].errorCount).toBe(1);
    expect(groups[1].events.map((e) => e.id)).toEqual([15, 10]);
    expect(groups[2].unassigned).toBe(true);
  });

  it("lists all five non-standard ref namespaces", () => {
    expect(ALL_NON_STANDARD_NAMESPACES).toEqual([
      "refs/backup",
      "refs/codex",
      "refs/gitpulse",
      "refs/integration",
      "refs/rewrite",
    ]);
  });

  it("formats byte sizes and relative ages cleanly", () => {
    expect(formatByteSize(512)).toBe("512 B");
    expect(formatByteSize(2048)).toBe("2.0 KiB");
    expect(formatByteSize(2 * 1024 * 1024)).toBe("2.0 MiB");
    expect(formatRelativeAge(45)).toBe("45s ago");
    expect(formatRelativeAge(180)).toBe("3m ago");
    expect(formatRelativeAge(7200)).toBe("2h ago");
    expect(formatRelativeAge(172800)).toBe("2d ago");
    expect(formatRelativeAge(null)).toBe("Unknown age");
  });

  it("updates agentHistoryNav when deep-linking from an FTS5 hit", () => {
    openConversationInHistory("session-xyz", "codex_transcript");
    const nav = get(agentHistoryNav);
    expect(nav.category).toBe("conversations");
    expect(nav.conversationSessionId).toBe("session-xyz");
    expect(nav.conversationSource).toBe("codex");
  });
});
