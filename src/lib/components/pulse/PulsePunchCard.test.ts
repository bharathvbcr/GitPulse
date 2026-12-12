import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { compile, parse } from "svelte/compiler";
import { render } from "svelte/server";
import PulsePunchCard from "./PulsePunchCard.svelte";
import type { PulseCommitSummary } from "../../pulse/types";

const source = readFileSync(new URL("./PulsePunchCard.svelte", import.meta.url), "utf8");

const sampleCommits: PulseCommitSummary[] = [
  {
    sha: "def5678",
    parents: [],
    timestamp: Math.floor(new Date(2026, 5, 15, 10, 30, 0).getTime() / 1000),
    summary: "feat: punch card",
    author_name: "Alice",
    author_email: "alice@example.com",
    signature: "none",
    additions: 80,
    deletions: 20,
    files_changed: 4,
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

describe("PulsePunchCard component", () => {
  it("compiles without Svelte warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "PulsePunchCard.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("delegates bucketing to the tested metric", () => {
    expect(source).toContain("computePunchCard");
    expect(source).not.toContain("86400");
  });

  it("exposes the 7x24 matrix as an ARIA grid with exactly one tabindex=0 cell and keyboard wiring", () => {
    const attrs = findGridCellAttributeNames(source);
    expect(attrs.has("onkeydown")).toBe(true);
    expect(attrs.has("onfocus")).toBe(true);
    expect(attrs.has("onblur")).toBe(true);
    expect(attrs.has("onmouseenter")).toBe(true);
    expect(attrs.has("onmouseleave")).toBe(true);

    const { body } = render(PulsePunchCard, { props: { commits: sampleCommits } });
    expect(body).toMatch(/<div\b[^>]*role="grid"[^>]*aria-label="Commit punch card"/);
    expect(body.match(/role="row"/g) ?? []).toHaveLength(8);
    expect(body.match(/role="columnheader"/g) ?? []).toHaveLength(25);
    expect(body.match(/role="rowheader"/g) ?? []).toHaveLength(7);

    const cells = extractGridCells(body);
    expect(cells).toHaveLength(168);

    const tabbable = cells.filter((tag) => /\btabindex="0"/.test(tag));
    const nonTabbable = cells.filter((tag) => /\btabindex="-1"/.test(tag));
    expect(tabbable).toHaveLength(1);
    expect(nonTabbable).toHaveLength(167);

    for (const tag of cells) {
      expect(tag).toMatch(/\baria-label="(Sun|Mon|Tue|Wed|Thu|Fri|Sat) at \d+(am|pm): \d+ commits?/);
      expect(tag).toMatch(/\baria-colindex="\d+"/);
      expect(tag).toMatch(/\bdata-grid-row="\d+"/);
      expect(tag).toMatch(/\bdata-grid-col="\d+"/);
    }
  });

  it("maintains a single tabindex=0 cell even with no commits", () => {
    const { body } = render(PulsePunchCard, { props: { commits: [] } });
    const cells = extractGridCells(body);
    expect(cells).toHaveLength(168);
    expect(cells.filter((tag) => /\btabindex="0"/.test(tag))).toHaveLength(1);
  });

  it("renders an empty hour slot instead of collapsing it", () => {
    expect(source).toContain("{#if count > 0}");
    expect(source).toContain("{:else}");
  });

  it("states that the after-hours reading never leaves the machine", () => {
    expect(source).toContain("never leaves your machine");
  });
});
