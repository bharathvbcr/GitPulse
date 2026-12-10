import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  checkpointIdFromHit,
  formatPayloadBytes,
  formatSyncFreshness,
  getMcpInspectorRecent,
  parseHighlightedSnippet,
  repoDisplayName,
  searchTranscriptFts,
  sourceKindLabel,
} from "./searchInspector";

describe("insights/searchInspector — Workspace FTS5 search & MCP inspector IPCs", () => {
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

  it("formats repository display names, source kinds, checkpoint ids, and sync freshness", () => {
    expect(repoDisplayName("/Users/dev/code/GitPulse/")).toBe("GitPulse");
    expect(sourceKindLabel("transcript")).toBe("Agent Transcript");
    expect(sourceKindLabel("terminal_transcript")).toBe("Terminal");
    expect(sourceKindLabel("turn_checkpoint")).toBe("Checkpoint");
    expect(
      checkpointIdFromHit({
        doc_id: "turn:/ws/repo:20261210-120000",
        source_kind: "turn_checkpoint",
      }),
    ).toBe("20261210-120000");
    expect(
      checkpointIdFromHit({
        doc_id: "ledger:/ws/repo:01ABC",
        source_kind: "ledger",
      }),
    ).toBeNull();
    expect(
      formatSyncFreshness({
        indexed_repos: ["/a", "/b"],
        total_docs: 42,
        last_synced_at: "2026-12-10T10:00:00Z",
        indexing: false,
      }),
    ).toBe("Synced · 2 repos · 42 docs");
    expect(
      formatSyncFreshness({
        indexed_repos: ["/a"],
        total_docs: 1,
        last_synced_at: null,
        indexing: true,
      }),
    ).toBe("Indexing… · 1 repo · 1 doc");
  });

  it("invokes cmd_transcript_fts_search with workspace filters and cmd_mcp_inspector_recent", async () => {
    invokeMock.mockResolvedValueOnce({
      hits: [],
      indexed_repos: ["/repo"],
      total_docs: 0,
      last_synced_at: null,
      indexing: false,
    });
    await searchTranscriptFts({
      repoPath: "/repo",
      repoAnchor: "/repo-anchor",
      sourceKind: "turn_checkpoint",
      query: 'file:auth.rs "retry loop"',
      limit: 20,
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_transcript_fts_search", {
      repoPath: "/repo",
      repoAnchor: "/repo-anchor",
      sourceKind: "turn_checkpoint",
      query: 'file:auth.rs "retry loop"',
      limit: 20,
    });

    invokeMock.mockResolvedValueOnce({
      total_recorded: 0,
      error_count: 0,
      truncated_count: 0,
      entries: [],
    });
    await getMcpInspectorRecent(" devmap_impact ", 50);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_mcp_inspector_recent", {
      toolFilter: "devmap_impact",
      limit: 50,
    });
  });
});
