import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  checkpointIdFromDocId,
  filterHitsBySourceKind,
  formatPayloadBytes,
  getMcpInspectorRecent,
  getMcpInspectorStats,
  parseHighlightedSnippet,
  relativeFilePathForRepo,
  searchTranscriptFts,
  searchTranscriptFtsAcrossRepos,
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

  it("invokes cmd_transcript_fts_search and cmd_mcp_inspector_recent", async () => {
    invokeMock.mockResolvedValueOnce({
      hits: [],
      anchor_path: "/repo",
      backfill_pending: false,
    });
    const res = await searchTranscriptFts("/repo", "auth.rs", 20);
    expect(res).toEqual({ hits: [], anchor_path: "/repo", backfill_pending: false });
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
      total_recorded: 0,
      retained: 0,
      error_count: 0,
      deadline_expired_count: 0,
      walk_incomplete_count: 0,
      truncated_count: 0,
      avg_latency_ms: 0,
      p95_latency_ms: 0,
      total_payload_bytes: 0,
      by_tool: {},
    });
    await getMcpInspectorStats();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_mcp_inspector_stats");
  });

  it("deduplicates multi-repo searches by family and resolved anchor_path", async () => {
    invokeMock
      .mockResolvedValueOnce({
        anchor_path: "/repos/app",
        backfill_pending: true,
        hits: [
          {
            doc_id: "ledger:1",
            source_kind: "transcript",
            session_id: "term-1-1",
            file_path: "src/auth.rs",
            timestamp: "2026-12-01T10:00:00Z",
            snippet: "edited [[auth.rs]]",
            score: 4.2,
          },
        ],
      })
      .mockResolvedValueOnce({
        anchor_path: "/repos/app",
        backfill_pending: false,
        hits: [
          {
            doc_id: "ledger:1",
            source_kind: "transcript",
            session_id: "term-1-1",
            file_path: "src/auth.rs",
            timestamp: "2026-12-01T10:00:00Z",
            snippet: "edited [[auth.rs]]",
            score: 4.2,
          },
        ],
      })
      .mockResolvedValueOnce({
        anchor_path: "/repos/other",
        backfill_pending: false,
        hits: [
          {
            doc_id: "turn:1700000001",
            source_kind: "turn_checkpoint",
            session_id: "sess-2",
            file_path: "src/retry.rs",
            timestamp: "2026-12-01T11:00:00Z",
            snippet: "checkpoint [[retry]]",
            score: 6.1,
          },
        ],
      });

    const result = await searchTranscriptFtsAcrossRepos(
      [
        { path: "/repos/app", label: "app", family: "fam-app" },
        // Same family as /repos/app -> skipped before IPC
        { path: "/repos/app-wt-a", label: "app-wt-a", family: "fam-app" },
        // Unknown family, resolves to same anchor_path -> deduplicated on merge
        { path: "/repos/app-wt-b", label: "app-wt-b", family: null },
        { path: "/repos/other", label: "other", family: "fam-other" },
      ],
      "auth.rs OR retry",
      10,
    );

    expect(invokeMock).toHaveBeenCalledTimes(3);
    expect(result.backfillPending).toBe(true);
    expect(result.searchedAnchors).toEqual(["/repos/app", "/repos/other"]);
    expect(result.hits.map((h) => h.doc_id)).toEqual(["turn:1700000001", "ledger:1"]);
    expect(filterHitsBySourceKind(result.hits, "turn_checkpoint")).toHaveLength(1);
    expect(filterHitsBySourceKind(result.hits, "transcript")).toHaveLength(1);
    expect(filterHitsBySourceKind(result.hits, "ledger")).toHaveLength(0);
    expect(checkpointIdFromDocId("turn:1700000001")).toBe("1700000001");
    expect(checkpointIdFromDocId("ledger:1")).toBeNull();
    expect(relativeFilePathForRepo("/repos/app", "/repos/app/src/auth.rs")).toBe("src/auth.rs");
    expect(relativeFilePathForRepo("/repos/app", "src/auth.rs")).toBe("src/auth.rs");
  });
});
