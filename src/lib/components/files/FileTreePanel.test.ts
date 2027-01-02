// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { functionBody } from "../../stores/sourceScan";
import { compile } from "svelte/compiler";

const source = readFileSync(new URL("./FileTreePanel.svelte", import.meta.url), "utf8");

/**
 * What the explorer does is checked by rendering it: `harness/file-tree.html`
 * (`node scripts/browser-regressions.mjs --harness file-tree`) drives the real
 * panel for the single-select tree keys and the active item a screen reader
 * follows, the glob filter and status scopes, following the open file, the
 * context menu's keys and focus return, the delete and discard confirmations,
 * create, rename and move, which index action each file is offered, the
 * unverified-churn mark, the filter-budget caption, and long-name scrolling.
 * `harness/repo-churn.html` checks that a publish does not re-list the
 * repository. Only what a rendered page cannot see stays here.
 */
describe("FileTreePanel source contracts", () => {
  it("has no accessibility compiler warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });

  /**
   * Opening and revealing go through `desktop/openInShell`, not the opener
   * plugin. The plugin's commands take an absolute path from the webview,
   * which made the worktree containment check optional; these hand Rust the
   * root and the relative path separately so it can prove containment. The
   * repo-wide version of this assertion lives in `openInShell.test.ts`.
   */
  it("opens and reveals through the validated shell gate, not the opener plugin", () => {
    expect(source).toContain("openInDefaultApp");
    expect(source).toContain("revealInFileManager");
    expect(source).not.toContain("@tauri-apps/plugin-opener");
  });

  /**
   * The external editor goes through the preference helper and Rust's gate,
   * and the in-app viewer keeps its own, differently named, row: two rows both
   * called "Open in editor" would be one the user cannot tell apart.
   */
  it("offers the external editor beside the in-app viewer under distinct names", () => {
    expect(source).toContain("openInPreferredEditor(repo, filePath)");
    expect(source).toContain("reportEditorFailure(err)");
    expect(source.match(/<span>Open in editor<\/span>/g)).toHaveLength(1);
    expect(source.match(/<span>Open in Code<\/span>/g)).toHaveLength(1);
  });

  /**
   * New File and New Folder's `.gitkeep` used to go through the editor's
   * overwrite command with empty content, which truncated an existing file.
   * The rendered behaviour (existing name refused, nothing written) is the
   * file-tree browser harness; this keeps the overwrite command out of the
   * explorer.
   */
  it("creates through the create-only command and never the overwrite one", () => {
    // The store owns the command; the panel asks it to create and reads the
    // typed refusal off the outcome.
    const store = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", "..", "stores", "repoStore.ts"), "utf8");
    expect(store).toContain('"cmd_create_file"');
    expect(store).not.toContain("cmd_write_file_content");
    expect(source).toContain("repoStore.createFile(path, scope.target, scope.repoPath)");
    expect(source).not.toContain("cmd_create_file");
    expect(source).not.toContain("cmd_write_file_content");
    expect(source).toContain("validate: (value) => newPathProblem(");
    expect(source).toContain('typedError?.code === "already_exists"');
  });

  it("discards against the repository it asked about, and keeps every index outcome", () => {
    // discardFlow.test.ts drives the target held across the question and the outcome.
    const discard = functionBody(source, "discardFile");
    expect(discard).toContain("await runFileDiscard({");
    expect(discard).toContain("store: repoStore,");
    expect(discard).not.toContain("discardChanges(");
    expect(functionBody(source, "stageFile")).toContain("return await repoStore.stageFile(path);");
    expect(functionBody(source, "unstageFile")).toContain("return await repoStore.unstageFile(path);");
    expect(functionBody(source, "intentToAddFile")).toContain("return await repoStore.intentToAddFile(path);");
    expect(functionBody(source, "setExecutableMode")).toContain("return await repoStore.setExecutableMode(path, executable);");
    expect(source).toContain("<span>Mark intent to add</span>");
    expect(source).toContain("<span>Make executable (+x)</span>");
    expect(source).toContain("<span>Remove executable (-x)</span>");
  });

  it("offers the batch discard only for the open checkout's changes, through the one flow", () => {
    const batch = functionBody(source, "discardBatch");
    expect(batch).toContain("runBatchDiscard({");
    expect(batch).toContain("const shownPath = effectiveRepoPath;");
    // A dock or a browsed folder shows no statuses, so no discard button either.
    for (const count of ["discardableCount", "untrackedCount"]) {
      expect(source).toMatch(new RegExp(`let ${count} = \\$derived\\(\\s*effectiveStatuses\\.filter`));
    }
  });

  /**
   * The filter sits in a rounded-full pill, and the pill's edge is the focus
   * chrome. A rectangular ring inside it is what this guards against: `app.css`
   * gives a typed text box no ring (owner decision 2026-11-11), so the input
   * needs no cancelling rule of its own, and must not have one: an unlayered
   * `outline: none` on it would also remove the forced-colours outline, the
   * floor that keeps keyboard focus visible in high contrast.
   */
  it("keeps filter focus on the rounded pill, with no rectangular ring and the forced-colours floor intact", () => {
    const css = readFileSync(new URL("../../../app.css", import.meta.url), "utf8");
    const ringRuleStart = css.indexOf("  :where(\n      button,");
    expect(ringRuleStart).toBeGreaterThan(-1);
    const ringRule = css.slice(ringRuleStart, css.indexOf("}", ringRuleStart) + 1);
    expect(ringRule).toContain("):focus-visible {");
    expect(ringRule).toContain("box-shadow: var(--ring-focus)");
    // The ring goes to controls you operate, never to a text box you type in.
    expect(ringRule).not.toMatch(/(^|[\s,])input,?\s*$/m);
    expect(ringRule).not.toMatch(/(^|[\s,])textarea,?\s*$/m);
    const textRuleStart = css.indexOf("input:not([type=\"checkbox\"]");
    expect(textRuleStart).toBeGreaterThan(-1);
    const textRule = css.slice(textRuleStart, css.indexOf("}", textRuleStart) + 1);
    expect(textRule).not.toContain("box-shadow");
    const forcedAt = css.indexOf("@media (forced-colors: active)");
    expect(forcedAt).toBeGreaterThan(-1);
    const forced = css.slice(forcedAt, css.indexOf("}", css.indexOf("{", css.indexOf("{", forcedAt) + 1)) + 1);
    expect(forced).toContain("input:focus-visible");
    expect(forced).toContain("outline: 2px solid Highlight");

    // The one Explorer search field: its placeholder follows the mode.
    const marker = "placeholder={fieldLabel}";
    const at = source.indexOf(marker);
    expect(at).toBeGreaterThan(-1);
    const pillAt = source.lastIndexOf("file-tree-filter-pill", at);
    const field = source.slice(source.lastIndexOf("<div", pillAt), source.indexOf("/>", at));
    expect(field).toContain("file-tree-filter-pill");
    expect(field).toContain("rounded-full");
    // The field focus edge every text field uses, on the pill.
    expect(field).toContain("focus-within:border-(--field-focus-edge)");
    expect(field).not.toContain("focus-within:shadow-(--ring-focus)");
    expect(field).not.toContain("focus:outline-hidden");

    // Nothing scoped re-adds a ring or takes the forced-colours outline away.
    const styleAt = source.indexOf("<style>");
    const style = styleAt === -1 ? "" : source.slice(styleAt, source.indexOf("</style>", styleAt));
    expect(style).not.toContain("var(--ring-focus)");
    expect(style).not.toMatch(/\.file-tree-filter:focus/);
  });

  /**
   * One search field, not two: Explorer's toolbar carries no separate content
   * search, and the field's own contents toggle is the only way into Contents
   * besides the palette. Names is the default; the toggle is one icon, not a
   * Names | Contents segment, because the segment could not sit beside the
   * text in the 264px sidebar and wrapped the pill onto a second row.
   */
  it("is the single search field, with one contents toggle inside it", () => {
    expect(source.match(/<input\b/g)?.length).toBe(1);
    const pillAt = source.indexOf("file-tree-filter-pill");
    const toggleAt = source.indexOf("data-explorer-contents-toggle", pillAt);
    expect(toggleAt).toBeGreaterThan(pillAt);
    const toggle = source.slice(source.lastIndexOf("<button", toggleAt), source.indexOf("</button>", toggleAt));
    expect(toggle).toContain("aria-pressed={contentMode}");
    expect(toggle).toContain("toggledSearchMode(mode)");
    expect(source).not.toContain("<SettingSegment");
    // The pill never wraps: no flex-wrap and no narrow-width second row.
    const pill = source.slice(source.lastIndexOf("<div", pillAt), source.indexOf(">", pillAt));
    expect(pill).not.toContain("flex-wrap");
    expect(pill).not.toContain("@max-");

    const viewer = readFileSync(new URL("../FileViewer.svelte", import.meta.url), "utf8");
    expect(viewer).not.toContain("data-search-toggle");
    expect(viewer).not.toContain("toggleSearchRail");
  });

  it("hides the tree in Contents mode instead of unmounting it", () => {
    expect(source).toContain("class:hidden={contentMode}");
    expect(source).toContain("class:hidden={!contentMode}");
    expect(source).not.toMatch(/\{#if contentMode\}\s*<div[^>]*role="tree"/);
  });

  it("sends Enter in Contents mode to the content search rather than the tree", () => {
    const body = functionBody(source, "handleFieldKeydown");
    expect(body).toContain("onContentSubmit");
    expect(body).toContain("fieldEscape(");
  });

  it("uses effectiveRepoPath for drag payloads, retry buttons, and copy full path so docked worktree explorers never leak currentRepoPath", () => {
    const dragAt = source.indexOf("ondragstart={(e) => {");
    expect(dragAt).toBeGreaterThan(-1);
    const dragBlock = source.slice(dragAt, source.indexOf("ondragend=", dragAt));
    expect(dragBlock).toContain("effectiveRepoPath");
    expect(dragBlock).not.toContain("$currentRepoPath");
    expect(source).not.toContain("if ($currentRepoPath) void loadFiles($currentRepoPath, true)");
    expect(source).not.toContain("copyPath(`${$repoStore.currentPath}/${row.path}`)");
  });

  it("offers Open as Preview and Open Code & Preview in the right-click context menu for HTML files", () => {
    expect(source).toContain("isHtmlFile(row.path)");
    expect(source).toContain('data-testid="file-ctx-html-preview"');
    expect(source).toContain('data-testid="file-ctx-html-split"');
    expect(source).toContain('data-testid="file-ctx-html-code"');
    expect(source).toContain("Open as Preview");
    expect(source).toContain("Open Code &amp; Preview");
    const helper = functionBody(source, "openHtmlInMode");
    expect(helper).toContain("requestHtmlViewMode(effectiveRepoPath, path, mode)");
    expect(helper).toContain("onSelectFile(path)");
  });

  it("offers Open as Preview and Open Code & Preview in the right-click context menu for SVG files", () => {
    expect(source).toContain("isSvgFile(row.path)");
    expect(source).toContain('data-testid="file-ctx-svg-preview"');
    expect(source).toContain('data-testid="file-ctx-svg-split"');
    expect(source).toContain('data-testid="file-ctx-svg-code"');
    const helper = functionBody(source, "openSvgInMode");
    expect(helper).toContain("requestSvgViewMode(effectiveRepoPath, path, mode)");
    expect(helper).toContain("onSelectFile(path)");
  });

  it("classifies pasted paths, probes external paths, and wires Enter in Names mode to submitNameSearch", () => {
    expect(source).toContain("classifyExplorerPathInput(query, effectiveRepoPath)");
    expect(source).toContain("parseFileQuery(debouncedQuery, effectiveRepoPath)");
    expect(source).toContain("resolvePathTarget(");
    expect(source).toContain('data-testid="explorer-path-action"');
    expect(source).toContain('data-testid="explorer-path-missing"');
    expect(source).toContain('data-testid="explorer-path-ancestor"');
    const keydown = functionBody(source, "handleFieldKeydown");
    expect(keydown).toContain("submitNameSearch()");
    const submitName = functionBody(source, "submitNameSearch");
    expect(submitName).toContain("submitExternalPath()");
    expect(submitName).toContain('if (pathIntent.relativePath === "")');
    expect(submitName).toContain("clearNames()");
    expect(submitName).toContain("findExactListedFile(");
    expect(submitName).toContain("findExactListedDir(");
  });

  it("lists a non-git folder before entering browse-folder mode and guards read-only controls", () => {
    const openFolder = functionBody(source, "openFolderBrowse");
    const listIdx = openFolder.indexOf("await listFolderFiles(folderPath)");
    const guardIdx = openFolder.indexOf("if (!guard.isLive() || $currentRepoPath !== originRepo) return;");
    const setIdx = openFolder.indexOf("setExplorerBrowseFolder(");
    const chooseIdx = openFolder.indexOf("chooseFile(fileName, line, column)");
    expect(listIdx).toBeGreaterThan(-1);
    expect(guardIdx).toBeGreaterThan(listIdx);
    expect(setIdx).toBeGreaterThan(guardIdx);
    expect(chooseIdx).toBeGreaterThan(setIdx);
    expect(openFolder).toContain("if (!isOverrideRepo) inflight?.cancel();");
    expect(openFolder).toContain("if (!supportsBrowseFolder || isOverrideRepo)");

    expect(source).toContain("syncBrowseFolderWithRepo(");
    expect(source).toContain('data-testid="explorer-browse-banner"');
    expect(source).toContain('data-testid="explorer-browse-back"');
    expect(source).toContain('baseRepoPath ? "Back to repository" : "Close folder"');
    // Read-only and the way to ask, until the folder says it is writable.
    const writable = source.indexOf("{#if activeBrowseFolder.writable}");
    expect(writable).toBeGreaterThan(-1);
    expect(source.indexOf('data-testid="explorer-browse-allow-edits"')).toBeGreaterThan(source.indexOf("{:else}", writable));
    expect(functionBody(source, "allowFolderEdits")).toContain("await allowBrowseFolderEdits()");
    expect(source).toContain("exitBrowseFolder");
    expect(source).toContain("clearExplorerBrowseFolder()");
    expect(source).toContain("isOverrideRepo || isBrowseFolder ? EMPTY_STATUSES");
    expect(source).toContain("disabled={isBrowseFolder}");
    // Open in editor requires repository_trust::require (Git repos only), so it stays inside !isBrowseFolder.
    const browseGateStart = source.indexOf("{#if !isBrowseFolder}\n        <button type=\"button\" role=\"menuitem\" class=\"gp-menu-item\" onclick={() => openInExternalEditor(row.path)}>");
    expect(browseGateStart).toBeGreaterThan(-1);
  });

  it("threads onOpenRepo and supportsBrowseFolder through ExplorerRail into FileTreePanel without leaking repoStore into TerminalPanel", () => {
    const rail = readFileSync(new URL("./ExplorerRail.svelte", import.meta.url), "utf8");
    expect(rail).toContain("onOpenRepo");
    expect(rail).toContain("supportsBrowseFolder");
    expect(source).toContain("onOpenRepo?:");
    expect(source).toContain("supportsBrowseFolder = false");
    const openGit = functionBody(source, "openGitRepoTarget");
    expect(openGit).toContain('typeof onOpenRepo === "function"');
    expect(openGit.indexOf("requestReveal(relativePath, line, column)")).toBeLessThan(openGit.indexOf("await onOpenRepo("));
    const choose = functionBody(source, "chooseFile");
    expect(choose).toContain("if (isBrowseFolder && !supportsBrowseFolder)");
    const pin = functionBody(source, "pinFile");
    expect(pin).toContain("if (isBrowseFolder && !supportsBrowseFolder)");
    expect(pin).toContain("requestPin(effectiveRepoPath, path)");
  });

  /**
   * A panel over another worktree (`repoPath` override: the dock's tree, a
   * terminal file pane) lists that worktree, so its create, rename and delete
   * must run there. The same relative path in the repository in front is a
   * different file, and an untracked one deleted by mistake is gone for good.
   */
  it("runs create, move and delete in the repository the panel shows, not the one in front", () => {
    const scope = functionBody(source, "mutationScope");
    expect(scope).toContain("if (isOverrideRepo) return repoPath ? { repo: repoPath, target: null, repoPath } : null;");
    expect(scope.indexOf("isOverrideRepo")).toBeLessThan(scope.indexOf("$repoStore.currentPath"));

    for (const name of ["createNewFile", "createNewFolder", "movePath", "deletePath"]) {
      const body = functionBody(source, name);
      expect(body, name).toContain("const scope = mutationScope();");
      expect(body, name).not.toContain("$repoStore.currentPath");
      expect(body, name).not.toContain("repoStore.captureTarget()");
    }
    const create = functionBody(source, "promptAndCreate");
    expect(create).toContain("repoStore.createFile(path, scope.target, scope.repoPath)");
    expect(create).not.toContain("$repoStore.currentPath");
    expect(functionBody(source, "movePath")).toContain("repoStore.movePath(row.path, to, scope.target, scope.repoPath)");
    expect(functionBody(source, "deletePath")).toContain("repoStore.deletePath(row.path, scope.target, scope.repoPath)");
  });

  it("words the delete confirmation from the shown worktree's own status and deletes nothing when it cannot be read", () => {
    const del = functionBody(source, "deletePath");
    expect(del).toContain("scope.repoPath === null ? untracked : await untrackedIn(repo)");
    expect(del).toContain("files, lostForGood)");
    const refused = del.indexOf("if (!lostForGood)");
    expect(refused).toBeGreaterThan(-1);
    expect(refused).toBeLessThan(del.indexOf("await askConfirm("));
    expect(del.indexOf("await askConfirm(")).toBeLessThan(del.indexOf("repoStore.deletePath("));
    expect(functionBody(source, "untrackedIn")).toContain('invoke<FileStatus[]>("cmd_get_status", { repoPath: repo })');
  });

  it("reports ignored files left by a delete on the worktree it ran in, not on the front repository", () => {
    const del = functionBody(source, "deletePath");
    const left = del.slice(del.indexOf("if (outcome?.left_behind)"));
    expect(left).toContain("if (scope.repoPath === null) repoStore.setError(leftBehind);");
    expect(left).toContain("else toastStore.warning(leftBehind);");
    expect(del.match(/repoStore\.setError\(/g)).toHaveLength(1);
  });

  it("does not select a created or renamed path in the front repository's store for a worktree shown by override", () => {
    const guard = functionBody(source, "chooseMutated");
    expect(guard).toContain('if (overrideRepoPath !== null && typeof onSelectFile !== "function") return;');
    expect(guard.indexOf("return;")).toBeLessThan(guard.indexOf("chooseFile(path)"));
    expect(functionBody(source, "createNewFile")).toContain("chooseMutated(created, scope.repoPath);");
    expect(functionBody(source, "movePath")).toContain('if (row.kind === "file") chooseMutated(to, scope.repoPath);');
  });

  it("offers no index action or discard on a worktree shown by override", () => {
    for (const name of ["stageFile", "unstageFile", "intentToAddFile", "setExecutableMode", "discardFile"]) {
      const body = functionBody(source, name);
      const guard = body.indexOf("if (isOverrideRepo) return;");
      expect(guard, name).toBeGreaterThan(-1);
      expect(body, name).toContain("repoStore");
      expect(guard, name).toBeLessThan(body.indexOf("repoStore"));
    }
  });

  it("opens nothing from another worktree's row in the repository in front", () => {
    // The store's selection, the diff tab and blame read the repository in
    // front, where the same relative path is a different file.
    for (const name of ["chooseFile", "openHtmlInMode", "openSvgInMode"]) {
      const body = functionBody(source, name);
      const guard = body.indexOf("if (unopenable())");
      expect(guard, name).toBeGreaterThan(-1);
      expect(guard, name).toBeLessThan(body.indexOf("repoStore.selectFilePath(path)"));
    }
    expect(source).toContain('const unopenable = () => isOverrideRepo && typeof onSelectFile !== "function";');
    const block = source.slice(source.indexOf("{#if !isOverrideRepo}"), source.indexOf("Rename or move…"));
    expect(block).toContain("View in diff tab");
    expect(block).toContain("View Git blame");
    // "Open in Code" names the checkout the row is in, so it brings that one forward.
    expect(functionBody(source, "openInCodeView")).toContain("openFileInCode({ root: effectiveRepoPath, path })");
    expect(functionBody(source, "openInDock")).toContain("openFileInDock(path, effectiveRepoPath, mode)");
    expect(source.match(/setActiveTab\('(history', 'diff|code', 'blame)'\)/g)).toHaveLength(2);
  });

  it("reloads another worktree's listing after a delete that failed", () => {
    const del = functionBody(source, "deletePath");
    const failed = del.slice(del.indexOf(`if (!reportFailure(deleted`), del.indexOf("const outcome"));
    expect(failed).toContain("if (scope.repoPath !== null && stillShowing(scope)) await loadFiles(repo, true);");
  });

  it("closes the row menu when the panel starts showing another checkout", () => {
    expect(source).toMatch(/effectiveRepoPath;\n\s*untrack\(\(\) => closeContextMenu\(\)\);/);
  });

  /**
   * `src/a.rs:40` typed in a docked explorer opened the file at its top. The
   * tree put the line in the shared reveal slot with no viewer named, and a
   * pane's viewer collects only requests made for itself, so the line stayed
   * behind for the Code page to pick up. The line now goes with the file to
   * whoever opens it.
   */
  it("hands a typed line to the host that opens the file, and to the shared slot only for the Code page", () => {
    const choose = functionBody(source, "chooseFile");
    expect(choose).toContain("onSelectFile(path, line, column);");
    // Two Code-page routes, each with its own (unscoped) request; the host route has none.
    expect(choose.match(/requestReveal\(path, line, column\);\n\s+repoStore\.selectFilePath\(path\);/g)).toHaveLength(2);
    expect(choose.match(/requestReveal\(/g)).toHaveLength(2);
    // No caller leaves a request in the slot before choosing: the line is an argument.
    expect(source).not.toMatch(/requestReveal\([^;]*;\s*(\}\s*)?(clearNames\(\);\s*)?chooseFile\(/);
    expect(functionBody(source, "openFolderBrowse")).toContain("if (fileName) chooseFile(fileName, line, column);");
    expect(functionBody(source, "submitExternalPath")).toContain("chooseFile(target.relativeToGitRoot, intent.line, intent.column);");
    const submitName = functionBody(source, "submitNameSearch");
    // The line is read before the field it comes from is cleared.
    expect(submitName).toMatch(/const \{ line, column \} = pathIntent;\n\s+clearNames\(\);\n\s+chooseFile\(exactFile, line, column\);/);
    expect(submitName).toContain("chooseFile(immediateMatches[0], pathIntent?.line ?? null, pathIntent?.column ?? null);");

    const rail = readFileSync(new URL("./ExplorerRail.svelte", import.meta.url), "utf8");
    expect(rail).toContain("onSelectFile?: (path: string, line?: number | null, column?: number | null) => void;");
    // The hosts this was written for; the test below finds every other one.
    const pane = readFileSync(new URL("../TerminalFilePane.svelte", import.meta.url), "utf8");
    expect(pane).toContain("onSelectFile={(p, line, col) => chooseFile(p, line ?? null, col ?? null)}");
    const sidebar = readFileSync(new URL("../SidebarExplorerPane.svelte", import.meta.url), "utf8");
    expect(sidebar).toContain("onSelectFile={(path, line, col) => void handleOpenFile(path, line ?? null, col ?? null)}");
    const codePage = readFileSync(new URL("../FileViewer.svelte", import.meta.url), "utf8");
    expect(codePage).toContain(
      "revealRequest={$treeRevealRequest}\n      onSelectFile={(path, line, col) => openLinkedFile(path, line ?? null, col ?? null)}",
    );
  });

  /** One host kept `(p) => open(p, null, null)` when the others learned about the line, and nothing said so. */
  it("every component that shows the tree hands on the line it is given", () => {
    const root = fileURLToPath(new URL("../../../", import.meta.url));
    const hosts: string[] = [];
    for (const name of readdirSync(root, { recursive: true, encoding: "utf8" })) {
      if (!name.endsWith(".svelte")) continue;
      const text = readFileSync(join(root, name), "utf8");
      for (const tag of text.matchAll(/<(?:ExplorerRail|FileTreePanel)\n([\s\S]*?)\n\s*\/?>/g)) {
        const file = name.replaceAll("\\", "/");
        hosts.push(file);
        const handler = /^\s*(?:onSelectFile=\{(.*)\}|\{(onSelectFile)\})$/m.exec(tag[1]);
        // The rail passes its own handler through as it is.
        if (handler?.[2]) continue;
        expect(handler?.[1], file).toMatch(/^\((\w+), line, col\) => (?:void )?\w+\(\1, line \?\? null, col \?\? null\)$/);
      }
      expect(text.match(/<(?:ExplorerRail|FileTreePanel)\b(?!\n)/g), `${name}: written on one line, which this test does not read`).toBeNull();
    }
    expect(hosts.map((file) => file.split("/").at(-1)).sort()).toEqual(
      ["ExplorerRail.svelte", "FileViewer.svelte", "SidebarExplorerPane.svelte", "TerminalFilePane.svelte", "TerminalPanel.svelte"],
    );
  });

  it("shows a flagged row's counts even when they are zero", () => {
    expect(source).toContain("{@const churnTitle = understatedChurnTitle(status)}");
    expect(source).toContain("{#if status.additions > 0 || status.deletions > 0 || churnTitle}");
  });

  it("sends nothing from a browsed folder, and offers host actions only when the host gave one", () => {
    expect(source).toContain("const canSend = $derived(!isBrowseFolder && Boolean(effectiveRepoPath));");
    expect(source.match(/\{#if canSend\}/g)).toHaveLength(2);
    expect(source).toContain("{#if onOpenToSide && (!isBrowseFolder || supportsBrowseFolder)}");
    expect(source).toContain('{#if onOpenChanges && status && classifyFileChange(status) !== "clean"}');
    // The panel's checkout, never the repository in front, is what a reference is about.
    expect(functionBody(source, "sendToAgent")).toContain("const checkout = effectiveRepoPath;");
    expect(functionBody(source, "addToContextTray")).toContain("addFilesToTray(chosen.map((row) => row.path), repo, checkout)");
  });

  it("keeps a plain click the open it always was, and a modified click from opening anything", () => {
    const click = functionBody(source, "handleRowClick");
    expect(click).toContain("if (event.shiftKey) pickTo(index);");
    expect(click).toContain("else if (event.ctrlKey || event.metaKey) togglePicked(index);");
    expect(click).toContain("else rowAction(row);");
    for (const name of ["pickTo", "togglePicked"]) expect(functionBody(source, name)).not.toContain("chooseFile(");
  });

  /** The tree is virtualized for very large repositories: per-row work is a lookup, nothing more. */
  it("reads agent edits once for the tree, and walks the rows for a selection only while there is one", () => {
    expect(source.match(/\$agentFileActivity/g)).toHaveLength(1);
    expect(source).toContain("const pickedRows = $derived(picked.size === 0 ? [] : rows.filter((row) => picked.has(row.key)));");
    const row = source.slice(source.indexOf("{#snippet row(r, index)}"), source.indexOf("</VirtualList>"));
    expect(row).toContain("agentEdits.files.get(r.path)");
    expect(row).not.toContain("pickedRows");
  });

  it("loads the send code only when something is sent", () => {
    expect(source).not.toMatch(/from "[^"]*(sendFromPage|contextTray)"/);
  });
});
