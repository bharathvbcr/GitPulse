import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import InsightsSearchInspector from "./InsightsSearchInspector.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsSearchInspector.svelte"), "utf8");

describe("InsightsSearchInspector", () => {
  it("renders Cross-Session FTS5 Search with scope switch and source-kind filter chips", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "fts" } });
    expect(body).toContain('data-testid="insights-search-inspector"');
    expect(body).toContain('data-testid="fts-search-input"');
    expect(body).toContain('data-testid="fts-search-btn"');
    expect(body).toContain('data-testid="fts-scope-current"');
    expect(body).toContain('data-testid="fts-scope-all"');
    expect(body).toContain('data-testid="fts-filter-all"');
    expect(body).toContain('data-testid="fts-filter-transcript"');
    expect(body).toContain('data-testid="fts-filter-ledger"');
    expect(body).toContain('data-testid="fts-filter-turn_checkpoint"');
  });

  it("renders Live MCP Call Inspector controls when opened on mcp tab", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "mcp" } });
    expect(body).toContain('data-testid="mcp-inspector-filter"');
    expect(body).toContain('data-testid="mcp-inspector-refresh"');
  });

  it("renders action buttons, backfill notice, and MCP badges safely without @html", () => {
    expect(source).not.toContain("{@html");
    expect(source).toContain("parseHighlightedSnippet");
    expect(source).toContain('data-testid="fts-action-file"');
    expect(source).toContain('data-testid="fts-action-checkpoint"');
    expect(source).toContain('data-testid="fts-action-transcript"');
    expect(source).toContain('data-testid="fts-backfill-notice"');
    expect(source).toContain('data-testid="badge-deadline-expired"');
    expect(source).toContain('data-testid="badge-walk-incomplete"');
    expect(source).toContain('data-testid="badge-truncated"');
  });
});
