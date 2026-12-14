import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import InsightsSearchInspector from "./InsightsSearchInspector.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsSearchInspector.svelte"), "utf8");

describe("InsightsSearchInspector", () => {
  it("renders Cross-Session FTS5 Search with repo selector and all six launcher filter chips by default", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "fts" } });
    expect(body).toContain('data-testid="insights-search-inspector"');
    expect(body).toContain('data-testid="fts-search-input"');
    expect(body).toContain('data-testid="fts-search-btn"');
    expect(body).toContain('data-testid="fts-repo-filter"');
    expect(body).toContain('data-testid="fts-launcher-chips"');
    for (const launcher of ["shell", "claude", "manvi", "codex", "grok", "agy"]) {
      expect(body).toContain(`data-testid="fts-launcher-${launcher}"`);
    }
  });

  it("renders Live MCP Call Inspector controls when opened on mcp tab", () => {
    const { body } = render(InsightsSearchInspector, { props: { initialTab: "mcp" } });
    expect(body).toContain('data-testid="mcp-inspector-filter"');
    expect(body).toContain('data-testid="mcp-inspector-refresh"');
  });

  it("renders split preview pane, jump actions, and MCP badges safely without @html", () => {
    expect(source).not.toContain("{@html");
    expect(source).toContain("parseHighlightedSnippet");
    expect(source).toContain('data-testid="fts-split-pane"');
    expect(source).toContain('data-testid="fts-preview-pane"');
    expect(source).toContain('data-testid="fts-jump-file"');
    expect(source).toContain('data-testid="fts-jump-checkpoint"');
    expect(source).toContain('data-testid="fts-open-transcript"');
    expect(source).toContain('data-testid="badge-deadline-expired"');
    expect(source).toContain('data-testid="badge-walk-incomplete"');
    expect(source).toContain('data-testid="badge-truncated"');
  });
});
