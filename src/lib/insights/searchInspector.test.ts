import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  formatPayloadBytes,
  getGlobalSearchPreview,
  getMcpInspectorRecent,
  parseHighlightedSnippet,
  repoDisplayName,
  searchGlobalCatalog,
  searchTranscriptFts,
  setGlobalSearchRepoExcluded,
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
    expect(repoDisplayName("/Users/dev/work/GitPulse/")).toBe("GitPulse");
  });

  it("invokes cmd_transcript_fts_search and cmd_mcp_inspector_recent", async () => {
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
  });

  it("invokes global FTS5 catalog query, preview, and repo exclusion IPCs", async () => {
    invokeMock.mockResolvedValueOnce({ hits: [], repos: [], excluded_repos: [], total_docs: 0 });
    await searchGlobalCatalog("pkce verifier", {
      repoAnchor: "/ws/alpha",
      launcher: "claude",
      activeRepoPath: "/ws/alpha",
      limit: 30,
    });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_global_search_query", {
      query: "pkce verifier",
      repoAnchor: "/ws/alpha",
      launcher: "claude",
      sourceKind: null,
      activeRepoPath: "/ws/alpha",
      limit: 30,
    });

    invokeMock.mockResolvedValueOnce({
      doc_id: "claude:s1:0",
      repo_anchor: "/ws/alpha",
      worktree_path: "/ws/alpha",
      launcher: "claude",
      source_kind: "turn",
      session_id: "s1",
      file_path: "src/auth.rs",
      checkpoint_ref: null,
      timestamp: "2026-12-01T10:00:00Z",
      body: "full redacted body",
      surrounding_turns: [],
    });
    await getGlobalSearchPreview("claude:s1:0", "/ws/alpha");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_global_search_preview", {
      docId: "claude:s1:0",
      activeRepoPath: "/ws/alpha",
    });

    invokeMock.mockResolvedValueOnce(["/ws/beta"]);
    await setGlobalSearchRepoExcluded("/ws/beta", true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_global_search_set_repo_excluded", {
      repoAnchor: "/ws/beta",
      excluded: true,
    });
  });
});
