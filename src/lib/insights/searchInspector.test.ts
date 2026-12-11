import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  formatPayloadBytes,
  getMcpInspectorRecent,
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

  it("leaves literal single brackets unhighlighted while highlighting double-bracket FTS5 markers", () => {
    expect(
      parseHighlightedSnippet("items[0] logged [debug] in [[auth.rs]]"),
    ).toEqual([
      { text: "items[0] logged [debug] in ", highlighted: false },
      { text: "auth.rs", highlighted: true },
    ]);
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
});
