<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  // Each viewer stays deferred in a chunk of its own until opened. Module
  // scope: the loader identity is LazyMount's cache key.
  export const loadTable = () => import("./TableView.svelte");
  export const loadJson = () => import("./JsonTreeView.svelte");
  export const loadNotebook = () => import("./NotebookView.svelte");
</script>

<script lang="ts">
  /**
   * CSV/TSV, JSON and notebooks: a preview with the source editor one click
   * away. The editor is the same `CodeViewer` with the same props a plain text
   * file gets, so drafts, saving, conflicts and reveals have one owner.
   */
  import { tick, untrack } from "svelte";
  import Code from "@lucide/svelte/icons/code";
  import Eye from "@lucide/svelte/icons/eye";
  import {
    recalledPreviewMode,
    rememberPreviewMode,
    type PreviewMode,
    type TextPreviewFormat,
  } from "../../../files/preview/formats";
  import { REVEAL_TTL_MS, requestReveal, revealIsFor, revealRequest } from "../../../files/revealRequests";
  import {
    fileSearchControl,
    triggerFileSearch,
    type FileSearchController,
  } from "../../../files/fileSearchTarget";
  import type { LineEnding } from "../../../files/types";
  import LazyMount from "../../LazyMount.svelte";
  import ScrollCue from "../../ScrollCue.svelte";
  import CodeViewer from "../CodeViewer.svelte";

  let {
    format,
    filePath,
    blob,
    repoPath = null,
    readOnly = false,
    folderMode = false,
    draftContent = null,
    dirty = false,
    onSave,
    onDraftChange,
    onRequestDiscard,
    revealTarget = null,
    revealScope = null,
    onSendSelectionToAgent,
    agentSend,
  }: {
    format: TextPreviewFormat;
    filePath: string;
    blob: {
      text?: string | null;
      base64?: string | null;
      invalid_utf8_bytes?: number;
      disk_base?: string | null;
      eol?: LineEnding | null;
    };
    repoPath?: string | null;
    readOnly?: boolean;
    folderMode?: boolean;
    draftContent?: string | null;
    dirty?: boolean;
    onSave?: (newContent: string) => Promise<void>;
    onDraftChange?: (newContent: string, sourceContent: string) => void;
    onRequestDiscard?: () => Promise<boolean>;
    revealTarget?: { line: number | null; column?: number | null; seq: number } | null;
    /** Which viewer this is to `revealRequests`; null on the Code page. */
    revealScope?: string | null;
    onSendSelectionToAgent?: (reference: string, checkout?: string) => unknown;
    agentSend?: { repoPath: string; checkout: string };
  } = $props();

  const NAMES: Record<TextPreviewFormat, string> = { table: "Table", json: "Tree", notebook: "Notebook" };

  const sourceContent = $derived(blob.text || "");
  // The JSON tree reads the draft itself; the table and the notebook are read from disk.
  const draftNotShown = $derived(
    format !== "json" && dirty && draftContent !== null && draftContent !== sourceContent,
  );

  let bar: HTMLDivElement | undefined = $state();
  let root: HTMLDivElement | undefined = $state();

  function pendingReveal(path: string, handledSeq: number): boolean {
    const request = $revealRequest;
    return (
      (revealTarget !== null && revealTarget.line !== null && revealTarget.seq > handledSeq) ||
      (revealIsFor(request, path, revealScope) && Date.now() - request.at <= REVEAL_TTL_MS)
    );
  }

  let mode = $state<PreviewMode>(
    untrack(() => (pendingReveal(filePath, 0) ? "source" : recalledPreviewMode(format))),
  );
  let handledSeq = untrack(() => revealTarget?.seq ?? 0);

  function choose(next: PreviewMode) {
    mode = next;
    rememberPreviewMode(format, next);
  }

  // The viewer instance is reused across files.
  let shownFile = untrack(() => `${repoPath ?? ""}\0${filePath}`);
  $effect.pre(() => {
    const file = `${repoPath ?? ""}\0${filePath}`;
    if (file === shownFile) return;
    shownFile = file;
    untrack(() => {
      mode = recalledPreviewMode(format);
      handledSeq = 0;
    });
  });

  // A line can only be shown in the source. This is a visit, not a preference,
  // so the remembered choice stays as it was. `CodeViewer` takes the request.
  $effect.pre(() => {
    void $revealRequest;
    void revealTarget;
    const path = filePath;
    untrack(() => {
      if (!pendingReveal(path, handledSeq)) return;
      handledSeq = Math.max(handledSeq, revealTarget?.seq ?? 0);
      mode = "source";
    });
  });

  function goToLine(line: number, column: number) {
    requestReveal(filePath, line, column, Date.now(), revealScope);
  }

  // In the preview, Find goes to the preview's own filter where it has one and
  // to the source otherwise. In the source, CodeViewer registers itself.
  const search = $derived<FileSearchController | null>(
    mode === "preview"
      ? {
          canGoToLine: true,
          openFind(seed?: string) {
            const filter = root?.querySelector<HTMLInputElement>("[data-preview-filter]");
            if (filter) {
              filter.focus();
              filter.select();
              return;
            }
            mode = "source";
            void tick().then(() => triggerFileSearch(root, "find", seed));
          },
          openLine() {
            mode = "source";
            void tick().then(() => triggerFileSearch(root, "line"));
          },
        }
      : null,
  );
</script>

<div
  bind:this={root}
  use:fileSearchControl={search}
  class="flex-1 flex flex-col h-full w-full min-h-0 min-w-0 overflow-hidden bg-background font-sans text-xs"
  data-testid="text-format-viewer"
  data-format={format}
>
  <div class="relative shrink-0 select-none" data-tip-place="above" data-preview-toolbar>
    <div bind:this={bar} class="gp-header-scroll">
      <div class="flex items-center gap-2 px-3 py-1.5 min-w-max w-full">
        <div class="gp-segmented" role="group" aria-label="View mode">
          <button
            type="button"
            class="gp-seg-btn flex items-center gap-1.5"
            aria-pressed={mode === "preview"}
            data-active={mode === "preview"}
            data-testid="preview-mode-preview"
            onclick={() => choose("preview")}
          >
            <Eye size={12} />
            <span>{NAMES[format]}</span>
          </button>
          <button
            type="button"
            class="gp-seg-btn flex items-center gap-1.5"
            aria-pressed={mode === "source"}
            data-active={mode === "source"}
            data-testid="preview-mode-source"
            onclick={() => choose("source")}
          >
            <Code size={12} />
            <span>Source</span>
          </button>
        </div>
      </div>
    </div>
    <ScrollCue target={bar} axis="x" />
  </div>

  {#if mode === "source"}
    <div class="grid grid-rows-[minmax(0,1fr)] grid-cols-[minmax(0,1fr)] flex-1 min-h-0 min-w-0 overflow-hidden">
      <CodeViewer
        repoPath={readOnly || folderMode ? null : repoPath}
        {filePath}
        content={sourceContent}
        eol={blob.eol ?? null}
        invalidUtf8Bytes={blob.invalid_utf8_bytes ?? 0}
        diskBase={blob.disk_base ?? null}
        {readOnly}
        {draftContent}
        {dirty}
        {onSave}
        {onDraftChange}
        {onRequestDiscard}
        {revealTarget}
        {revealScope}
        {onSendSelectionToAgent}
        {agentSend}
      />
    </div>
  {:else}
    {#if draftNotShown}
      <div class="shrink-0 mx-3! mb-1.5! gp-notice text-meta flex items-center justify-between gap-2" data-tone="warn" role="status" data-testid="preview-draft-notice">
        <span>This shows the saved file. Your unsaved edits are not in it.</span>
        <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => choose("source")}>
          Show my edits
        </button>
      </div>
    {/if}
    {#if format === "json"}
      <LazyMount
        load={loadJson}
        name="The JSON tree"
        props={{ filePath, repoPath, text: draftContent ?? sourceContent, onGoToLine: goToLine }}
      />
    {:else}
      <LazyMount
        load={format === "table" ? loadTable : loadNotebook}
        name={format === "table" ? "The table view" : "The notebook view"}
        props={{
          filePath,
          repoPath,
          folderMode,
          version: blob.disk_base ?? blob.text ?? "",
          onOpenSource: () => choose("source"),
        }}
      />
    {/if}
  {/if}
</div>
