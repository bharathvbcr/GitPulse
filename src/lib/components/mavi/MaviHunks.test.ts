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

describe("MaviHunks", () => {
  it("renders a semantic HTML table with column headers, colgroup, tbody, and sr-only sign labels when numbered", () => {
    const { body } = render(MaviHunks, {
      props: { hunks: sampleHunks, numbered: true },
    });

    // Outer wrapper no longer uses invalid ARIA table roles.
    expect(body).not.toContain('role="table"');
    expect(body).not.toContain('role="row"');

    // Semantic table with accessible name and colgroup.
    expect(body).toMatch(/<table[^>]*aria-label="Changes"[^>]*>/);
    expect(body).toContain("<colgroup>");
    expect(body.match(/<col\b/g)).toHaveLength(4);

    // Visually hidden column headers for numbered diff.
    expect(body).toMatch(/<thead[^>]*class="[^"]*\bsr-only\b[^"]*"[^>]*>/);
    expect(body).toContain('<th scope="col">Old line</th>');
    expect(body).toContain('<th scope="col">New line</th>');
    expect(body).toContain('<th scope="col">Change</th>');
    expect(body).toContain('<th scope="col">Code</th>');

    // Hunk wrapped in tbody with colgroup header spanning all 4 columns.
    expect(body).toContain("<tbody>");
    expect(body).toMatch(/<th[^>]*scope="colgroup"[^>]*colspan="4"[^>]*>@@ −10,3 \+10,3<\/th>/);

    // Line number cells are native <td> without aria-hidden="true".
    const numCells = body.match(/<td[^>]*class="[^"]*\bmavi-num\b[^"]*"[^>]*>.*?<\/td>/g) ?? [];
    expect(numCells).toHaveLength(6); // 2 line-number cells * 3 rows
    for (const cell of numCells) {
      expect(cell).not.toContain('aria-hidden="true"');
    }

    // Sign cell uses aria-hidden glyph + sr-only label, and never aria-label on <span>.
    expect(body).not.toMatch(/<span[^>]*aria-label=/);
    expect(body).toContain('<span aria-hidden="true"> </span><span class="sr-only">context</span>');
    expect(body).toContain('<span aria-hidden="true">-</span><span class="sr-only">removed</span>');
    expect(body).toContain('<span aria-hidden="true">+</span><span class="sr-only">added</span>');

    // Code cells render inside <td>.
    expect(body).toMatch(/<td[^>]*class="[^"]*\bmavi-code\b[^"]*"[^>]*>const b = 3;<\/td>/);
  });

  it("omits line-number columns and uses colspan=2 when numbered is false", () => {
    const { body } = render(MaviHunks, {
      props: { hunks: sampleHunks, numbered: false },
    });

    expect(body).toMatch(/<table[^>]*aria-label="Changes"[^>]*>/);
    expect(body.match(/<col\b/g)).toHaveLength(2);
    expect(body).not.toContain("Old line");
    expect(body).not.toContain("New line");
    expect(body).toContain('<th scope="col">Change</th>');
    expect(body).toContain('<th scope="col">Code</th>');
    expect(body).toMatch(
      /<th[^>]*scope="colgroup"[^>]*colspan="2"[^>]*>Proposed: line numbers are known once it is applied<\/th>/,
    );
    expect(body).not.toContain("mavi-num");
  });

  it("renders the truncation notice as a paragraph outside the table when blocks.hidden > 0", () => {
    const { body } = render(MaviHunks, {
      props: { hunks: sampleHunks, numbered: true, maxLines: 1 },
    });

    expect(body).toContain("</table>");
    const tableEnd = body.indexOf("</table>");
    const noticeMatch = body.match(/<p[^>]*>2 more lines not shown<\/p>/);
    expect(noticeMatch).not.toBeNull();
    expect(body.indexOf(noticeMatch![0])).toBeGreaterThan(tableEnd);
  });

  it("skips rendering the table and headers when there are no visible hunks", () => {
    const { body } = render(MaviHunks, {
      props: { hunks: [] },
    });

    expect(body).not.toContain("<table");
    expect(body).not.toContain("<thead");
    expect(body).not.toContain("<tbody");
  });
});
