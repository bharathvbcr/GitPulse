import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile, parse } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import PulseHeatmap from "./PulseHeatmap.svelte";
import type { PulseCommitSummary } from "../../pulse/types";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "PulseHeatmap.svelte"),
  "utf8",
);

const FIXED_NOW = Date.UTC(2026, 5, 15, 12, 0, 0);

const sampleCommits: PulseCommitSummary[] = [
  {
    sha: "abc1234",
    parents: [],
    timestamp: Math.floor((FIXED_NOW - 86_400_000) / 1000),
    summary: "feat: add grid",
    author_name: "Alice",
    author_email: "alice@example.com",
    signature: "none",
    additions: 42,
    deletions: 7,
    files_changed: 3,
    is_merge: false,
    is_revert: false,
    co_authors: [],
    binary_files: 0,
  },
];

function extractGridCells(html: string): string[] {
  return html.match(/<div\b[^>]*role="gridcell"[^>]*>/g) ?? [];
}

function findGridCellAttributeNames(svelteSource: string): Set<string> {
  const ast = parse(svelteSource, { modern: true });
  const names = new Set<string>();
  function visit(node: unknown): void {
    if (!node || typeof node !== "object") return;
    if (Array.isArray(node)) {
      for (const item of node) visit(item);
      return;
    }
    const rec = node as Record<string, unknown>;
    if (rec.type === "RegularElement" && Array.isArray(rec.attributes)) {
      const hasGridCellRole = rec.attributes.some(
        (attr: Record<string, unknown>) =>
          attr.type === "Attribute" &&
          attr.name === "role" &&
          Array.isArray(attr.value) &&
          attr.value.some((v: Record<string, unknown>) => v.data === "gridcell"),
      );
      if (hasGridCellRole) {
        for (const attr of rec.attributes as Record<string, unknown>[]) {
          if (typeof attr.name === "string") names.add(attr.name);
        }
      }
    }
    for (const value of Object.values(rec)) visit(value);
  }
  visit(ast.fragment);
  return names;
}

describe("PulseHeatmap", () => {
  it("compiles without Svelte warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "PulseHeatmap.svelte" });
    expect(warnings).toEqual([]);
  });

  it("keyboard-activates a day the same way a click does", () => {
    expect(source).toContain("handleDayKey");
    expect(source).toContain('event.key === "Enter"');
    const attrs = findGridCellAttributeNames(source);
    expect(attrs.has("onkeydown")).toBe(true);
    expect(attrs.has("onfocus")).toBe(true);
    expect(attrs.has("onblur")).toBe(true);
    expect(attrs.has("onmouseenter")).toBe(true);
    expect(attrs.has("onmouseleave")).toBe(true);
  });

  it("switches between commits and lines changed through the shared segmented control", () => {
    expect(source).toContain('import SettingSegment from "../SettingSegment.svelte"');
    expect(source).toContain('{ value: "count", label: "Commits" }');
    expect(source).toContain('{ value: "churn", label: "Lines changed" }');
  });

  it("keeps empty days visible on the opaque card by stepping up a tone", () => {
    expect(source).toContain('"bg-surfaceHover hover:bg-border/60"');
  });

  it("renders a full ARIA grid with exactly one tabindex=0 cell and descriptive labels", () => {
    const { body } = render(PulseHeatmap, {
      props: { commits: sampleCommits, now: FIXED_NOW },
    });

    expect(body).toMatch(/<div\b[^>]*role="grid"[^>]*aria-label="Contribution calendar"/);
    const rows = body.match(/role="row"/g) ?? [];
    expect(rows).toHaveLength(8);
    const rowHeaders = body.match(/role="rowheader"/g) ?? [];
    expect(rowHeaders).toHaveLength(7);
    const colHeaders = body.match(/role="columnheader"/g) ?? [];
    expect(colHeaders.length).toBeGreaterThanOrEqual(54);

    const cells = extractGridCells(body);
    expect(cells.length).toBeGreaterThan(360);

    const tabbable = cells.filter((tag) => /\btabindex="0"/.test(tag));
    const nonTabbable = cells.filter((tag) => /\btabindex="-1"/.test(tag));
    expect(tabbable).toHaveLength(1);
    expect(nonTabbable).toHaveLength(cells.length - 1);

    for (const tag of cells) {
      expect(tag).toMatch(/\baria-label="\d{4}-\d{2}-\d{2}: \d+ commits?/);
      expect(tag).toMatch(/\baria-colindex="\d+"/);
      expect(tag).toMatch(/\bdata-grid-row="\d+"/);
      expect(tag).toMatch(/\bdata-grid-col="\d+"/);
    }
  });

  it("maintains a single tabindex=0 cell even with no commits", () => {
    const { body } = render(PulseHeatmap, {
      props: { commits: [], now: FIXED_NOW },
    });
    const cells = extractGridCells(body);
    expect(cells.length).toBeGreaterThan(360);
    expect(cells.filter((tag) => /\btabindex="0"/.test(tag))).toHaveLength(1);
  });
});
