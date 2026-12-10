import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import InsightsSearchInspector from "./InsightsSearchInspector.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsSearchInspector.svelte"), "utf8");

describe("InsightsSearchInspector", () => {
  it("renders Provenance Search controls with repo scope and source-kind filters by default", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "fts" } });
    expect(body).toContain('data-testid="insights-search-inspector"');
    expect(body).toContain('data-testid="fts-search-input"');
    expect(body).toContain('data-testid="fts-search-btn"');
    expect(body).toContain('data-testid="fts-repo-scope"');
    expect(body).toContain('data-testid="fts-kind-filters"');
    expect(body).toContain('data-testid="fts-kind-transcript"');
    expect(body).toContain('data-testid="fts-kind-terminal_transcript"');
    expect(body).toContain('data-testid="fts-kind-turn_checkpoint"');
  });

  it("renders Live MCP Call Inspector controls when opened on mcp tab", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "mcp" } });
    expect(body).toContain('data-testid="mcp-inspector-filter"');
    expect(body).toContain('data-testid="mcp-inspector-refresh"');
  });

  it("implements split-pane preview and one-click navigation safely without @html", () => {
    expect(source).not.toContain("{@html");
    expect(source).toContain("parseHighlightedSnippet");
    expect(source).toContain('data-testid="fts-split-pane"');
    expect(source).toContain('data-testid="fts-preview-pane"');
    expect(source).toContain('data-testid="fts-open-file-diff"');
    expect(source).toContain('data-testid="fts-open-code"');
    expect(source).toContain('data-testid="fts-open-session"');
    expect(source).toContain('data-testid="fts-open-checkpoint"');
    expect(source).toContain('data-testid="badge-deadline-expired"');
    expect(source).toContain('data-testid="badge-walk-incomplete"');
    expect(source).toContain('data-testid="badge-truncated"');
  });
});
