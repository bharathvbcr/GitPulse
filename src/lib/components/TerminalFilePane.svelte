<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import PanelLeftClose from "@lucide/svelte/icons/panel-left-close";
  import PanelLeftOpen from "@lucide/svelte/icons/panel-left-open";
  import FolderTree from "@lucide/svelte/icons/folder-tree";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import Copy from "@lucide/svelte/icons/copy";
  import Check from "@lucide/svelte/icons/check";
  import RotateCw from "@lucide/svelte/icons/rotate-cw";
  import Send from "@lucide/svelte/icons/send";
  import FileText from "@lucide/svelte/icons/file-text";
  import AlertCircle from "@lucide/svelte/icons/alert-circle";
  import Maximize2 from "@lucide/svelte/icons/maximize-2";
  import { invoke } from "../ipc/invoke";
  import { opensExplorerPage } from "../files/explorerPageGesture";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { copyText } from "../desktop/clipboard";
  import { formatError } from "../ui/formatError";
  import { askConfirm } from "../stores/modalStore";
  import { repoStore } from "../stores/repoStore";
  import type { FileBlob } from "../files/types";
  import type { DiffPayload } from "../repos/storeTypes";
  import { parseUnifiedDiff, type AnnotatedDiffLine } from "../diff/wordDiff";
  import { editorFileSaveQueue } from "../files/serialSave";
  import {
    discardDraft,
    documentConflict,
    documentIn,
    documentKey,
    editDocument,
    hasDraft,
    holdDocument,
    isDocumentReadOnly,
    isHeldElsewhere,
    loadDocument,
    openDocuments,
    saveDocument,
  } from "../files/openDocuments";
  import { overwriteNote } from "../files/overwriteNote";
  import { explorerBrowseFolder, isExplorerBrowseFolder } from "../files/explorerFolder";
  import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
  import { CONTEXT_UNKNOWN, type ContextRead } from "../terminal/sessionContext";
  import { getNeighbors, symbolsForFile } from "../codeintel/client";
  import type { CodeintelFileSymbol } from "../codeintel/types";
  import {
    extractDirectCallers,
    formatSymbolLensForAgent,
    pickEnclosingSymbol,
    type DirectCallerEntry,
  } from "../terminal/symbolQuickLens";
  import ExplorerRail from "./files/ExplorerRail.svelte";
  import MediaViewer from "./files/MediaViewer.svelte";
  import type { NoteFileHost } from "../files/pendingAnchor";
  import EditorConflictBanner from "./files/EditorConflictBanner.svelte";
  import EditorGoneBanner from "./files/EditorGoneBanner.svelte";
  import LanguageLogo from "./LanguageLogo.svelte";
  import { isCommitSearchChord } from "../views/commitFilter";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { extractSelectionSeed, triggerFileSearch } from "../files/fileSearchTarget";
  import { htmlViewModeRequest, matchHtmlViewMode } from "../files/htmlPreview";
  import { matchSvgViewMode, svgViewModeRequest } from "../files/svgPreview";

  let {
    tabId,
    repoPath,
    filePath = undefined,
    fallbackPath = undefined,
    snippet = null,
    revealLine = null,
    revealColumn = null,
    revealSeq = 0,
    initialViewMode = "code",
    defaultExplorerOpen = undefined,
    folderMode = false,
    onscreen = false,
    onSelectFile,
    onKeepFile,
    onResolvedPath,
    onOpenInCodeView,
    onOpenExplorerPage,
    onDockToSidebar,
    onSendToAgent,
    agentRepoPath,
  }: {
    tabId: string;
    repoPath: string;
    filePath?: string;
    fallbackPath?: string;
    snippet?: { title: string; content: string } | null;
    revealLine?: number | null;
    revealColumn?: number | null;
    revealSeq?: number;
    initialViewMode?: "code" | "diff";
    defaultExplorerOpen?: boolean;
    folderMode?: boolean;
    onscreen?: boolean;
    onSelectFile?: (path: string, line?: number | null, column?: number | null) => void;
    /** A double-click in this pane's explorer: keep the pane on `path`. */
    onKeepFile?: (path: string) => void;
    onResolvedPath?: (resolvedPath: string) => void;
    onOpenInCodeView?: (path: string, line: number | null) => void;
    /** Shows the full Explorer page; the toolbar button and a double-click on the Explorer card's empty space call it. */
    onOpenExplorerPage?: () => void;
    onDockToSidebar?: () => void;
    onSendToAgent?: (reference: string, checkout?: string) => unknown;
    /** The repository whose terminal and context tray this pane's sends use; `repoPath` is the checkout the file is in. */
    agentRepoPath?: string;
  } = $props();

  // How this pane names itself to the open-file store (`files/openDocuments`),
  // which owns the text, draft and save of every file shown here and on the
  // Code page.
  const holder = $derived(`terminal-file:${tabId}`);

  // Start with the explorer open when opened without a target path or snippet, unless overridden by the docked sidebar.
  let explorerOpen = $state(untrack(() => defaultExplorerOpen ?? (!filePath && !snippet)));
  let explorerTouchedByUser = $state(false);
  let prevDefaultExplorerOpen = $state<boolean | undefined>(untrack(() => defaultExplorerOpen));

  $effect(() => {
    const desired = defaultExplorerOpen;
    const empty = !filePath && !snippet;
    untrack(() => {
      const prev = prevDefaultExplorerOpen;
      prevDefaultExplorerOpen = desired;
      if (desired === false && prev !== false) {
        explorerTouchedByUser = false;
        if (explorerOpen) explorerOpen = false;
        return;
      }
      if (prev === false && desired !== false) {
        if (empty && !explorerTouchedByUser && !explorerOpen) explorerOpen = true;
        return;
      }
      if (desired === undefined || !empty || explorerTouchedByUser) return;
      if (explorerOpen !== desired) explorerOpen = desired;
    });
  });
  let viewMode = $state<"code" | "diff">(untrack(() => (folderMode ? "code" : initialViewMode)));
  // The read this pane asked for, including a retry on `fallbackPath`; the
  // document itself knows only its own read.
  let reading = $state(false);
  let loadError = $state<string | null>(null);
  let diffPayload = $state<DiffPayload | null>(null);
  let diffSource = $state<"unstaged" | "staged">("unstaged");
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffInflight: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let quickLensSymbol = $state<CodeintelFileSymbol | null>(null);
  let quickLensCallers = $state<DirectCallerEntry[]>([]);
  let quickLensTotalCallers = $state(0);
  let lensInflight: AsyncGuard | null = null;
  let copiedPath = $state(false);
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;
  let inflight: AsyncGuard | null = null;

  /** Documents this pane holds (the open file and its fallback), by store key. */
  const held = new Map<string, () => void>();
  /** Every file this pane has shown: the ones whose drafts closing it must answer for. */
  const visited = new Map<string, { repo: string; path: string }>();
  let paneRoot: HTMLDivElement | undefined = $state();

  const doc = $derived(documentIn($openDocuments, repoPath, filePath));
  const activeBlob = $derived(doc?.blob ?? null);
  const effectiveFolderMode = $derived(
    Boolean(folderMode || ($explorerBrowseFolder !== null && isExplorerBrowseFolder(repoPath))),
  );
  const isReadOnly = $derived(
    effectiveFolderMode || Boolean(doc?.readOnly) || isDocumentReadOnly(repoPath, filePath),
  );
  const isExternalRoot = $derived(
    Boolean(
      repoPath &&
        agentRepoPath &&
        !sameRepo(repoPath, agentRepoPath, { caseInsensitive: isCaseInsensitiveFs() }),
    ),
  );
  const externalRootLabel = $derived(
    repoPath ? repoPath.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || repoPath : "",
  );
  const fullDisplayPath = $derived(
    filePath && repoPath ? `${repoPath.replace(/[\\/]+$/, "")}/${filePath}` : (filePath ?? ""),
  );
  const isLoading = $derived(reading || Boolean(doc?.loading));
  const currentDraft = $derived(doc?.draft ?? null);
  const isDirty = $derived(Boolean(currentDraft));
  const activeConflict = $derived(documentConflict(doc));
  const revealTarget = $derived(
    revealSeq > 0 ? { line: revealLine, column: revealColumn, seq: revealSeq } : null,
  );
  const diffLines = $derived<AnnotatedDiffLine[]>(
    diffPayload?.text ? parseUnifiedDiff(diffPayload.text).filter((r) => r.type !== "meta") : [],
  );
  const snippetBlob = $derived<FileBlob | null>(
    !filePath && snippet
      ? {
          path: snippet.title,
          is_binary: false,
          is_image: false,
          mime: "text/plain",
          text: snippet.content,
          invalid_utf8_bytes: 0,
          disk_base: null,
          eol: "lf",
        }
      : null,
  );

  // Hold the shown file (and its fallback) for as long as it is shown, so the
  // store keeps its text loaded and unloads it once no host shows it.
  $effect(() => {
    const repo = repoPath;
    const wanted = new Map<string, string>();
    for (const path of [filePath, fallbackPath]) {
      if (repo && path) wanted.set(documentKey(repo, path), path);
    }
    untrack(() => {
      for (const [key, release] of held) {
        if (wanted.has(key)) continue;
        release();
        held.delete(key);
      }
      for (const [key, path] of wanted) {
        if (!held.has(key)) held.set(key, holdDocument(repo, path, holder));
      }
      if (repo && filePath) visited.set(documentKey(repo, filePath), { repo, path: filePath });
    });
  });

  /**
   * Reads `target` into its document. A read that fails retries on
   * `fallbackPath` (a stack-trace path that missed on a subdirectory) and
   * hands the parent the path that resolved.
   */
  async function loadFile(target: string | undefined, force = false, remount = false) {
    inflight?.cancel();
    if (!repoPath || !target) {
      loadError = null;
      reading = false;
      return;
    }
    const guard = createAsyncGuard();
    inflight = guard;
    reading = true;
    loadError = null;
    const useFolderMode = effectiveFolderMode;
    try {
      const result = await loadDocument(repoPath, target, { force, remount, folderMode: useFolderMode });
      if (!guard.isLive() || result.status !== "failed") return;
      if (fallbackPath && fallbackPath !== target) {
        const fallback = await loadDocument(repoPath, fallbackPath, { force, folderMode: useFolderMode });
        if (!guard.isLive()) return;
        if (fallback.status === "loaded") {
          onResolvedPath?.(fallbackPath);
          return;
        }
      }
      loadError = result.error;
    } finally {
      if (guard.isLive()) reading = false;
    }
  }

  /** Drafts on files this pane showed that no other host shows: the ones closing it would lose. */
  function ownDirtyPaths(): string[] {
    return [...visited.values()]
      .filter((v) => v.repo === repoPath && hasDraft(v.repo, v.path) && !isHeldElsewhere(v.repo, v.path, holder))
      .map((v) => v.path);
  }

  async function loadDiff(targetPath: string | undefined, force = false) {
    if (effectiveFolderMode || !repoPath || !targetPath) {
      diffInflight?.cancel();
      diffPayload = null;
      diffError = null;
      loadedDiffKey = "";
      return;
    }
    const key = `${repoPath}\0${targetPath}`;
    if (!force && key === loadedDiffKey && diffPayload !== null) return;
    diffInflight?.cancel();
    const guard = createAsyncGuard();
    diffInflight = guard;
    diffLoading = true;
    diffError = null;
    try {
      let res = await invoke<DiffPayload>("cmd_get_file_diff", {
        repoPath,
        filePath: targetPath,
        isStaged: false,
        ignoreWhitespace: false,
      });
      if (!guard.isLive()) return;
      let source: "unstaged" | "staged" = "unstaged";
      if (!res.text.trim()) {
        const stagedRes = await invoke<DiffPayload>("cmd_get_file_diff", {
          repoPath,
          filePath: targetPath,
          isStaged: true,
          ignoreWhitespace: false,
        });
        if (!guard.isLive()) return;
        if (stagedRes.text.trim()) {
          res = stagedRes;
          source = "staged";
        }
      }
      diffPayload = res;
      diffSource = source;
      loadedDiffKey = key;
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      diffError = formatError(err);
      diffPayload = null;
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  $effect(() => {
    const target = filePath;
    const repo = repoPath;
    const mode = viewMode;
    const inFolderMode = effectiveFolderMode;
    void repo;
    untrack(() => {
      if (inFolderMode && mode === "diff") {
        viewMode = "code";
      }
      void loadFile(target);
      if (!inFolderMode && mode === "diff" && target) {
        void loadDiff(target);
      }
    });
  });

  // Choosing "Open as Preview" or "Open Code & Preview" for an HTML file
  // switches out of Diff view once per request nonce so toggling back to Diff
  // afterwards isn't snapped back during the request TTL window.
  let lastHandledHtmlModeNonce = 0;
  $effect(() => {
    const req = $htmlViewModeRequest;
    const target = filePath;
    const repo = repoPath;
    if (!req) return;
    untrack(() => {
      const matched = matchHtmlViewMode(req, repo, target);
      if (matched && matched.nonce > lastHandledHtmlModeNonce) {
        lastHandledHtmlModeNonce = matched.nonce;
        if (viewMode === "diff") {
          viewMode = "code";
        }
      }
    });
  });

  let lastHandledSvgModeNonce = 0;
  $effect(() => {
    const req = $svgViewModeRequest;
    const target = filePath;
    const repo = repoPath;
    if (!req) return;
    untrack(() => {
      const matched = matchSvgViewMode(req, repo, target);
      if (matched && matched.nonce > lastHandledSvgModeNonce) {
        lastHandledSvgModeNonce = matched.nonce;
        if (viewMode === "diff") {
          viewMode = "code";
        }
      }
    });
  });

  async function loadQuickLens(
    repo: string,
    targetPath: string | undefined,
    line: number | null,
    mode: "code" | "diff",
    inFolderMode: boolean,
  ) {
    lensInflight?.cancel();
    if (inFolderMode || !repo || !targetPath || mode !== "code" || typeof line !== "number" || line < 1) {
      quickLensSymbol = null;
      quickLensCallers = [];
      quickLensTotalCallers = 0;
      return;
    }
    const guard = createAsyncGuard();
    lensInflight = guard;
    try {
      const headSha = await invoke<string>("cmd_get_head_id", { repoPath: repo });
      if (!guard.isLive() || !headSha) return;
      const page = await symbolsForFile(repo, targetPath, headSha);
      if (!guard.isLive()) return;
      if (!page.available || page.items.length === 0) {
        quickLensSymbol = null;
        quickLensCallers = [];
        quickLensTotalCallers = 0;
        return;
      }
      const enclosing = pickEnclosingSymbol(page.items, line);
      if (!enclosing) {
        quickLensSymbol = null;
        quickLensCallers = [];
        quickLensTotalCallers = 0;
        return;
      }
      quickLensSymbol = enclosing;
      const targetSym = enclosing.qualified_name || enclosing.symbol_name;
      const neighbors = await getNeighbors(repo, [targetSym], 4000, "high");
      if (!guard.isLive()) return;
      const { callers, total } = extractDirectCallers(neighbors, 5);
      quickLensCallers = callers;
      quickLensTotalCallers = total;
    } catch {
      if (!guard.isLive()) return;
      quickLensSymbol = null;
      quickLensCallers = [];
      quickLensTotalCallers = 0;
    }
  }

  $effect(() => {
    const repo = repoPath;
    const target = filePath;
    const line = revealLine;
    const mode = viewMode;
    const inFolderMode = effectiveFolderMode;
    untrack(() => {
      void loadQuickLens(repo, target, line, mode, inFolderMode);
    });
  });

  function chooseFile(path: string, line: number | null = null, column: number | null = null) {
    if (!path) return;
    onSelectFile?.(path, line, column);
  }

  // A link in a note shown here opens in this pane, as a click in its explorer
  // does. Without `onSelectFile` the pane cannot move, and the link takes the
  // Code page's route instead of doing nothing.
  const openLinkedFile = $derived<NoteFileHost | undefined>(
    onSelectFile ? (path, line, column) => chooseFile(path, line, column) : undefined,
  );

  function handleDraftChange(newContent: string, sourceContent: string) {
    if (isReadOnly || !repoPath || !filePath) return;
    editDocument(repoPath, filePath, newContent, sourceContent);
  }

  async function saveFile(
    newContent: string,
    overrideBase?: string | null,
    overwrite = false,
  ): Promise<void> {
    if (isReadOnly) throw new Error("This file is read-only");
    if (!repoPath || !filePath) throw new Error("No active file to save");
    await saveDocument(repoPath, filePath, newContent, { overrideBase, overwrite });
  }

  async function requestDiscardCurrent(): Promise<boolean> {
    const path = filePath;
    const repo = repoPath;
    if (!repo || !path || !hasDraft(repo, path)) return true;
    await editorFileSaveQueue.whenIdle(documentKey(repo, path));
    if (!hasDraft(repo, path)) return true;
    const ok = await askConfirm({
      title: "Discard unsaved edits?",
      message: `Discard the unsaved editor draft for ${path}?`,
      confirmLabel: "Discard unsaved edits",
      cancelLabel: "Keep editing",
    });
    if (!ok) return false;
    discardDraft(repo, path);
    return true;
  }

  async function reloadFromDisk() {
    if (!filePath) return;
    if (!(await requestDiscardCurrent())) return;
    await loadFile(filePath, true, true);
    if (viewMode === "diff" && !effectiveFolderMode) {
      await loadDiff(filePath, true);
    }
  }

  /**
   * A file tree outside this pane just came on screen for this checkout (the
   * dock's Explorer opened): fold this pane's own rail, so one tree shows.
   */
  export function yieldExplorer(): void {
    explorerTouchedByUser = false;
    if (explorerOpen) explorerOpen = false;
  }

  export function setViewMode(mode: "code" | "diff") {
    if (effectiveFolderMode && mode === "diff") {
      viewMode = "code";
      return;
    }
    viewMode = mode;
    if (mode === "diff" && filePath) {
      void loadDiff(filePath, true);
    }
  }

  /**
   * Refreshes the open file or working-tree diff from disk when Follow Agent
   * observes an edit, preserving any unsaved user draft.
   */
  export function reloadIfClean() {
    if (!filePath) return;
    if (!hasDraft(repoPath, filePath)) {
      void loadFile(filePath, true);
    }
    if (viewMode === "diff" && !effectiveFolderMode) {
      void loadDiff(filePath, true);
    }
  }

  async function overwriteCurrent() {
    const path = filePath;
    const draft = currentDraft;
    const conflict = activeConflict;
    if (!path || !draft || !conflict) return;
    if (
      conflict.actual === null &&
      !(await askConfirm({
        title: "Overwrite without a known version?",
        message: `${path} has no recorded disk version. Saving will replace whatever is on disk.`,
        confirmLabel: "Overwrite",
        cancelLabel: "Keep editing",
        destructive: true,
      }))
    ) {
      return;
    }
    try {
      await saveFile(draft.content, conflict.actual, true);
    } catch (err: unknown) {
      loadError = formatError(err);
    }
  }

  async function handleCopyPath() {
    const toCopy = filePath
      ? (isExternalRoot ? fullDisplayPath : filePath)
      : snippet?.content;
    if (!toCopy) return;
    if (await copyText(toCopy)) {
      copiedPath = true;
      if (copiedTimer) clearTimeout(copiedTimer);
      copiedTimer = setTimeout(() => {
        copiedTimer = null;
        copiedPath = false;
      }, 1500);
    }
  }

  export async function confirmClose(): Promise<boolean> {
    const dirtyPaths = ownDirtyPaths();
    if (dirtyPaths.length === 0) return true;
    await editorFileSaveQueue.whenIdle(dirtyPaths.map((p) => documentKey(repoPath, p)));
    const remaining = ownDirtyPaths();
    if (remaining.length === 0) return true;
    const summary = remaining.length <= 3 ? remaining.map((p) => `• ${p}`).join("\n") : `${remaining.length} files`;
    return askConfirm({
      title: "Discard unsaved edits?",
      message: `Closing this file split will discard unsaved drafts:\n${summary}`,
      confirmLabel: "Discard and close",
      cancelLabel: "Keep open",
      destructive: true,
    });
  }

  export async function close(): Promise<void> {
    inflight?.cancel();
    diffInflight?.cancel();
    lensInflight?.cancel();
    // Closing was confirmed: drafts another host still shows are its to keep.
    for (const path of ownDirtyPaths()) discardDraft(repoPath, path);
  }

  export function reveal(): void {
    paneRoot?.querySelector<HTMLElement>("[role='textbox'], input, button")?.focus({ preventScroll: true });
  }

  export function readContext(): Promise<ContextRead> {
    return Promise.resolve(CONTEXT_UNKNOWN);
  }

  export function handleViewChord(event: KeyboardEvent): boolean {
    if (event.defaultPrevented || isImeComposition(event) || !paneRoot) return false;
    if (isCommitSearchChord(event) && triggerFileSearch(paneRoot, "find", extractSelectionSeed(null, paneRoot))) {
      event.preventDefault();
      event.stopPropagation();
      return true;
    }
    if (
      (event.metaKey || event.ctrlKey) &&
      !event.altKey &&
      !event.shiftKey &&
      event.key.toLowerCase() === "g" &&
      triggerFileSearch(paneRoot, "line")
    ) {
      event.preventDefault();
      event.stopPropagation();
      return true;
    }
    return false;
  }

  $effect(() => {
    const el = paneRoot;
    if (!el) return;
    const onKeydown = (e: KeyboardEvent) => {
      handleViewChord(e);
    };
    el.addEventListener("keydown", onKeydown);
    return () => el.removeEventListener("keydown", onKeydown);
  });

  onDestroy(() => {
    inflight?.cancel();
    diffInflight?.cancel();
    lensInflight?.cancel();
    if (copiedTimer) clearTimeout(copiedTimer);
    for (const release of held.values()) release();
    held.clear();
  });
</script>

<div
  bind:this={paneRoot}
  class="h-full w-full flex flex-col min-h-0 min-w-0 bg-background text-xs font-sans overflow-hidden"
  data-terminal-file-pane={tabId}
>
  <div class="shrink-0 flex items-center justify-between gap-1.5 px-2 h-8 select-none">
    <div class="flex items-center gap-1.5 min-w-0">
      {#if !effectiveFolderMode}
        <button
          type="button"
          class="gp-icon-btn p-1! {explorerOpen ? 'text-accent bg-accent/15' : ''}"
          aria-label={explorerOpen ? "Hide file explorer" : "Show file explorer"}
          aria-pressed={explorerOpen}
          title={explorerOpen ? "Hide file tree" : "Browse repository files"}
          data-testid="terminal-file-pane-explorer-toggle"
          onclick={() => {
            explorerTouchedByUser = true;
            explorerOpen = !explorerOpen;
          }}
        >
          {#if explorerOpen}<PanelLeftClose size={13} />{:else}<PanelLeftOpen size={13} />{/if}
        </button>
      {/if}
      {#if filePath}
        <LanguageLogo filePath={filePath} size={13} />
        {#if isExternalRoot}
          <span
            class="px-1.5 py-0.5 rounded bg-surface border border-border/65 font-mono text-micro text-textMuted shrink-0 max-w-32 truncate"
            title={repoPath}
            data-testid="terminal-file-pane-origin"
          >
            {externalRootLabel}
          </span>
        {/if}
        <span class="font-mono text-meta text-textPrimary truncate" title={isExternalRoot ? fullDisplayPath : filePath}>{filePath}</span>
        {#if effectiveFolderMode}
          <span
            class="px-1.5 py-0.5 rounded bg-surface border border-border/65 text-micro text-textMuted shrink-0"
            data-testid="terminal-file-pane-readonly"
          >
            Read-only
          </span>
        {/if}
        {#if isDirty}
          <span class="text-micro font-semibold text-warn shrink-0" role="status">Unsaved</span>
        {/if}
      {:else if snippet}
        <FileText size={13} class="text-accent shrink-0" />
        <span class="font-mono text-meta text-textPrimary truncate" title={snippet.title}>{snippet.title}</span>
        <span class="text-micro text-textMuted shrink-0">Read-only</span>
      {:else}
        <FileText size={13} class="text-textMuted shrink-0" />
        <span class="text-meta text-textMuted truncate">Select a file</span>
      {/if}
    </div>

    <div class="flex items-center gap-1 shrink-0">
      {#if filePath && !effectiveFolderMode}
        <div
          class="inline-flex items-center rounded border border-border/65 bg-background/70 p-0.5 text-micro"
          role="group"
          aria-label="File pane view mode"
        >
          <button
            type="button"
            class="px-1.5 py-0.5 rounded-sm transition-colors {viewMode === 'code'
              ? 'bg-accent/15 text-accent font-medium'
              : 'text-textMuted hover:text-textPrimary'}"
            aria-pressed={viewMode === "code"}
            data-testid="terminal-file-code-toggle"
            onclick={() => setViewMode("code")}
          >
            Code
          </button>
          <button
            type="button"
            class="px-1.5 py-0.5 rounded-sm transition-colors {viewMode === 'diff'
              ? 'bg-accent/15 text-accent font-medium'
              : 'text-textMuted hover:text-textPrimary'}"
            aria-pressed={viewMode === "diff"}
            data-testid="terminal-file-diff-toggle"
            onclick={() => setViewMode("diff")}
          >
            Diff
          </button>
        </div>
      {/if}
      {#if filePath && onSendToAgent}
        <button
          type="button"
          class="gp-btn py-0! px-1.5! text-micro! flex items-center gap-1"
          title={isExternalRoot ? "Insert @full-path into the active agent terminal" : "Insert @path into the active agent terminal"}
          data-testid="terminal-file-send-path"
          onclick={() => {
            if (!filePath) return;
            const refPath = isExternalRoot ? fullDisplayPath : filePath;
            onSendToAgent(`@${refPath} `, isExternalRoot ? (agentRepoPath ?? repoPath) : repoPath);
          }}
        >
          <Send size={10} />
          <span>@file</span>
        </button>
      {/if}
      {#if !filePath && snippet}
        <button
          type="button"
          class="gp-icon-btn p-1!"
          aria-label="Copy command output"
          title="Copy command output"
          onclick={() => void handleCopyPath()}
        >
          {#if copiedPath}<Check size={12} class="text-ok" />{:else}<Copy size={12} />{/if}
        </button>
      {/if}
      {#if filePath}
        <button
          type="button"
          class="gp-icon-btn p-1!"
          aria-label={isExternalRoot ? "Copy full path" : "Copy relative path"}
          title={isExternalRoot ? "Copy full path" : "Copy relative path"}
          data-testid="terminal-file-copy-path"
          onclick={() => void handleCopyPath()}
        >
          {#if copiedPath}<Check size={12} class="text-ok" />{:else}<Copy size={12} />{/if}
        </button>
        <button
          type="button"
          class="gp-icon-btn p-1!"
          aria-label="Refresh file from disk"
          title="Refresh file from disk"
          onclick={() => void reloadFromDisk()}
        >
          <RotateCw size={12} class={isLoading || diffLoading ? "animate-spin" : ""} />
        </button>
        {#if onOpenInCodeView}
          <button
            type="button"
            class="gp-icon-btn p-1!"
            aria-label="Open in Code view"
            title="Open in full Code view"
            data-testid="terminal-file-open-code-view"
            onclick={() => filePath && onOpenInCodeView(filePath, revealLine)}
          >
            <ExternalLink size={12} />
          </button>
        {/if}
      {/if}
      {#if onOpenExplorerPage}
        <button
          type="button"
          class="gp-icon-btn p-1!"
          aria-label="Open the Explorer page"
          title="Open the Explorer page · or double-click empty space in this pane's Explorer"
          data-testid="terminal-file-open-explorer-page"
          onclick={onOpenExplorerPage}
        >
          <Maximize2 size={12} />
        </button>
      {/if}
      {#if onDockToSidebar}
        <button
          type="button"
          class="gp-icon-btn p-1!"
          aria-label="Move to Explorer sidebar"
          title="Dock Explorer into the terminal's left sidebar"
          data-testid="terminal-file-dock-sidebar"
          onclick={() => {
            explorerOpen = false;
            explorerTouchedByUser = false;
            onDockToSidebar();
          }}
        >
          <FolderTree size={12} />
        </button>
      {/if}
    </div>
  </div>

  {#if doc?.error && filePath && repoPath && currentDraft}
    <EditorGoneBanner
      repo={repoPath}
      path={filePath}
      error={doc.error}
      draft={currentDraft.content}
      onSaved={(as) => (onSelectFile ? chooseFile(as) : repoStore.selectFilePath(as))}
    />
  {:else if activeConflict && filePath && currentDraft}
    <EditorConflictBanner
      path={filePath}
      disk={activeBlob?.text ?? ""}
      draft={currentDraft.content}
      unbased={activeConflict.actual === null}
      overwriteNote={activeBlob ? overwriteNote(activeBlob) : null}
      onReload={() => void reloadFromDisk()}
      onOverwrite={() => void overwriteCurrent()}
    />
  {/if}

  {#if loadError && !(doc?.error && currentDraft)}
    <div
      class="shrink-0 px-3 py-1.5 bg-danger/10 text-danger text-meta flex items-start gap-1.5"
      role="alert"
      data-testid="terminal-file-pane-error"
    >
      <AlertCircle size={12} class="shrink-0 mt-0.5" />
      <span class="flex-1 wrap-break-word">{loadError}</span>
      <button type="button" class="text-xs hover:text-textPrimary" aria-label="Dismiss" onclick={() => (loadError = null)}>✕</button>
    </div>
  {/if}

  <div class="flex-1 min-h-0 flex overflow-hidden">
    {#if explorerOpen && onscreen && !effectiveFolderMode}
      <!-- Justified: the double-click is a mouse shortcut for the toolbar's
           "Open the Explorer page" button; opensExplorerPage leaves the
           rail's rows, fields and controls their own double-click. -->
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        class="gp-float-card w-56 max-w-[45%] shrink-0"
        data-terminal-file-explorer-card
        ondblclick={(event) => {
          if (onOpenExplorerPage && opensExplorerPage(event)) onOpenExplorerPage();
        }}
      >
        <ExplorerRail
          {repoPath}
          selectedFile={filePath ?? null}
          onSelectFile={(p, line, col) => chooseFile(p, line ?? null, col ?? null)}
          onPinFile={(p) => {
            chooseFile(p);
            onKeepFile?.(p);
          }}
          onSelectMatch={(p, line, col) => chooseFile(p, line, col)}
        />
      </div>
    {/if}

    <div class="flex-1 min-w-0 min-h-0 h-full overflow-hidden">
      {#if !filePath && snippet && snippetBlob}
        <MediaViewer
          filePath={snippet.title}
          blob={snippetBlob}
          {repoPath}
          readOnly={true}
          {revealTarget}
          revealScope={holder}
          onSendSelectionToAgent={onSendToAgent}
          onOpenLinkedFile={openLinkedFile}
        />
      {:else if !filePath}
        <div class="h-full flex flex-col items-center justify-center gap-2 p-4 text-center text-textMuted text-xs">
          <FileText size={18} />
          <span>Choose a file from the explorer, or click any file path in a terminal session.</span>
        </div>
      {:else if viewMode === "diff"}
        <div class="h-full w-full flex flex-col min-h-0 overflow-hidden" data-testid="terminal-file-diff-view">
          {#if isDirty}
            <div class="shrink-0 px-2.5 py-1 bg-warn/10 text-warn text-micro">
              Showing working-tree diff on disk (unsaved editor draft is preserved in Code mode).
            </div>
          {/if}
          {#if diffPayload?.truncated}
            <div class="shrink-0 px-2.5 py-1 bg-warn/10 text-warn text-micro">
              Diff truncated{diffPayload.truncation_reason ? `: ${diffPayload.truncation_reason}` : "."}
            </div>
          {/if}
          {#if diffSource === "staged" && diffLines.length > 0}
            <div class="shrink-0 px-2.5 py-1 text-textMuted text-micro">
              Showing staged diff (working tree matches index).
            </div>
          {/if}
          {#if diffError}
            <div class="p-3 text-danger text-meta" role="alert">{diffError}</div>
          {:else if diffLoading && !diffPayload}
            <div class="h-full flex items-center justify-center text-textMuted text-xs">
              Loading diff for {filePath}…
            </div>
          {:else if diffLines.length === 0}
            <div class="h-full flex flex-col items-center justify-center gap-1.5 p-4 text-center text-textMuted text-xs">
              <span>No uncommitted working-tree or staged changes in <code class="font-mono text-textPrimary">{filePath}</code>.</span>
              <button
                type="button"
                class="gp-btn py-0.5! px-2! text-micro!"
                onclick={() => setViewMode("code")}
              >
                View full file
              </button>
            </div>
          {:else}
            <div class="flex-1 min-h-0 overflow-auto font-mono text-meta leading-5">
              {#each diffLines as row}
                {#if row.type === "hdr"}
                  <div class="px-2.5 py-0.5 bg-accent/10 text-accent select-text">
                    {row.content}
                  </div>
                {:else if row.type === "binary"}
                  <div class="px-2.5 py-1 text-textMuted italic">{row.content}</div>
                {:else if row.newNo}
                  <button
                    type="button"
                    class="w-full text-left flex items-stretch select-text cursor-pointer hover:brightness-110 {row.type === 'add'
                      ? 'bg-ok/12 text-ok'
                      : 'text-textPrimary/90'}"
                    title={`Jump to line ${row.newNo} in Code view`}
                    onclick={() => {
                      if (row.newNo && filePath) {
                        setViewMode("code");
                        chooseFile(filePath, row.newNo, 1);
                      }
                    }}
                  >
                    <span class="w-10 shrink-0 px-1.5 text-right text-micro text-faint tabular-nums select-none bg-surface/30">
                      {row.oldNo ?? ""}
                    </span>
                    <span class="w-10 shrink-0 px-1.5 text-right text-micro text-faint tabular-nums select-none bg-surface/40">
                      {row.newNo ?? ""}
                    </span>
                    <span class="w-4 shrink-0 text-center select-none text-textMuted">
                      {row.type === "add" ? "+" : " "}
                    </span>
                    <pre class="m-0 pr-3 whitespace-pre">{row.content}</pre>
                  </button>
                {:else}
                  <div
                    class="flex items-stretch select-text {row.type === 'del'
                      ? 'bg-danger/12 text-danger'
                      : 'text-textPrimary/90'}"
                  >
                    <span class="w-10 shrink-0 px-1.5 text-right text-micro text-faint tabular-nums select-none bg-surface/30">
                      {row.oldNo ?? ""}
                    </span>
                    <span class="w-10 shrink-0 px-1.5 text-right text-micro text-faint tabular-nums select-none bg-surface/40">
                      {row.newNo ?? ""}
                    </span>
                    <span class="w-4 shrink-0 text-center select-none text-textMuted">
                      {row.type === "del" ? "-" : " "}
                    </span>
                    <pre class="m-0 pr-3 whitespace-pre">{row.content}</pre>
                  </div>
                {/if}
              {/each}
            </div>
          {/if}
        </div>
      {:else if isLoading && !activeBlob}
        <div class="h-full flex items-center justify-center text-textMuted text-xs">
          Loading {filePath}…
        </div>
      {:else if activeBlob}
        <div class="h-full w-full flex flex-col min-h-0 overflow-hidden">
          {#if quickLensSymbol && filePath && !activeBlob.is_binary && !activeBlob.is_image}
            <div
              class="shrink-0 flex items-center justify-between gap-2 px-2.5 py-1 text-micro"
              data-testid="terminal-file-quick-lens"
            >
              <div class="flex items-center gap-1.5 min-w-0 overflow-x-auto">
                <span class="font-mono font-medium text-accent shrink-0">
                  {quickLensSymbol.symbol_name}
                </span>
                <span class="text-textMuted shrink-0">
                  L{quickLensSymbol.span_start_line}–{quickLensSymbol.span_end_line}
                </span>
                {#if quickLensCallers.length > 0}
                  <span class="text-textMuted shrink-0">· Callers ({quickLensTotalCallers}):</span>
                  {#each quickLensCallers as caller}
                    <button
                      type="button"
                      class="px-1.5 py-0.5 rounded bg-background/80 border border-border/65 font-mono text-textPrimary hover:border-accent/65 hover:text-accent shrink-0"
                      title={`Open caller ${caller.qualifiedSymbol} (${caller.filePath})`}
                      onclick={() => chooseFile(caller.filePath, null, null)}
                    >
                      {caller.symbol}
                    </button>
                  {/each}
                {:else}
                  <span class="text-textMuted shrink-0">· 0 indexed direct callers</span>
                {/if}
              </div>
              {#if onSendToAgent}
                <button
                  type="button"
                  class="gp-btn py-0! px-1.5! text-micro! shrink-0"
                  title="Send symbol span and direct callers to active agent"
                  data-testid="terminal-file-send-symbol-lens"
                  onclick={() =>
                    filePath &&
                    quickLensSymbol &&
                    onSendToAgent(
                      formatSymbolLensForAgent({
                        filePath: isExternalRoot ? fullDisplayPath : filePath,
                        symbol: quickLensSymbol,
                        callers: quickLensCallers,
                        totalCallers: quickLensTotalCallers,
                      }),
                      isExternalRoot ? (agentRepoPath ?? repoPath) : repoPath,
                    )}
                >
                  @symbol
                </button>
              {/if}
            </div>
          {/if}
          <div class="flex-1 min-h-0 overflow-hidden">
            <MediaViewer
              {filePath}
              blob={activeBlob}
              {repoPath}
              readOnly={isReadOnly}
              folderMode={effectiveFolderMode}
              draftContent={currentDraft?.content ?? null}
              dirty={isDirty}
              onSave={(content) => saveFile(content)}
              onDraftChange={handleDraftChange}
              onRequestDiscard={requestDiscardCurrent}
              {revealTarget}
              revealScope={holder}
              onSendSelectionToAgent={onSendToAgent}
              agentSend={agentRepoPath ? { repoPath: agentRepoPath, checkout: repoPath } : undefined}
              onOpenLinkedFile={openLinkedFile}
            />
          </div>
        </div>
      {:else if doc?.error && !loadError}
        <!-- A reload after a change on disk failed: the file was deleted, say. -->
        <div role="alert" class="h-full flex items-center justify-center p-4 text-center text-danger text-xs">
          <span class="min-w-0 wrap-break-word">Couldn't read this file. {doc.error}</span>
        </div>
      {/if}
    </div>
  </div>
</div>
