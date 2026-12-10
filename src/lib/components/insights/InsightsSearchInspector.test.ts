import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import InsightsSearchInspector from "./InsightsSearchInspector.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsSearchInspector.svelte"), "utf8");

describe("InsightsSearchInspector", () => {
  it("renders Cross-Session FTS5 Search by default", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "fts" } });
    expect(body).toContain('data-testid="insights-search-inspector"');
    expect(body).toContain('data-testid="fts-search-input"');
    expect(body).toContain('data-testid="fts-search-btn"');
  });

  it("renders Live MCP Call Inspector controls when opened on mcp tab", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "mcp" } });
    expect(body).toContain('data-testid="mcp-inspector-filter"');
    expect(body).toContain('data-testid="mcp-inspector-refresh"');
    expect(body).toContain('data-testid="mcp-inspector-polling-toggle"');
    expect(body).toContain("Live");
  });

  it("renders deadline_expired, walk_incomplete, and truncated badges safely without @html", () => {
    expect(source).not.toContain("{@html");
    expect(source).toContain("parseHighlightedSnippet");
    expect(source).toContain('data-testid="badge-deadline-expired"');
    expect(source).toContain('data-testid="badge-walk-incomplete"');
    expect(source).toContain('data-testid="badge-truncated"');
  });

  it("includes Live/Paused polling, split detail pane, per-tool latency stats, and plain-text error display", () => {
    expect(source).toContain("getMcpInspectorStats");
    expect(source).toContain("POLL_INTERVAL_MS = 2000");
    expect(source).toContain('data-testid="mcp-inspector-polling-toggle"');
    expect(source).toContain("Paused");
    expect(source).toContain('data-testid="mcp-inspector-split"');
    expect(source).toContain('data-testid="mcp-inspector-detail-pane"');
    expect(source).toContain('data-testid="mcp-inspector-selected-detail"');
    expect(source).toContain('data-testid="mcp-inspector-error-detail"');
    expect(source).toContain('data-testid="mcp-inspector-stats-pane"');
    expect(source).toContain("selectedEntry.error");
    expect(source).not.toContain("{@html");
  });
});
