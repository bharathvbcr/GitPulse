// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { archiveTotals, archiveView, visiblePath } from "./archiveModel";
import { highlightCell, MAX_HIGHLIGHT_CELL_LINES, notebookLanguage, outputImageSrc, plainOutput } from "./notebookModel";
import { pdfPageCount } from "./pdfInfo";

const bytes = (text: string) => new TextEncoder().encode(text);

describe("notebook", () => {
  it("colours a known language across lines and leaves the rest plain", () => {
    const lines = highlightCell('"""doc\nstill doc"""\nimport os', notebookLanguage("Python3"));
    expect(lines.map((line) => line.map((token) => token.text).join("")).join("\n")).toBe('"""doc\nstill doc"""\nimport os');
    expect(lines[1][0].type).toBe("string");
    expect(notebookLanguage("julia")).toBe("plaintext");
    expect(notebookLanguage("constructor")).toBe("plaintext");
    const long = highlightCell("import os\n".repeat(MAX_HIGHLIGHT_CELL_LINES + 1), "python");
    expect(long[0]).toEqual([{ text: "import os", type: "text" }]);
  });
  it("removes terminal codes from output", () => {
    expect(plainOutput("\u001b[0;31mError\u001b[0m \u001b]8;;http://x\u0007link")).toBe("Error link");
  });
  it("builds a picture only from raster base64", () => {
    const image = (mime: string, data: string, output_type = "image") => outputImageSrc({ output_type, mime, data });
    expect(image("image/png", "aGk=\n")).toBe("data:image/png;base64,aGk=");
    expect(image("image/svg+xml", "aGk=")).toBeNull();
    expect(image("text/html", "aGk=")).toBeNull();
    expect(image("image/png", '"><script>')).toBeNull();
    expect(image("image/png", "aGk=", "omitted")).toBeNull();
  });
});

describe("archive", () => {
  const entry = (path: string, size: number, extra = {}) => ({ path, size, is_dir: false, unsafe_path: false, ...extra });
  const entries = [entry("b.txt", 5), entry("Dir/", 0, { is_dir: true }), entry("../a", 9, { unsafe_path: true })];
  it("filters and sorts without losing archive order", () => {
    expect(archiveView(entries, "", "archive")).toEqual([0, 1, 2]);
    expect(archiveView(entries, "", "size")).toEqual([2, 0, 1]);
    expect(archiveView(entries, "", "path")).toEqual([2, 1, 0]);
    expect(archiveView(entries, "dir", "archive")).toEqual([1]);
  });
  it("counts files, bytes and unsafe paths", () => {
    expect(archiveTotals(entries)).toEqual({ files: 2, bytes: 14, unsafe: 1 });
  });
  it("spells out characters that disguise a name", () => {
    expect(visiblePath("photo\u202egpj.exe")).toBe("photo\\u202egpj.exe");
    expect(visiblePath("a\nb")).toBe("a\\u000ab");
    expect(visiblePath("naïve/ファイル.txt")).toBe("naïve/ファイル.txt");
  });
});

describe("pdfPageCount", () => {
  const tree = (count: number, extra = "") => `2 0 obj\n<< /Type /Pages${extra} /Kids [3 0 R] /Count ${count} >>\nendobj\n`;
  it("reads the root page tree, whichever way round its keys are", () => {
    expect(pdfPageCount(bytes(`%PDF-1.4\n${tree(7)}${tree(3, " /Parent 2 0 R")}%%EOF`))).toBe(7);
    expect(pdfPageCount(bytes("%PDF-1.4\n1 0 obj<</Count 4/Kids[]/Type/Pages>>endobj"))).toBe(4);
  });
  it("takes the newest tree of an edited file", () => {
    expect(pdfPageCount(bytes(`%PDF-1.4\n${tree(7)}%%EOF\n${tree(8)}%%EOF`))).toBe(8);
  });
  it("reads a linearized file's own count", () => {
    expect(pdfPageCount(bytes("%PDF-1.5\n1 0 obj<</Linearized 1/L 9/N 12/T 5>>endobj %%EOF %%EOF"))).toBe(12);
    expect(pdfPageCount(bytes("%PDF-1.5\n1 0 obj<</Linearized 1/L 9/N 12/T 5>>endobj %%EOF %%EOF %%EOF"))).toBeNull();
  });
  it("gives no number rather than a guess", () => {
    expect(pdfPageCount(bytes("%PDF-1.7\n5 0 obj<</Type/ObjStm>>stream"))).toBeNull();
    expect(pdfPageCount(bytes(`not a pdf ${tree(7)}`))).toBeNull();
    expect(pdfPageCount(bytes(`%PDF-1.4 ${"/Type/Pages ".repeat(5000)}`))).toBeNull();
    expect(pdfPageCount(new Uint8Array())).toBeNull();
  });
});
