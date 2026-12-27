// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { openFileAtAnchor, openLinkedFile, PENDING_ANCHOR_TTL_MS, requestAnchor, takeAnchor } from "./pendingAnchor";

const here = dirname(fileURLToPath(import.meta.url));
const component = readFileSync(join(here, "../components/MarkdownContent.svelte"), "utf8");
const viewer = readFileSync(join(here, "../components/files/MarkDevViewer.svelte"), "utf8");
const route = readFileSync(join(here, "openNoteFile.ts"), "utf8");
const media = readFileSync(join(here, "../components/files/MediaViewer.svelte"), "utf8");
const terminalPane = readFileSync(join(here, "../components/TerminalFilePane.svelte"), "utf8");
const editorGroup = readFileSync(join(here, "../components/files/EditorGroup.svelte"), "utf8");
const codePage = readFileSync(join(here, "../components/FileViewer.svelte"), "utf8");

describe("pendingAnchor", () => {
  it("hands a cross-file fragment to the viewer of that file exactly once", () => {
    const opened: string[] = [];
    openFileAtAnchor((path) => opened.push(path), "/repo", "docs/other.md", "setup");
    expect(opened).toEqual(["docs/other.md"]);
    expect(takeAnchor("/repo", "docs/other.md")).toBe("setup");
    expect(takeAnchor("/repo", "docs/other.md")).toBeNull();
  });

  it("is not delivered to another file or another repository", () => {
    requestAnchor("/repo", "a.md", "x");
    expect(takeAnchor("/repo", "b.md")).toBeNull();
    expect(takeAnchor("/other", "a.md")).toBeNull();
    expect(takeAnchor("/repo", "a.md")).toBe("x");
  });

  it("expires, so a file that never rendered cannot scroll a later one", () => {
    requestAnchor("/repo", "img.png", "x", 1000);
    expect(takeAnchor("/repo", "img.png", 1000 + PENDING_ANCHOR_TTL_MS + 1)).toBeNull();
  });

  it("a link without a fragment clears an earlier request", () => {
    requestAnchor("/repo", "a.md", "x");
    openFileAtAnchor(() => {}, "/repo", "a.md", null);
    expect(takeAnchor("/repo", "a.md")).toBeNull();
  });

  it("is wired from the link click to the markdown viewer", () => {
    expect(component).toContain("await openLinkFromNote(from, target, onOpenFile, undefined, wanted)");
    expect(component).not.toMatch(/repoStore\.selectFilePath\(path\)/);
    expect(viewer).toContain("takeAnchor(");
  });
});

/**
 * A note in a terminal file pane (the dock) linked to a sibling file, and the
 * click selected that file on the Code page: the pane the reader clicked in
 * stayed where it was, and from another checkout the click was refused
 * outright. The pane showing the note opens the file now.
 */
describe("openLinkedFile", () => {
  const note = { repoPath: "/work/wt-a", path: "docs/README.md" };
  type Opened = [path: string, line: number | null, column: number | null];

  function routes(host?: (...opened: Opened) => string | void, codeRepoPath = "/work/main") {
    const inCode: Opened[] = [];
    return { inCode, routes: { host, codeRepoPath, openInCode: (...opened: Opened) => void inCode.push(opened) } };
  }

  it("opens in the pane that shows the note, whatever repository the Code page is on", () => {
    const hosted: Opened[] = [];
    const { inCode, routes: r } = routes((...opened) => void hosted.push(opened));
    expect(openLinkedFile(note, { path: "docs/setup.md", fragment: "install" }, r)).toBeNull();
    expect(hosted).toEqual([["docs/setup.md", null, null]]);
    expect(inCode).toEqual([]);
    expect(takeAnchor("/work/wt-a", "docs/setup.md")).toBe("install");
  });

  it("records the section before the host opens the file", () => {
    let seen: string | null = null;
    const { routes: r } = routes(() => {
      seen = takeAnchor("/work/wt-a", "docs/setup.md");
    });
    openLinkedFile(note, { path: "docs/setup.md", fragment: "install" }, r);
    expect(seen).toBe("install");
  });

  it("says why a host left the file shut, and leaves no section waiting", () => {
    const { inCode, routes: r } = routes(() => "This pane shows one file.");
    expect(openLinkedFile(note, { path: "src/main.rs", fragment: "setup" }, r)).toBe("This pane shows one file.");
    expect(inCode).toEqual([]);
    expect(takeAnchor("/work/wt-a", "src/main.rs")).toBeNull();
  });

  it("without a host, opens on the Code page of the note's own repository only", () => {
    const same = routes(undefined, "/work/wt-a");
    expect(openLinkedFile(note, { path: "docs/setup.md", fragment: "install" }, same.routes)).toBeNull();
    expect(same.inCode).toEqual([["docs/setup.md", null, null]]);
    expect(takeAnchor("/work/wt-a", "docs/setup.md")).toBe("install");

    const other = routes(undefined, "/work/main");
    expect(openLinkedFile(note, { path: "docs/setup.md", fragment: null }, other.routes)).toBe(
      "Switch to this note's repository to open its files.",
    );
    expect(other.inCode).toEqual([]);
  });

  /** `src/main.rs#L10` opened the file at its top: the line was dropped as a section no file has. */
  it("hands a line the link named to whichever route opens the file, and leaves no section waiting", () => {
    const hosted: Opened[] = [];
    const withHost = routes((...opened) => void hosted.push(opened));
    openLinkedFile(note, { path: "src/main.rs", fragment: null, line: 10, column: 3 }, withHost.routes);
    expect(hosted).toEqual([["src/main.rs", 10, 3]]);
    expect(takeAnchor("/work/wt-a", "src/main.rs")).toBeNull();

    const inCode = routes(undefined, "/work/wt-a");
    openLinkedFile(note, { path: "src/main.rs", fragment: "ignored", line: 10 }, inCode.routes);
    expect(inCode.inCode).toEqual([["src/main.rs", 10, null]]);
    expect(takeAnchor("/work/wt-a", "src/main.rs")).toBeNull();
  });

  it("every pane that shows a note hands it its own way to open a file", () => {
    expect(component).toContain("await openLinkFromNote(from, target, onOpenFile, undefined, wanted)");
    expect(route).toContain("return openLinkedFile(note, target, {");
    expect(route).toContain("    host,");
    expect(viewer).toContain("<MarkdownContent html={rendered.html} {note} onOpenFile={onOpenLinkedFile} plainCode={mdSearchOpen} />");
    // MediaViewer is how the Code page and the terminal pane reach the viewer.
    expect(media.slice(media.indexOf("load={loadMarkDevViewer}"), media.indexOf("{:else if isHtml}"))).toContain(
      "onOpenLinkedFile,",
    );
    expect(terminalPane).toContain("onSelectFile ? (path, line, column) => chooseFile(path, line, column) : undefined,");
    expect(terminalPane.match(/onOpenLinkedFile=\{openLinkedFile\}/g)).toHaveLength(2);
    expect(codePage).toContain("openLinkedFile: (path, line, column) => openLinkedFile(path, line, column),");
    expect(editorGroup).toContain("onOpenLinkedFile={actions.openLinkedFile}");
    expect(codePage).toContain("if (line !== null) requestReveal(path, line, column);\n    previewFile(path);");
  });
});
