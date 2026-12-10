import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  formatPayloadBytes,
  getMcpInspectorRecent,
  getMcpInspectorStats,
  parseHighlightedSnippet,
  searchTranscriptFts,
} from "./searchInspector";

describe("insights/searchInspector — FTS5 search & MCP inspector IPCs", () => {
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

  it("invokes cmd_transcript_fts_search, cmd_mcp_inspector_recent, and cmd_mcp_inspector_stats", async () => {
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
      total_recorded: 2,
      retained: 2,
      error_count: 1,
      deadline_expired_count: 0,
      walk_incomplete_count: 0,
      truncated_count: 0,
      avg_latency_ms: 25,
      p95_latency_ms: 40,
      total_payload_bytes: 512,
      by_tool: {},
    });
    await getMcpInspectorStats();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_mcp_inspector_stats");
  });
});
