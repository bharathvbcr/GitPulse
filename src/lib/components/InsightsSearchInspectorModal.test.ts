import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import InsightsSearchInspectorModal from "./InsightsSearchInspectorModal.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "InsightsSearchInspectorModal.svelte"), "utf8");

describe("InsightsSearchInspectorModal", () => {
  it("renders nothing while closed", () => {
    const { body } = render(InsightsSearchInspectorModal, { props: { isOpen: false } });
    expect(body).not.toContain('role="dialog"');
    expect(body).not.toContain('data-testid="insights-inspector-modal"');
  });

  it("renders an accessible modal dialog with Cross-Session FTS5 Search active by default", () => {
    const { body } = render(InsightsSearchInspectorModal, {
      props: { isOpen: true, initialTab: "fts" },
    });
    expect(body).toContain('role="dialog"');
    expect(body).toContain('aria-modal="true"');
    expect(body).toContain('aria-labelledby="inspector-modal-title"');
    expect(body).toContain("Provenance &amp; MCP Inspector");
    expect(body).toContain('data-testid="inspector-modal-close"');
    expect(body).toContain('data-testid="insights-search-inspector"');
    expect(body).toContain('data-testid="fts-search-input"');
  });

  it("opens directly on Live MCP Call Inspector when initialTab is mcp", () => {
    const { body } = render(InsightsSearchInspectorModal, {
      props: { isOpen: true, initialTab: "mcp" },
    });
    expect(body).toContain('role="dialog"');
    expect(body).toContain('data-testid="mcp-inspector-filter"');
    expect(body).toContain('data-testid="mcp-inspector-refresh"');
  });

  it("uses trapFocus, LAYERS.MODAL, and Escape/backdrop dismissal", () => {
    expect(source).toContain("use:trapFocus");
    expect(source).toContain("LAYERS.MODAL");
    expect(source).toContain('e.key === "Escape"');
    expect(source).toContain("e.target === e.currentTarget && onClose?.()");
  });
});
