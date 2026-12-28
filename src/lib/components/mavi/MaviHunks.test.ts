// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviHunks from "./MaviHunks.svelte";
import type { MaviHunk } from "../../mavi/types";
import { hunksFromInput } from "../../mavi/changes";

const sampleHunks: MaviHunk[] = [
  {
    oldStart: 10,
    oldLines: 3,
    newStart: 10,
    newLines: 3,
    lines: [" const a = 1;", "-const b = 2;", "+const b = 3;"],
  },
];

const multiHunks: MaviHunk[] = [
  ...sampleHunks,
  {
    oldStart: 42,
    oldLines: 2,
    newStart: 42,
    newLines: 2,
    lines: ["-const x = 0;", "+const x = 1;"],
  },
];

/** Extracts every matching `<tag ...>...</tag>` element in document order. */
function extractElements(html: string, tag: string): string[] {
  const re = new RegExp(`<${tag}\\b[^>]*>[\\s\\S]*?<\\/${tag}>`, "g");
  return Array.from(html.matchAll(re), (m) => m[0]);
}

/** Extracts the single `<table>...</table>` element from rendered HTML. */
function extractTable(html: string): string {
  const tables = extractElements(html, "table");
  expect(tables).toHaveLength(1);
  return tables[0];
}

describe("MaviHunks", () => {
  it("renders a semantic HTML table with column headers, colgroup, tbody, and sr-only sign labels when numbered", () => {
    const { body } = render(MaviHunks, {
      props: { hunks: sampleHunks, numbered: true },
    });

    // Outer wrapper no longer uses invalid ARIA table roles.
    expect(body).not.toContain('role="table"');
    expect(body).not.toContain('role="row"');
    expect(body).not.toMatch(/<span[^>]*aria-label=/);

    // Semantic table with accessible name, colgroup, thead, and tbody structure.
    const table = extractTable(body);
    expect(table).toMatch(/^<table[^>]*aria-label="Changes"[^>]*>/);

    const colgroups = extractElements(table, "colgroup");
    expect(colgroups).toHaveLength(1);
    expect(colgroups[0].match(/<col\b/g)).toHaveLength(4);

    // Visually hidden column headers inside <thead><tr>.
    const theads = extractElements(table, "thead");
    expect(theads).toHaveLength(1);
    expect(theads[0]).toMatch(/^<thead[^>]*class="[^"]*\bsr-only\b[^"]*"[^>]*>/);
    // Copied code must not start with the column names.
    expect(theads[0]).toMatch(/^<thead[^>]*\bselect-none\b/);
    const theadRows = extractElements(theads[0], "tr");
    expect(theadRows).toHaveLength(1);
    expect(extractElements(theadRows[0], "th")).toEqual([
      '<th scope="col">Old line</th>',
      '<th scope="col">New line</th>',
      '<th scope="col">Change</th>',
      '<th scope="col">Code</th>',
    ]);

    // Hunk wrapped in <tbody> with rowgroup header row and 3 data rows inside it.
    const tbodies = extractElements(table, "tbody");
    expect(tbodies).toHaveLength(1);
    const bodyRows = extractElements(tbodies[0], "tr");
    expect(bodyRows).toHaveLength(4);

    // First row is the hunk header with scope="rowgroup" spanning all 4 columns.
    const headerCells = extractElements(bodyRows[0], "th");
    expect(headerCells).toHaveLength(1);
    expect(headerCells[0]).toMatch(
      /^<th[^>]*scope="rowgroup"[^>]*colspan="4"[^>]*>@@ −10,3 \+10,3<\/th>$/,
    );
    expect(extractElements(bodyRows[0], "td")).toHaveLength(0);

    // Each diff line row has 4 <td> cells: old line, new line, sign, code.
    const expectedSigns = [
      '<span aria-hidden="true"> </span><span class="sr-only">context</span>',
      '<span aria-hidden="true">-</span><span class="sr-only">removed</span>',
      '<span aria-hidden="true">+</span><span class="sr-only">added</span>',
    ];
    const expectedCode = ["const a = 1;", "const b = 2;", "const b = 3;"];

    for (let i = 0; i < 3; i += 1) {
      const cells = extractElements(bodyRows[i + 1], "td");
      expect(cells).toHaveLength(4);
      // Line number cells are native <td> without aria-hidden="true".
      expect(cells[0]).toMatch(/^<td[^>]*class="[^"]*\bmavi-num\b[^"]*"[^>]*>/);
      expect(cells[1]).toMatch(/^<td[^>]*class="[^"]*\bmavi-num\b[^"]*"[^>]*>/);
      expect(cells[0]).not.toContain('aria-hidden="true"');
      expect(cells[1]).not.toContain('aria-hidden="true"');
      // Sign cell uses aria-hidden glyph + sr-only label.
      expect(cells[2]).toContain(expectedSigns[i]);
      // Code cell renders inside <td>.
      expect(cells[3]).toMatch(
        new RegExp(`^<td[^>]*class="[^"]*\\bmavi-code\\b[^"]*"[^>]*>${expectedCode[i]}<\\/td>$`),
      );
    }
  });

  it("scopes each hunk header to its own tbody rowgroup when multiple hunks are rendered", () => {
    const { body } = render(MaviHunks, {
      props: { hunks: multiHunks, numbered: true },
    });

    const table = extractTable(body);
    const tbodies = extractElements(table, "tbody");
    expect(tbodies).toHaveLength(2);

    const firstRows = extractElements(tbodies[0], "tr");
    expect(firstRows).toHaveLength(4);
    expect(extractElements(firstRows[0], "th")[0]).toMatch(
      /^<th[^>]*scope="rowgroup"[^>]*colspan="4"[^>]*>@@ −10,3 \+10,3<\/th>$/,
    );
    expect(firstRows[3]).toContain("const b = 3;");

    const secondRows = extractElements(tbodies[1], "tr");
    expect(secondRows).toHaveLength(3);
    expect(extractElements(secondRows[0], "th")[0]).toMatch(
      /^<th[^>]*scope="rowgroup"[^>]*colspan="4"[^>]*>@@ −42,2 \+42,2<\/th>$/,
    );
    expect(secondRows[2]).toContain("const x = 1;");
    expect(table).not.toContain('scope="colgroup"');
  });

  it("omits line-number columns and uses colspan=2 when numbered is false", () => {
    const { body } = render(MaviHunks, {
      props: { hunks: sampleHunks, numbered: false },
    });

    const table = extractTable(body);
    expect(table).toMatch(/^<table[^>]*aria-label="Changes"[^>]*>/);
    expect(extractElements(table, "colgroup")[0].match(/<col\b/g)).toHaveLength(2);

    const theadRows = extractElements(extractElements(table, "thead")[0], "tr");
    expect(extractElements(theadRows[0], "th")).toEqual([
      '<th scope="col">Change</th>',
      '<th scope="col">Code</th>',
    ]);

    const tbodies = extractElements(table, "tbody");
    expect(tbodies).toHaveLength(1);
    const rows = extractElements(tbodies[0], "tr");
    expect(rows).toHaveLength(4);
    expect(extractElements(rows[0], "th")[0]).toMatch(
      /^<th[^>]*scope="rowgroup"[^>]*colspan="2"[^>]*>Proposed: line numbers are known once it is applied<\/th>$/,
    );
    for (const dataRow of rows.slice(1)) {
      expect(extractElements(dataRow, "td")).toHaveLength(2);
    }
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

  it("writes out characters nobody can see and warns once, unless its owner does", () => {
    const hunks: MaviHunk[] = [
      { oldStart: 1, oldLines: 1, newStart: 1, newLines: 2, lines: ["-a\u200b", "+b\u202e", "+\u05e9\u05dc\u05d5\u05dd\r"] },
    ];
    const { body } = render(MaviHunks, { props: { hunks } });
    expect(body).not.toMatch(/[\u200b\u202e]/);
    expect(body).toContain("a\\u{200b}");
    expect(body).toContain("b\\u{202e}");
    expect(body).toContain("\u05e9\u05dc\u05d5\u05dd</td>");
    expect(body.split("data-unseen-warning")).toHaveLength(2);
    expect(body).toContain("(U+200B, U+202E)");
    expect(render(MaviHunks, { props: { hunks: sampleHunks } }).body).not.toContain("data-unseen-warning");
  });

  it("counts every line it does not draw, in one hunk or several", () => {
    const text = (count: number) => Array.from({ length: count }, (_, i) => `line ${i}`).join("\n");
    const note = (hunks: MaviHunk[], maxLines: number) =>
      />([^<]*) not shown</.exec(render(MaviHunks, { props: { hunks, numbered: false, maxLines } }).body)?.[1] ?? null;
    const write = (count: number) => hunksFromInput({ name: "Write", input: { content: text(count) } });
    expect(note(write(5000), 200)).toBe("4,800 more lines");
    expect(note(write(5000), 40)).toBe("4,960 more lines");
    expect(note(write(400), 400)).toBeNull();
    expect(note(write(401), 400)).toBe("1 more line");
    expect(note(hunksFromInput({ name: "Edit", input: { old_string: text(500), new_string: "x" } }), 200)).toBe("301 more lines");
    const edits = [600, 700].map((count) => ({ old_string: "", new_string: text(count) }));
    expect(note(hunksFromInput({ name: "MultiEdit", input: { edits } }), 200)).toBe("1,100 more lines");
  });

  it("says when a change adds or removes the last line break, also where its lines are cut", () => {
    const draw = (old_string: string, new_string: string, maxLines = 200) =>
      render(MaviHunks, { props: { hunks: hunksFromInput({ name: "Edit", input: { old_string, new_string } }), numbered: false, maxLines } }).body;
    expect(draw("# note\n", "# note")).toContain("Removes the line break at the end of this text.");
    expect(draw("# note", "# note\n")).toContain("Adds a line break at the end of this text.");
    expect(draw("a\nb\nc\n", "a\nb\nd", 1)).toContain('data-end-break="removed"');
    expect(draw("a\n", "b\n")).not.toContain("data-end-break");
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
