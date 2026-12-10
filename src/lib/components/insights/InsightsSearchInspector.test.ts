import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import InsightsSearchInspector from "./InsightsSearchInspector.svelte";
import SessionReplayPanel from "./SessionReplayPanel.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsSearchInspector.svelte"), "utf8");
const replaySource = readFileSync(join(here, "SessionReplayPanel.svelte"), "utf8");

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
  });

  it("renders deadline_expired, walk_incomplete, and truncated badges safely without @html", () => {
    expect(source).not.toContain("{@html");
    expect(replaySource).not.toContain("{@html");
    expect(source).toContain("parseHighlightedSnippet");
    expect(source).toContain('data-testid="badge-deadline-expired"');
    expect(source).toContain('data-testid="badge-walk-incomplete"');
    expect(source).toContain('data-testid="badge-truncated"');
    expect(source).toContain('data-testid="mcp-health-summary-strip"');
  });

  it("renders SessionReplayPanel with source filters, MCP filters, redacted v5 terminal inspector, and all 5 ref namespaces", () => {
    const { body } = render(SessionReplayPanel, {
      props: { repoPath: "/repo", sessionId: "sess-alpha", onBack: () => {} },
    });
    expect(body).toContain('data-testid="session-replay-panel"');
    expect(body).toContain('data-testid="replay-filter-turn"');
    expect(body).toContain('data-testid="replay-filter-ledger"');
    expect(body).toContain('data-testid="replay-filter-terminal"');
    expect(body).toContain('data-testid="replay-filter-git_ref"');
    expect(body).toContain('data-testid="replay-filter-mcp"');
    expect(body).toContain('data-testid="replay-filter-deadline-expired"');
    expect(body).toContain('data-testid="replay-filter-walk-incomplete"');
    expect(body).toContain('data-testid="replay-artifact-inspector"');
    expect(replaySource).toContain("redact: true");
    for (const ns of ["refs/backup", "refs/codex", "refs/gitpulse", "refs/integration", "refs/rewrite"]) {
      expect(replaySource).toContain(ns);
    }
  });
});
