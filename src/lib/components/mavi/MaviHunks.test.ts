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
    lines: [" const a = 1;", "-const b = 2;", "+const b = 3;", " "],
  },
];

describe("MaviHunks semantic table accessibility", () => {
  it("renders a native table with four columns and accessible diff signs for numbered diffs", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
      },
    });

    expect(body).toContain("<table");
    expect(body).toContain('<caption class="sr-only">Changes</caption>');
    expect(body).toContain('<thead class="sr-only">');
    expect(body).toContain('<th scope="col">Old line</th>');
    expect(body).toContain('<th scope="col">New line</th>');
    expect(body).toContain('<th scope="col">Change</th>');
    expect(body).toContain('<th scope="col">Code</th>');
    expect(body).toContain('scope="colgroup"');
    expect(body).toContain('colspan="4"');
    expect(body).toContain("@@ −10,3 +10,3");

    // Sign cells expose visually hidden text and hide the visual glyph from AT.
    expect(body).toContain('<span aria-hidden="true">+</span><span class="sr-only">Added</span>');
    expect(body).toContain('<span aria-hidden="true">-</span><span class="sr-only">Removed</span>');
    expect(body).toContain('<span aria-hidden="true"> </span><span class="sr-only">Context</span>');

    // No invalid ARIA table roles or prohibited aria-label on generic spans.
    expect(body).not.toContain('role="table"');
    expect(body).not.toContain('role="row"');
    expect(body).not.toMatch(/<span\b[^>]*\baria-label=/);

    // Line number cells remain exposed to assistive technologies.
    expect(body).not.toMatch(/<td\b[^>]*\bmavi-num\b[^>]*\baria-hidden="true"/);
    expect(body).toContain(">10</td>");
    expect(body).toContain(">11</td>");

    // Blank diff line preserves a fallback space for row height.
    expect(body).toMatch(/<td\b[^>]*\bmavi-code\b[^>]*> <\/td>/);
  });

  it("omits line-number headers and uses colspan=2 for unnumbered proposed diffs", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
        numbered: false,
      },
    });

    expect(body).toContain("<table");
    expect(body).toContain('<th scope="col">Change</th>');
    expect(body).toContain('<th scope="col">Code</th>');
    expect(body).not.toContain("Old line");
    expect(body).not.toContain("New line");
    expect(body).toContain('colspan="2"');
    expect(body).not.toContain('colspan="4"');
    expect(body).toContain("Proposed: line numbers are known once it is applied");
  });

  it("renders truncation notice as a <p> sibling after </table> when lines are hidden", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
        maxLines: 2,
      },
    });

    const tableCloseIndex = body.indexOf("</table>");
    const noticeIndex = body.indexOf("2 more lines not shown");
    expect(tableCloseIndex).toBeGreaterThan(-1);
    expect(noticeIndex).toBeGreaterThan(tableCloseIndex);
    expect(body).toMatch(/<p\b[^>]*>2 more lines not shown<\/p>/);
  });

  it("skips rendering an empty <table> when there are no visible hunks", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: [],
      },
    });

    expect(body).not.toContain("<table");
  });
});
