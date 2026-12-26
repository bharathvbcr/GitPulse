// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { clearOpenDocumentsForTests, holdDocument, loadDocument } from "../files/openDocuments";
import TerminalFilePane from "./TerminalFilePane.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "TerminalFilePane.svelte"), "utf8");
const mediaSource = readFileSync(join(here, "files", "MediaViewer.svelte"), "utf8");
const railSource = readFileSync(join(here, "files", "ExplorerRail.svelte"), "utf8");

describe("TerminalFilePane contracts", () => {
  it("reuses ExplorerRail, MediaViewer, and EditorConflictBanner, and reads, drafts and saves through the shared open-file store", () => {
    expect(source).toContain('import ExplorerRail from "./files/ExplorerRail.svelte"');
    expect(source).toContain('import MediaViewer from "./files/MediaViewer.svelte"');
    expect(source).toContain('import EditorConflictBanner from "./files/EditorConflictBanner.svelte"');
    // One document per (checkout, path), shared with the Code page: no draft,
    // save queue run or registry write of the pane's own.
    expect(source).toContain('from "../files/openDocuments"');
    expect(source).toContain("saveDocument(repoPath, filePath, newContent, { overrideBase, overwrite })");
    expect(source).toContain("editDocument(repoPath, filePath, newContent, sourceContent)");
    expect(source).toContain("holdDocument(repo, path, holder)");
    expect(source).not.toContain("editorFileSaveQueue.run");
    expect(source).not.toContain("recordEditorDrafts");
    expect(source).not.toContain("let drafts");
  });

  it("answers for the drafts of the files it showed, except those another host still shows", () => {
    const own = source.slice(source.indexOf("function ownDirtyPaths"), source.indexOf("$effect(() => {", source.indexOf("function ownDirtyPaths")));
    expect(own).toContain("hasDraft(v.repo, v.path)");
    expect(own).toContain("!isHeldElsewhere(v.repo, v.path, holder)");
    expect(source).toContain("const dirtyPaths = ownDirtyPaths();");
    expect(source).toContain("for (const path of ownDirtyPaths()) discardDraft(repoPath, path);");
  });

  it("threads explicit repoPath into ExplorerRail, MediaViewer, and MarkDevViewer, and retries fallbackPath on subdir false-hits", () => {
    expect(source).toContain("fallbackPath = undefined");
    expect(source).toContain("onResolvedPath");
    expect(source).toContain("<ExplorerRail");
    expect(source).toContain("{repoPath}");
    expect(railSource).toContain("repoPath = null");
    expect(mediaSource).toContain("repoPathOverride: effectiveRepoPath");
    expect(mediaSource).toContain("revealTarget,");
    expect(mediaSource).toContain("onSendSelectionToAgent,");
  });

  it("says why when the shown file can no longer be read, rather than going blank", async () => {
    holdDocument("/repo", "gone.ts", "terminal-file:file-gone");
    // No backend answers here, so the read fails as a deleted file's would.
    expect((await loadDocument("/repo", "gone.ts")).status).toBe("failed");
    const { body } = render(TerminalFilePane, { props: { tabId: "file-gone", repoPath: "/repo", filePath: "gone.ts" } });
    clearOpenDocumentsForTests();
    expect(body).toContain("Couldn't read this file.");
  });

  it("renders empty prompt when opened without a file path and exposes explorer toggle", () => {
    const { body } = render(TerminalFilePane, {
      props: {
        tabId: "file-1",
        repoPath: "/repo",
      },
    });
    expect(body).toContain("data-terminal-file-pane=\"file-1\"");
    expect(body).toContain("data-testid=\"terminal-file-pane-explorer-toggle\"");
    expect(body).toContain("Choose a file from the explorer");
  });

  it("supports inline Code | Diff toggle via cmd_get_file_diff + parseUnifiedDiff and exposes reloadIfClean for Follow Agent", () => {
    expect(source).toContain('data-testid="terminal-file-code-toggle"');
    expect(source).toContain('data-testid="terminal-file-diff-toggle"');
    expect(source).toContain('invoke<DiffPayload>("cmd_get_file_diff"');
    expect(source).toContain("parseUnifiedDiff(");
    expect(source).toContain("export function reloadIfClean()");

    const { body } = render(TerminalFilePane, {
      props: {
        tabId: "file-2",
        repoPath: "/repo",
        filePath: "src/main.rs",
      },
    });
    expect(body).toContain('data-testid="terminal-file-code-toggle"');
    expect(body).toContain('data-testid="terminal-file-diff-toggle"');
  });

  it("queries DevMap symbolsForFile + getNeighbors for stack-trace Quick-Lens callers when revealLine is set", async () => {
    const lens = await import("../terminal/symbolQuickLens");
    const picked = lens.pickEnclosingSymbol(
      [
        {
          symbol_name: "OuterModule",
          qualified_name: "src/app.ts::OuterModule",
          kind: "Module",
          span_start_line: 1,
          span_end_line: 120,
        },
        {
          symbol_name: "parseHeader",
          qualified_name: "src/app.ts::parseHeader",
          kind: "Function",
          span_start_line: 25,
          span_end_line: 55,
        },
      ],
      38,
    );
    expect(picked?.symbol_name).toBe("parseHeader");
    expect(source).toContain('data-testid="terminal-file-quick-lens"');
    expect(source).toContain('data-testid="terminal-file-send-symbol-lens"');
    expect(source).toContain("symbolsForFile(");
    expect(source).toContain("getNeighbors(");
  });

  it("respects defaultExplorerOpen when docked TerminalPanel sidebar is already showing ExplorerRail and exposes dock-to-sidebar action", () => {
    const { body } = render(TerminalFilePane, {
      props: {
        tabId: "file-no-dup-tree",
        repoPath: "/repo",
        defaultExplorerOpen: false,
        onscreen: true,
        onDockToSidebar: () => {},
      },
    });
    expect(body).not.toContain("data-terminal-file-explorer-card");
    expect(body).toContain('aria-label="Show file explorer"');
    expect(body).toContain('data-testid="terminal-file-dock-sidebar"');
    expect(source).toContain("explorerTouchedByUser");
    expect(source).toContain("prevDefaultExplorerOpen");
    expect(source).toContain("if (desired === false && prev !== false)");
  });

  it("routes Cmd/Ctrl+F and Cmd/Ctrl+G chords to the scoped file viewer via triggerFileSearch", () => {
    const chord = source.slice(
      source.indexOf("export function handleViewChord(event: KeyboardEvent): boolean"),
      source.indexOf("onDestroy(() =>"),
    );
    expect(chord).toContain('isCommitSearchChord(event) && triggerFileSearch(paneRoot, "find", extractSelectionSeed(null, paneRoot))');
    expect(chord).toContain('triggerFileSearch(paneRoot, "line")');
    expect(chord).toContain('el.addEventListener("keydown", onKeydown)');
  });

  it("opens the Explorer page from a double-click on its Explorer card's empty space, and from a toolbar button", () => {
    const panelSource = readFileSync(join(here, "TerminalPanel.svelte"), "utf8");
    const card = source.slice(source.lastIndexOf("<div", source.indexOf("data-terminal-file-explorer-card")), source.indexOf("<ExplorerRail"));
    expect(source).toContain('import { opensExplorerPage } from "../files/explorerPageGesture"');
    expect(source).toContain("onOpenExplorerPage?: () => void;");
    expect(card).toMatch(/ondblclick=\{\(event\) => \{\s*if \(onOpenExplorerPage && opensExplorerPage\(event\)\) onOpenExplorerPage\(\);\s*\}\}/);
    const button = source.indexOf('data-testid="terminal-file-open-explorer-page"');
    expect(button).toBeGreaterThan(-1);
    expect(source.slice(source.lastIndexOf("{#if onOpenExplorerPage}", button), button)).not.toContain("{/if}");
    expect(source.slice(button, source.indexOf("</button>", button))).toContain("onclick={onOpenExplorerPage}");
    // The terminal hands its host's page owner straight through.
    expect(panelSource).toContain("onOpenExplorerPage={onOpenExplorerPage}");
  });

  it("exits diff mode once per HTML preview or split open request nonce without locking Diff out", () => {
    expect(source).toContain("htmlViewModeRequest");
    expect(source).toContain("matchHtmlViewMode(req, repo, target)");
    expect(source).toContain("matched.nonce > lastHandledHtmlModeNonce");
  });

  it("exits diff mode once per SVG preview or split open request nonce without locking Diff out", () => {
    expect(source).toContain("svgViewModeRequest");
    expect(source).toContain("matchSvgViewMode(req, repo, target)");
    expect(source).toContain("matched.nonce > lastHandledSvgModeNonce");
  });

  it("supports read-only folderMode by hiding Diff and inline Explorer, skipping Quick-Lens/Diff IPC, and threading folderMode into loadDocument", () => {
    const { body } = render(TerminalFilePane, {
      props: {
        tabId: "file-folder-1",
        repoPath: "/Users/someone/Code/content/shorts/111-how-i-build",
        agentRepoPath: "/Users/someone/Code/devtools/GitPulse",
        filePath: "SHORTS.md",
        folderMode: true,
        initialViewMode: "diff",
      },
    });
    expect(body).toContain('data-testid="terminal-file-pane-origin"');
    expect(body).toContain("111-how-i-build");
    expect(body).toContain('data-testid="terminal-file-pane-readonly"');
    expect(body).toContain("Read-only");
    expect(body).not.toContain('data-testid="terminal-file-code-toggle"');
    expect(body).not.toContain('data-testid="terminal-file-diff-toggle"');
    expect(body).not.toContain('data-testid="terminal-file-pane-explorer-toggle"');
    expect(body).toContain('aria-label="Copy full path"');

    expect(source).toContain("loadDocument(repoPath, target, { force, remount, folderMode: useFolderMode })");
    expect(source).toContain("loadDocument(repoPath, fallbackPath, { force, folderMode: useFolderMode })");
    expect(source).toContain("if (effectiveFolderMode || !repoPath || !targetPath)");
    expect(source).toContain("if (inFolderMode || !repo || !targetPath");
    expect(source).toContain("{#if explorerOpen && onscreen && !effectiveFolderMode}");
    expect(source).toContain("readOnly={isReadOnly}");
    expect(source).toContain("folderMode={effectiveFolderMode}");
  });

  it("shows cross-repo origin badge and full-path copy/send for external repos while keeping same-repo files relative", () => {
    const external = render(TerminalFilePane, {
      props: {
        tabId: "file-ext-repo",
        repoPath: "/Users/someone/Code/devtools/DevCouncil",
        agentRepoPath: "/Users/someone/Code/devtools/GitPulse",
        filePath: "rust/devmap-cli/src/main.rs",
        onSendToAgent: () => {},
      },
    }).body;
    expect(external).toContain('data-testid="terminal-file-pane-origin"');
    expect(external).toContain("DevCouncil");
    expect(external).not.toContain('data-testid="terminal-file-pane-readonly"');
    expect(external).toContain('data-testid="terminal-file-code-toggle"');
    expect(external).toContain('data-testid="terminal-file-diff-toggle"');
    expect(external).toContain('aria-label="Copy full path"');
    expect(external).toContain('title="Insert @full-path into the active agent terminal"');

    const sameRepoRender = render(TerminalFilePane, {
      props: {
        tabId: "file-same-repo",
        repoPath: "/Users/someone/Code/devtools/GitPulse",
        agentRepoPath: "/Users/someone/Code/devtools/GitPulse",
        filePath: "src/App.svelte",
        onSendToAgent: () => {},
      },
    }).body;
    expect(sameRepoRender).not.toContain('data-testid="terminal-file-pane-origin"');
    expect(sameRepoRender).toContain('aria-label="Copy relative path"');
    expect(sameRepoRender).toContain('title="Insert @path into the active agent terminal"');
    expect(source).toContain("filePath: isExternalRoot ? fullDisplayPath : filePath,");
    expect(source).toContain("isExternalRoot ? (agentRepoPath ?? repoPath) : repoPath");
  });
});