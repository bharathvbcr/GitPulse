// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
  });

  it("renders deadline_expired, walk_incomplete, and truncated badges safely without @html", () => {
    expect(source).not.toContain("{@html");
    expect(source).toContain("parseHighlightedSnippet");
    expect(source).toContain('data-testid="badge-deadline-expired"');
    expect(source).toContain('data-testid="badge-walk-incomplete"');
    expect(source).toContain('data-testid="badge-truncated"');
  });

  it("says when the search did not cover the whole history", () => {
    expect(source).toContain("backfillPending = response.backfill_pending;");
    const notice = source.slice(source.indexOf("{#if backfillPending"), source.indexOf("{#if ftsError}"));
    expect(notice).toContain('role="status"');
    expect(notice).toContain("Search again to index more.");
  });

  it("makes MCP inspector rows keyboard-focusable and selectable with Enter or Space", () => {
    const rowStart = source.indexOf("<tr\n");
    const rowEnd = source.indexOf('data-testid="mcp-inspector-row"', rowStart);
    expect(rowStart).toBeGreaterThan(-1);
    expect(rowEnd).toBeGreaterThan(rowStart);
    const rowTag = source.slice(rowStart, rowEnd + 40);
    expect(rowTag).toContain('tabindex="0"');
    expect(rowTag).toContain("aria-selected={isSelected}");
    expect(rowTag).toContain("focus-visible:ring-1");
    expect(rowTag).toContain("onkeydown={(event) => handleRowKeydown(event, entry.seq)}");

    const handler = source.slice(
      source.indexOf("function handleRowKeydown"),
      source.indexOf("$effect("),
    );
    expect(handler).toContain('event.key === "Enter" || event.key === " "');
    expect(handler).toContain('if (event.key === " ") event.preventDefault();');
    expect(handler).toContain("selectedSeq = seq;");
  });
});
