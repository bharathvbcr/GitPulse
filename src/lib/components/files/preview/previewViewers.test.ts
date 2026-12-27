// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { withoutComments } from "../../../__tests__/markupText";
import { clearRememberedPreviewModes, rememberPreviewMode } from "../../../files/preview/formats";
import { clearReveal, requestReveal } from "../../../files/revealRequests";
import { preloadMountForTests } from "../../LazyMount.svelte";
import BinaryFormatViewer, { loadHex } from "./BinaryFormatViewer.svelte";
import HexView from "./HexView.svelte";
import JsonTreeView from "./JsonTreeView.svelte";
import TableGrid from "./TableGrid.svelte";
import TextFormatViewer, { loadJson, loadNotebook, loadTable } from "./TextFormatViewer.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const components = readdirSync(here).filter((name) => name.endsWith(".svelte"));
const source = (name: string) => readFileSync(join(here, name), "utf8");

beforeEach(async () => {
  clearRememberedPreviewModes();
  for (const load of [loadHex, loadJson, loadNotebook, loadTable]) await preloadMountForTests(load);
});
afterEach(clearReveal);

const text = (format: "table" | "json" | "notebook", extra: Record<string, unknown> = {}) =>
  render(TextFormatViewer, {
    props: { format, filePath: "data/a.file", repoPath: "/repo", blob: { text: '{"a":1}', disk_base: "v1" }, ...extra },
  }).body;

describe("preview components", () => {
  it.each(components)("%s compiles without accessibility warnings", (name) => {
    const { warnings } = compile(source(name), { generate: "client", filename: name });
    // Svelte 5.63 deprecated `{@const}` and `use:`, which the whole app uses, so those are not a fault of one file.
    const faults = warnings.filter(({ code }) => !code.endsWith("_deprecated"));
    expect(faults.map(({ code, message }) => `${code}: ${message}`)).toEqual([]);
  });

  it("never insert HTML or embed a document", () => {
    for (const name of components) {
      expect(source(name), name).not.toContain("{@html");
      expect(source(name), name).not.toMatch(/<(iframe|embed|object)\b/);
    }
  });

  it("give back the object URL and the font face", () => {
    const media = source("MediaPlayer.svelte");
    expect(media.match(/createObjectURL/g)).toHaveLength(1);
    expect(media).toContain("URL.revokeObjectURL(url)");
    expect(media).toContain("document.fonts.delete(face)");
  });
});

describe("TextFormatViewer", () => {
  it("opens each format in its default view and remembers a choice per format", () => {
    expect(text("table")).not.toContain("Find in this file");
    expect(text("table")).toMatch(/data-active="true"[^>]*data-testid="preview-mode-preview"/);
    expect(text("json")).toMatch(/data-active="true"[^>]*data-testid="preview-mode-source"/);
    rememberPreviewMode("table", "source");
    expect(text("table")).toMatch(/data-active="true"[^>]*data-testid="preview-mode-source"/);
    expect(text("notebook")).toMatch(/data-active="true"[^>]*data-testid="preview-mode-preview"/);
  });

  it("opens the source for a line, by either route, and only for this file and pane", () => {
    const sourceActive = /data-active="true"[^>]*data-testid="preview-mode-source"/;
    expect(text("table", { revealTarget: { line: 4, seq: 1 } })).toMatch(sourceActive);
    expect(text("table", { revealTarget: { line: null, seq: 1 } })).not.toMatch(sourceActive);
    requestReveal("data/a.file", 4);
    expect(text("table")).toMatch(sourceActive);
    expect(text("table", { revealScope: "pane-1" })).not.toMatch(sourceActive);
    expect(text("table", { filePath: "data/b.file" })).not.toMatch(sourceActive);
  });

  it("says when unsaved edits are not in the preview, and shows them where they are", () => {
    const draft = { dirty: true, draftContent: '{"drafted":2}' };
    expect(text("table", draft)).toContain("Your unsaved edits are not in it.");
    expect(text("notebook", draft)).toContain("Your unsaved edits are not in it.");
    expect(text("table")).not.toContain("unsaved edits");
    rememberPreviewMode("json", "preview");
    const json = text("json", draft);
    expect(json).toContain("drafted");
    expect(json).not.toContain("unsaved edits");
  });

  it("gives CodeViewer the whole draft lifecycle", () => {
    const at = source("TextFormatViewer.svelte").indexOf("<CodeViewer");
    const tag = source("TextFormatViewer.svelte").slice(at, source("TextFormatViewer.svelte").indexOf("/>", at));
    for (const prop of ["filePath", "readOnly", "draftContent", "dirty", "onSave", "onDraftChange", "onRequestDiscard", "revealTarget", "revealScope", "onSendSelectionToAgent", "agentSend"]) {
      expect(tag).toContain(`{${prop}}`);
    }
    expect(tag).toContain("diskBase={blob.disk_base ?? null}");
  });
});

describe("JsonTreeView", () => {
  const tree = (json: string, filePath = "a.json") =>
    render(JsonTreeView, { props: { filePath, repoPath: "/r", text: json, onGoToLine: () => {} } }).body;
  it("shows a parse error with its place", () => {
    const body = tree('{\n "a": nope }');
    expect(withoutComments(body).replace(/\s+/g, " ")).toContain("Line 2, column 7");
    expect(body).toContain("The tree shows what could be read.");
  });
  it("notes comments in a .json file but not in a .jsonc one", () => {
    expect(tree("[1] // x")).toContain("json-relaxed");
    expect(tree("[1] // x", "a.jsonc")).not.toContain("json-relaxed");
  });
});

describe("TableGrid", () => {
  const table = { delimiter: ",", header: ["a"], rows: [["1"], ["2"]], total_rows: 90, truncated: true, ragged_rows: 1 };
  const plain = (body: string) => withoutComments(body).replace(/\s+/g, " ");
  it("reports the row bound and uneven rows", () => {
    const body = plain(render(TableGrid, { props: { table, name: "a.csv" } }).body);
    expect(body).toContain("Showing the first 2 of at least 90 rows");
    expect(body).toContain("1 uneven row");
    // Cut cells alone also set the flag; every row is there, so no row count is claimed.
    const cut = plain(render(TableGrid, { props: { table: { ...table, total_rows: 2 }, name: "a.csv" } }).body);
    expect(cut).toContain("table-truncated");
    expect(cut).not.toContain("of at least");
  });
  it("says nothing about a bound that was not hit", () => {
    const body = render(TableGrid, { props: { table: { ...table, truncated: false, ragged_rows: 0 }, name: "a.csv" } }).body;
    expect(body).not.toContain("table-truncated");
    expect(body).not.toContain("uneven");
  });
});

describe("binary files", () => {
  const binary = (blob: Record<string, unknown>, format: "pdf" | null = null, filePath = "a.bin") =>
    render(BinaryFormatViewer, { props: { format, filePath, repoPath: "/r", blob: { mime: "application/octet-stream", ...blob } } }).body;
  it("shows the size, and says so when the bytes cannot be decoded", () => {
    expect(binary({ base64: btoa("x".repeat(20_000)) })).toContain("20,000 bytes");
    expect(binary({ base64: "!!!" })).toContain("bytes-unavailable");
  });
  it("covers the whole file in the hex view", () => {
    const body = render(HexView, { props: { bytes: new Uint8Array(100_000), name: "a" } }).body;
    expect(body).toContain('aria-rowcount="6250"');
    expect(render(HexView, { props: { bytes: new Uint8Array(), name: "a" } }).body).toContain("This file is empty.");
  });
  it("describes a PDF and gives no size it does not know", () => {
    const known = binary({ text: "%PDF-1.4\n2 0 obj<</Type/Pages/Count 3>>endobj" }, "pdf", "a.pdf");
    expect(known).toContain("3 pages");
    expect(known).toContain("Open in default app");
    expect(binary({ text: "%PDF-1.4 \ufffd", invalid_utf8_bytes: 1 }, "pdf", "a.pdf")).toContain("Size not known");
  });
});
