// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import { preloadMountForTests } from "../LazyMount.svelte";
import HtmlPreviewViewer from "./HtmlPreviewViewer.svelte";
import MediaViewer, { loadAssetViewer, loadBinaryFormatViewer, loadTextFormatViewer } from "./MediaViewer.svelte";
import SvgPreviewViewer from "./SvgPreviewViewer.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "MediaViewer.svelte"), "utf8");

describe("MediaViewer", () => {
  it("supports image viewing with zoom controls and fit options", () => {
    expect(source).toContain("imageZoom");
    expect(source).toContain("imageFit");
    expect(source).toContain("imageSrc");
  });

  it("delegates markdown viewing to integrated MarkDevViewer", () => {
    expect(source).toContain("MarkDevViewer");
    expect(source).toContain("isMarkdown");
    // The reader and its 21 KB parser are deferred rather than shipped in the
    // startup chunk, so the delegation goes through LazyMount. The loader must
    // stay at module scope: LazyMount keys its cache on loader identity, and
    // an inline arrow would remount the reader on every parent update.
    expect(source).toMatch(
      /const loadMarkDevViewer = \(\) => import\("\.\/MarkDevViewer\.svelte"\)/,
    );
    expect(source).toContain("load={loadMarkDevViewer}");
  });

  it("hands the deferred markdown reader the same props it took directly", () => {
    // A deferred component is only equivalent if nothing was dropped on the
    // way through the prop bag.
    const bag = source.slice(source.indexOf("load={loadMarkDevViewer}"));
    const props = bag.slice(0, bag.indexOf("/>"));
    for (const prop of [
      "filePath",
      "blob",
      "draftContent",
      "dirty",
      "onSave",
      "onDraftChange",
      "onRequestDiscard",
    ]) {
      expect(props).toContain(prop);
    }
  });

  it("forwards the canonical draft lifecycle to every CodeViewer surface", () => {
    expect(source).toContain("draftContent");
    expect(source).toContain("onDraftChange");
    expect(source).toContain("onRequestDiscard");
    expect(source).toContain("dirty");
  });

  it("defers the table, JSON, notebook and binary viewers behind stable loaders", () => {
    for (const name of ["TextFormatViewer", "BinaryFormatViewer"]) {
      expect(source).toMatch(
        new RegExp(`const load${name} = \\(\\) => import\\("\\./preview/${name}\\.svelte"\\)`),
      );
      expect(source).toContain(`load={load${name}}`);
      expect(source).not.toMatch(new RegExp(`^\\s*import\\s+${name}\\b`, "m"));
    }
  });

  it("hands the text format viewer everything CodeViewer takes", () => {
    const bag = source.slice(source.indexOf("load={loadTextFormatViewer}"));
    const props = bag.slice(0, bag.indexOf("/>"));
    for (const prop of [
      "format: textFormat",
      "filePath",
      "blob",
      "repoPath: effectiveRepoPath",
      "readOnly",
      "folderMode",
      "draftContent",
      "dirty",
      "onSave",
      "onDraftChange",
      "onRequestDiscard",
      "revealTarget",
      "revealScope",
      "onSendSelectionToAgent",
      "agentSend",
    ]) {
      expect(props).toContain(prop);
    }
  });

  it("renders each kind of file in its own viewer", async () => {
    await preloadMountForTests(loadTextFormatViewer);
    await preloadMountForTests(loadBinaryFormatViewer);
    await preloadMountForTests(loadAssetViewer);
    const text = { path: "", is_binary: false, is_image: false, mime: "", text: "%PDF-1.4" };
    const binary = { ...text, text: null, is_binary: true, base64: btoa("\0\u0001") };
    const body = (filePath: string, blob: typeof text | (typeof binary & { prefix_stamp?: string })) =>
      render(MediaViewer, { props: { filePath, blob, repoPath: "/repo" } }).body;
    expect(body("a.csv", text)).toContain('data-format="table"');
    expect(body("a.ipynb", text)).toContain('data-format="notebook"');
    expect(body("a.json", text)).toContain('data-format="json"');
    expect(body("a.zip", binary)).toContain('data-format="archive"');
    for (const path of ["a.bin", "a.mp3", "a.ttf", "a.glb"]) {
      expect(body(path, binary), path).toContain('data-testid="asset-viewer"');
    }
    // A UTF-16 CSV is binary to the reader: its bytes, not an empty table.
    expect(body("a.csv", binary)).toContain('data-testid="asset-viewer"');
    expect(body("a.md", binary)).toContain('data-testid="asset-viewer"');
    // Only the start of an oversized archive or PDF is here, which the viewers
    // that need the whole file would present as all of it.
    for (const path of ["a.zip", "a.pdf"]) {
      expect(body(path, { ...binary, prefix_stamp: "1:2" }), path).toContain('data-testid="asset-viewer"');
    }
    expect(body("a.pdf", text)).toContain('data-testid="pdf-card"');
    // A Git LFS pointer named like a PDF is text and stays in the editor.
    const pointer = { ...text, text: "version https://git-lfs.github.com/spec/v1" };
    expect(body("a.pdf", pointer)).not.toContain("binary-format-viewer");
    expect(body("a.ts", text)).not.toContain("format-viewer");
  });

  it("hands every other binary to the deferred asset viewer", () => {
    expect(source).toMatch(
      /const loadAssetViewer = \(\) => import\("\.\/AssetViewer\.svelte"\)/,
    );
    const branch = source.slice(source.indexOf("{:else if isAssetView}"));
    const props = branch.slice(0, branch.indexOf("/>"));
    expect(props).toContain("load={loadAssetViewer}");
    for (const prop of ["filePath", "blob", "repoPath: effectiveRepoPath", "folderMode", "readOnly"]) {
      expect(props).toContain(prop);
    }
  });

  it("offers no way to open a plain folder's file by its repository path, editable or not", () => {
    // Those actions name a file by its repository, and a folder that may be edited still has none.
    const viewers = [
      [HtmlPreviewViewer, "a.html", "<p>hi</p>\n", 'data-testid="html-open-browser"'],
      [SvgPreviewViewer, "a.svg", '<svg xmlns="http://www.w3.org/2000/svg"/>', 'data-testid="svg-open-external"'],
    ] as const;
    for (const [viewer, filePath, text, action] of viewers) {
      const blob = { path: filePath, is_binary: false, is_image: false, mime: "text/plain", text, base64: null, disk_base: "b" };
      const body = (folderMode: boolean) =>
        render(viewer as typeof HtmlPreviewViewer, { props: { filePath, blob, repoPathOverride: "/plain", readOnly: false, folderMode } }).body;
      expect(body(false), filePath).toContain(action);
      expect(body(true), filePath).not.toContain(action);
    }
  });

  it("never opens a binary file in the Markdown editor", () => {
    expect(source).toContain("{:else if isMarkdown && !blob.is_binary}");
  });

  it("delegates HTML files to lazy HtmlPreviewViewer with full draft and reveal props", () => {
    expect(source).toContain("isHtmlFile");
    expect(source).toMatch(
      /const loadHtmlPreviewViewer = \(\) => import\("\.\/HtmlPreviewViewer\.svelte"\)/,
    );
    expect(source).toContain("load={loadHtmlPreviewViewer}");
    const bag = source.slice(source.indexOf("load={loadHtmlPreviewViewer}"));
    const props = bag.slice(0, bag.indexOf("/>"));
    for (const prop of [
      "filePath",
      "blob",
      "repoPathOverride: effectiveRepoPath",
      "draftContent",
      "dirty",
      "onSave",
      "onDraftChange",
      "onRequestDiscard",
      "revealTarget",
      "onSendSelectionToAgent",
    ]) {
      expect(props).toContain(prop);
    }
  });

  it("delegates SVG files to lazy SvgPreviewViewer before generic raster images with full draft and reveal props", () => {
    expect(source).toContain("isSvgFile");
    expect(source).toMatch(
      /const loadSvgPreviewViewer = \(\) => import\("\.\/SvgPreviewViewer\.svelte"\)/,
    );
    expect(source).toContain("load={loadSvgPreviewViewer}");
    const svgIdx = source.indexOf("{#if isSvg}");
    const imageIdx = source.indexOf("{:else if blob.is_image}");
    expect(svgIdx).toBeGreaterThan(-1);
    expect(imageIdx).toBeGreaterThan(svgIdx);
    const bag = source.slice(source.indexOf("load={loadSvgPreviewViewer}"));
    const props = bag.slice(0, bag.indexOf("/>"));
    for (const prop of [
      "filePath",
      "blob",
      "repoPathOverride: effectiveRepoPath",
      "draftContent",
      "dirty",
      "onSave",
      "onDraftChange",
      "onRequestDiscard",
      "revealTarget",
      "onSendSelectionToAgent",
    ]) {
      expect(props).toContain(prop);
    }
  });

  it("opens through the validated shell gate, not the opener plugin", () => {
    // The buttons are in the two binary viewers, with the bytes they sit above.
    const viewers = ["preview/BinaryFormatViewer.svelte", "AssetViewer.svelte"].map((file) =>
      readFileSync(join(here, file), "utf8"),
    );
    for (const viewer of viewers) expect(viewer).toContain("openInDefaultApp");
    for (const text of [source, ...viewers]) expect(text).not.toContain("@tauri-apps/plugin-opener");
  });

  describe("an old version", () => {
    const text = (path: string, content: string) => ({
      path, is_binary: false, is_image: false, mime: "text/plain", text: content, base64: null, invalid_utf8_bytes: 0, disk_base: null,
    });
    const old = (path: string, blob: Record<string, unknown>) =>
      render(MediaViewer, { props: { filePath: path, blob: blob as never, repoPath: "/r", readOnly: true, revision: "abc" } }).body;

    it("shows text as source, read-only, whatever preview the file has today", async () => {
      await preloadMountForTests(loadTextFormatViewer);
      for (const path of ["a.csv", "a.json", "a.md", "a.html", "a.ts"]) {
        const body = old(path, text(path, "x,y"));
        expect(body, path).toContain('aria-label="Code viewer"');
        expect(body, path).toContain('aria-readonly="true"');
        expect(body, path).not.toContain('data-testid="text-format-viewer"');
      }
    });

    it("shows a drawing as a picture from its own text", () => {
      const body = old("a.svg", text("a.svg", "<svg><script>1</script></svg>"));
      expect(body).toContain('src="data:image/svg+xml;charset=utf-8,%3Csvg%3E');
      expect(body).not.toContain("<script>1");
    });

    it("shows an archive's bytes, since its contents are read from the working tree", async () => {
      await preloadMountForTests(loadBinaryFormatViewer);
      const body = old("a.zip", { ...text("a.zip", ""), text: null, is_binary: true, base64: "UEsDBA==", mime: "application/zip" });
      expect(body).toContain('data-format="binary"');
    });

    it("keeps every binary out of the asset viewer, which reads the working tree", async () => {
      await preloadMountForTests(loadBinaryFormatViewer);
      await preloadMountForTests(loadAssetViewer);
      const blob = { text: null, is_binary: true, base64: "UEsDBA==", mime: "application/octet-stream" };
      for (const path of ["a.bin", "a.mp3", "a.ttf", "a.glb", "a.pdf"]) {
        const body = old(path, { ...text(path, ""), ...blob });
        expect(body, path).toContain('data-testid="binary-format-viewer"');
        expect(body, path).not.toContain('data-testid="asset-viewer"');
      }
    });
  });
});
