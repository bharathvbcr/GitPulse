/**
 * ARIA table semantics for MaviHunks: valid table -> rowgroup -> row ->
 * columnheader/rowheader/cell hierarchy, accessible change labels without
 * prohibited aria-label on generic elements, and truncation footer outside
 * role="table".
 */
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviHunks from "./MaviHunks.svelte";
import type { MaviHunk } from "../../mavi/types";

const sampleHunks: MaviHunk[] = [
  {
    oldStart: 10,
    oldLines: 3,
    newStart: 10,
    newLines: 3,
    lines: [" const a = 1;", "-const b = 2;", "+const b = 3;"],
  },
];

function count(html: string, needle: string): number {
  return html.split(needle).length - 1;
}

describe("MaviHunks ARIA table semantics", () => {
  it("renders valid table, rowgroup, columnheader, rowheader, and cell roles when numbered", () => {
    const html = render(MaviHunks, { props: { hunks: sampleHunks, numbered: true } }).body;

    // Outer visual wrapper does not carry role="table"; inner table container does.
    expect(html).not.toMatch(/class="[^"]*mavi-hunks[^"]*"[^>]*role="table"/);
    expect(html).toContain('role="table"');
    expect(html).toContain('aria-label="Changes"');
    expect(html).toContain('aria-colcount="4"');

    // Header rowgroup (visually hidden) and body rowgroup.
    expect(count(html, 'role="rowgroup"')).toBe(2);
    expect(html).toMatch(/role="rowgroup"[^>]*class="[^"]*sr-only[^"]*"|class="[^"]*sr-only[^"]*"[^>]*role="rowgroup"/);

    // 4 columnheaders for numbered diffs.
    expect(count(html, 'role="columnheader"')).toBe(4);
    expect(html).toContain('<span role="columnheader">Old line</span>');
    expect(html).toContain('<span role="columnheader">New line</span>');
    expect(html).toContain('<span role="columnheader">Change</span>');
    expect(html).toContain('<span role="columnheader">Code</span>');

    // Hunk header row wraps header text in a spanning rowheader.
    expect(html).toContain('<span role="rowheader" aria-colspan="4">@@ −10,3 +10,3</span>');

    // Line numbers expose role="cell" instead of aria-hidden="true".
    const numMatches = html.match(/<span[^>]*class="[^"]*mavi-num[^"]*"[^>]*>/g) ?? [];
    expect(numMatches).toHaveLength(6); // 3 lines * 2 line-number columns
    for (const tag of numMatches) {
      expect(tag).toContain('role="cell"');
      expect(tag).not.toContain('aria-hidden="true"');
    }

    // 3 diff lines * 4 cells each (old, new, sign, code) = 12 cells.
    expect(count(html, 'role="cell"')).toBe(12);

    // Sign cells use role="cell", no aria-label, aria-hidden symbol, and sr-only change text.
    const signMatches = html.match(/<span[^>]*class="[^"]*mavi-sign[^"]*"[^>]*>/g) ?? [];
    expect(signMatches).toHaveLength(3);
    for (const tag of signMatches) {
      expect(tag).toContain('role="cell"');
      expect(tag).not.toContain("aria-label=");
    }
    expect(html).toContain('<span aria-hidden="true"> </span><span class="sr-only">Context</span>');
    expect(html).toContain('<span aria-hidden="true">-</span><span class="sr-only">Removed</span>');
    expect(html).toContain('<span aria-hidden="true">+</span><span class="sr-only">Added</span>');
  });

  it("adjusts aria-colcount, columnheaders, rowheader colspan, and cells when numbered is false", () => {
    const html = render(MaviHunks, { props: { hunks: sampleHunks, numbered: false } }).body;

    expect(html).toContain('role="table"');
    expect(html).toContain('aria-label="Changes"');
    expect(html).toContain('aria-colcount="2"');

    // Only Change and Code columnheaders.
    expect(count(html, 'role="columnheader"')).toBe(2);
    expect(html).not.toContain("Old line");
    expect(html).not.toContain("New line");
    expect(html).toContain('<span role="columnheader">Change</span>');
    expect(html).toContain('<span role="columnheader">Code</span>');

    // Hunk header spans 2 columns.
    expect(html).toContain(
      '<span role="rowheader" aria-colspan="2">Proposed: line numbers are known once it is applied</span>',
    );

    // No line number cells; 3 lines * 2 cells (sign + code) = 6 cells.
    expect(html).not.toContain("mavi-num");
    expect(count(html, 'role="cell"')).toBe(6);

    // Sign cells still have no aria-label and provide sr-only labels.
    const signMatches = html.match(/<span[^>]*class="[^"]*mavi-sign[^"]*"[^>]*>/g) ?? [];
    expect(signMatches).toHaveLength(3);
    for (const tag of signMatches) {
      expect(tag).toContain('role="cell"');
      expect(tag).not.toContain("aria-label=");
    }
  });

  it("places the truncation footer outside role=\"table\" when maxLines hides lines", () => {
    const html = render(MaviHunks, { props: { hunks: sampleHunks, numbered: true, maxLines: 1 } }).body;

    expect(html).toContain("2 more lines not shown");

    // Extract the substring from role="table" to its matching closing </div> by tracking div depth.
    const tableStart = html.indexOf('role="table"');
    expect(tableStart).toBeGreaterThan(-1);
    const openDivStart = html.lastIndexOf("<div", tableStart);
    let depth = 0;
    let tableEnd = -1;
    const tagRe = /<\/?div\b[^>]*>/g;
    tagRe.lastIndex = openDivStart;
    let match: RegExpExecArray | null;
    while ((match = tagRe.exec(html)) !== null) {
      if (match[0].startsWith("</div")) {
        depth -= 1;
        if (depth === 0) {
          tableEnd = match.index + match[0].length;
          break;
        }
      } else {
        depth += 1;
      }
    }
    expect(tableEnd).toBeGreaterThan(openDivStart);

    const tableHtml = html.slice(openDivStart, tableEnd);
    const afterTableHtml = html.slice(tableEnd);
    expect(tableHtml).not.toContain("2 more lines not shown");
    expect(afterTableHtml).toContain("2 more lines not shown");
  });

  it("renders an empty table body without broken rows when hunks is empty", () => {
    const html = render(MaviHunks, { props: { hunks: [] } }).body;

    expect(html).toContain('role="table"');
    expect(html).toContain('aria-colcount="4"');
    expect(count(html, 'role="rowgroup"')).toBe(2);
    expect(count(html, 'role="columnheader"')).toBe(4);
    expect(count(html, 'role="rowheader"')).toBe(0);
    expect(count(html, 'role="cell"')).toBe(0);
    // Only the single header row exists.
    expect(count(html, 'role="row"')).toBe(1);
  });
});
