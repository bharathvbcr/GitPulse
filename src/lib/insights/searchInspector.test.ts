import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  formatPayloadBytes,
  getMcpInspectorRecent,
  getMcpInspectorStats,
  getSessionReplayTimeline,
  parseHighlightedSnippet,
  searchTranscriptFts,
} from "./searchInspector";

describe("insights/searchInspector — FTS5 search, session replay & MCP inspector IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("parses highlighted snippets safely without HTML injection", () => {
    expect(parseHighlightedSnippet("touched <mark>auth.rs</mark> for [[token]] fix")).toEqual([
      { text: "touched ", highlighted: false },
      { text: "auth.rs", highlighted: true },
      { text: " for ", highlighted: false },
      { text: "token", highlighted: true },
      { text: " fix", highlighted: false },
    ]);
    expect(formatPayloadBytes(2048)).toBe("2.0 KiB");
  });

  it("invokes cmd_transcript_fts_search, cmd_mcp_inspector_recent, cmd_mcp_inspector_stats, and cmd_session_replay_timeline", async () => {
    invokeMock.mockResolvedValueOnce([]);
    await searchTranscriptFts("/repo", "auth.rs", 20);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_transcript_fts_search", {
      repoPath: "/repo",
      query: "auth.rs",
      limit: 20,
    });

    invokeMock.mockResolvedValueOnce({ total_recorded: 0, error_count: 0, truncated_count: 0, entries: [] });
    await getMcpInspectorRecent(" devmap_impact ", 50);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_mcp_inspector_recent", {
      toolFilter: "devmap_impact",
      limit: 50,
    });

    invokeMock.mockResolvedValueOnce({
      live: {
        total_recorded: 5,
        retained: 5,
        error_count: 1,
        deadline_expired_count: 1,
        walk_incomplete_count: 0,
        truncated_count: 0,
        avg_latency_ms: 20,
        p95_latency_ms: 45,
        total_payload_bytes: 1024,
        by_tool: {},
      },
      historical: [],
    });
    await getMcpInspectorStats("/repo", "sess-1", 15);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_mcp_inspector_stats", {
      repoPath: "/repo",
      sessionId: "sess-1",
      limit: 15,
    });

    invokeMock.mockResolvedValueOnce({
      session_id: "sess-1",
      run_id: "run-1",
      terminal_session_id: "term-1",
      events: [],
      next_cursor: null,
      total_estimated: 0,
      truncated: false,
      partial_index: false,
      banners: [],
      linked_refs: [],
      terminal_status: "present",
    });
    await getSessionReplayTimeline({
      repoPath: "/repo",
      sessionId: "sess-1",
      cursor: "offset:60",
      limit: 100,
      sources: ["turn", "ledger"],
      mcpFlagFilter: "deadline_expired",
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_session_replay_timeline", {
      repoPath: "/repo",
      sessionId: "sess-1",
      runId: null,
      cursor: "offset:60",
      limit: 100,
      sources: ["turn", "ledger"],
      mcpFlagFilter: "deadline_expired",
    });
  });
});
