import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import InsightsSearchInspector from "./InsightsSearchInspector.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsSearchInspector.svelte"), "utf8");

describe("InsightsSearchInspector", () => {
  it("renders Agent Session Search by default with plain-language labels, scope switch and source-kind filter chips", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "fts" } });
    expect(body).toContain('data-testid="insights-search-inspector"');
    expect(body).toContain('data-testid="fts-search-input"');
    expect(body).toContain('data-testid="fts-search-btn"');
    expect(body).toContain("Agent Session Search");
    expect(body).toContain("MCP Call Inspector");
    expect(body).not.toContain("FTS5");
    expect(body).not.toContain("BM25");
    expect(body).not.toContain("ring buffer");
    expect(body).toContain('data-testid="fts-scope-current"');
    expect(body).toContain('data-testid="fts-scope-all"');
    expect(body).toContain('data-testid="fts-filter-all"');
    expect(body).toContain('data-testid="fts-filter-transcript"');
    expect(body).toContain('data-testid="fts-filter-ledger"');
    expect(body).toContain('data-testid="fts-filter-turn_checkpoint"');
    expect(body).toContain('data-testid="fts-refresh-btn"');
    expect(source).toContain("harnessStore.catchUp(repo, { force: true })");
  });

  it("renders MCP Call Inspector controls when opened on mcp tab", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "mcp" } });
    expect(body).toContain('data-testid="mcp-inspector-filter"');
    expect(body).toContain('data-testid="mcp-inspector-refresh"');
    expect(body).toContain('data-testid="mcp-inspector-live-toggle"');
  });

  it("uses plain-language copy instead of internal search/buffer terms", () => {
    expect(source).not.toContain("Cross-Session FTS5 Search");
    expect(source).not.toContain("BM25");
    expect(source).not.toContain("ring buffer");
    expect(source).toContain("Relevance");
    expect(source).toContain("No recent MCP tool calls recorded yet.");
  });

  it("renders latency stats chips, per-tool metrics panel, and safe plain-text error details, search actions and backfill notice without @html", () => {
    expect(source).not.toContain("{@html");
    expect(source).toContain("parseHighlightedSnippet");
    expect(source).toContain("getMcpInspectorStats");
    expect(source).toContain('data-testid="fts-action-file"');
    expect(source).toContain('data-testid="fts-action-checkpoint"');
    expect(source).toContain('data-testid="fts-action-transcript"');
    expect(source).toContain('data-testid="fts-backfill-notice"');
    expect(source).toContain('data-testid="badge-deadline-expired"');
    expect(source).toContain('data-testid="badge-walk-incomplete"');
    expect(source).toContain('data-testid="badge-truncated"');
    expect(source).toContain('data-testid="mcp-inspector-avg-latency"');
    expect(source).toContain('data-testid="mcp-inspector-p95-latency"');
    expect(source).toContain('data-testid="mcp-inspector-tools-toggle"');
    expect(source).toContain('data-testid="mcp-inspector-by-tool"');
    expect(source).toContain('data-testid="mcp-inspector-error-detail"');
    expect(source).toContain("{entry.error}");
  });

  it("renders a manual Refresh button on the FTS5 tab that runs forced catch-up", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "fts" } });
    expect(body).toContain('data-testid="fts-refresh-btn"');
    expect(body).toContain("Refresh");
    expect(source).toContain("harnessStore.catchUp(repo, { force: true })");
    expect(source).toContain('ftsRefreshing ? "Refreshing…" : "Refresh"');
  });
});
