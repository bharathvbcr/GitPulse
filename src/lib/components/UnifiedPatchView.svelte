<script lang="ts">
  import { FileDiff, Filter, WrapText } from "@lucide/svelte";
  import { buildCommentIndex } from "../diff/commentIndex";
  import {
    computeUnifiedPatchModel,
    type ParsedUnifiedPatchModel,
    type PrecomputedPatchFile,
  } from "../diff/diffWorker";
  import {
    DiffRequestCancelledError,
    getSharedDiffWorkerClient,
  } from "../diff/diffWorkerClient";
  import type { AddReviewCommentInput, ReviewComment } from "../diff/reviewComments";
  import type { UnifiedFileStatus } from "../diff/unifiedPatch";
  import type { PrDiffFileChunk, PrDiffManifest } from "../github/types";
  import VirtualizedDiffBody, {
    type VirtualizedDiffRow,
  } from "./VirtualizedDiffBody.svelte";

  interface Props {
    patch?: string;
    manifest?: PrDiffManifest | null;
    loadFileChunk?: (
      filePath: string,
      startLine: number,
      maxLines: number,
    ) => Promise<PrDiffFileChunk>;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
  }

  let {
    patch = "",
    manifest = null,
    loadFileChunk,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    onAddComment,
    onRemoveComment,
  }: Props = $props();

  const CHUNK_LINES = 400;
  const workerClient = getSharedDiffWorkerClient();

  let wrapping = $state(false);
  let fileFilter = $state("");
  let expandedMap = $state<Record<string, boolean>>({});

  interface StreamedFileState {
    rawPatch: string;
    parsed: PrecomputedPatchFile | null;
    loadedLines: number;
    totalLines: number;
    nextStartLine: number;
    hasMore: boolean;
    loading: boolean;
    error: string | null;
  }

  let streamedFiles = $state<Record<string, StreamedFileState>>({});
  const inFlightChunkRequests = new Set<string>();
  let workerParsedModel = $state<ParsedUnifiedPatchModel | null>(null);
  let activePatchRequestId: number | null = null;

  // Synchronous fallback for SSR / headless test environments where Worker is
  // unavailable; in browser contexts, large patches parse off the main thread.
  const syncModel = $derived(
    manifest || !patch || typeof Worker !== "undefined"
      ? null
      : computeUnifiedPatchModel(patch),
  );

  $effect(() => {
    const raw = patch;
    if (manifest) {
      if (activePatchRequestId !== null) {
        workerClient.cancel(activePatchRequestId);
        activePatchRequestId = null;
      }
      workerParsedModel = null;
      return;
    }
    if (!raw) {
      workerParsedModel = { files: [], totalAdditions: 0, totalDeletions: 0 };
      return;
    }
    if (typeof Worker === "undefined") {
      workerParsedModel = null;
      return;
    }
    if (activePatchRequestId !== null) {
      workerClient.cancel(activePatchRequestId);
    }
    const { id, promise } = workerClient.parsePatch(raw);
    activePatchRequestId = id;
    promise
      .then((res) => {
        if (activePatchRequestId === id) {
          workerParsedModel = res;
          activePatchRequestId = null;
        }
      })
      .catch((err) => {
        if (err instanceof DiffRequestCancelledError) return;
        if (activePatchRequestId === id) {
          workerParsedModel = computeUnifiedPatchModel(raw);
          activePatchRequestId = null;
        }
      });
    return () => {
      if (activePatchRequestId === id) {
        workerClient.cancel(id);
        activePatchRequestId = null;
      }
    };
  });

  const patchModel = $derived<ParsedUnifiedPatchModel>(
    syncModel ?? workerParsedModel ?? { files: [], totalAdditions: 0, totalDeletions: 0 },
  );

  const commentIndex = $derived(buildCommentIndex(comments));

  interface DisplayFileMeta {
    key: string;
    path: string;
    oldPath: string | null;
    status: UnifiedFileStatus;
    additions: number;
    deletions: number;
    binary: boolean;
    totalLines: number;
    inlineFile: PrecomputedPatchFile | null;
  }

  function normalizeStatus(status: string, binary: boolean): UnifiedFileStatus {
    if (binary || status === "binary") return "binary";
    if (status === "added" || status === "deleted" || status === "renamed") return status;
    return "modified";
  }

  const allFiles = $derived.by<DisplayFileMeta[]>(() => {
    if (manifest) {
      return manifest.files.map((entry, idx) => ({
        key: `${idx}:${entry.path}`,
        path: entry.path,
        oldPath: entry.old_path,
        status: normalizeStatus(entry.status, entry.binary),
        additions: entry.additions,
        deletions: entry.deletions,
        binary: entry.binary,
        totalLines: entry.line_count,
        inlineFile: null,
      }));
    }
    return patchModel.files.map((file, idx) => ({
      key: `${idx}:${file.path}`,
      path: file.path,
      oldPath: file.oldPath,
      status: file.status,
      additions: file.additions,
      deletions: file.deletions,
      binary: file.binary,
      totalLines: file.totalLines,
      inlineFile: file,
    }));
  });

  const filteredFiles = $derived.by(() => {
    const query = fileFilter.trim().toLowerCase();
    if (!query) return allFiles;
    return allFiles.filter(
      (file) =>
        file.path.toLowerCase().includes(query) ||
        (file.oldPath?.toLowerCase().includes(query) ?? false),
    );
  });

  const totals = $derived.by(() => {
    if (manifest) {
      return {
        additions: manifest.total_additions,
        deletions: manifest.total_deletions,
      };
    }
    return {
      additions: patchModel.totalAdditions,
      deletions: patchModel.totalDeletions,
    };
  });

  const effectiveTotalBytes = $derived(manifest ? manifest.total_bytes : totalBytes);

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  async function requestChunk(filePath: string, startLine: number) {
    if (!loadFileChunk) return;
    const reqKey = `${filePath}:${startLine}`;
    if (inFlightChunkRequests.has(reqKey)) return;
    inFlightChunkRequests.add(reqKey);

    const prev = streamedFiles[filePath];
    streamedFiles = {
      ...streamedFiles,
      [filePath]: {
        rawPatch: prev?.rawPatch ?? "",
        parsed: prev?.parsed ?? null,
        loadedLines: prev?.loadedLines ?? 0,
        totalLines: prev?.totalLines ?? 0,
        nextStartLine: prev?.nextStartLine ?? startLine,
        hasMore: prev?.hasMore ?? true,
        loading: true,
        error: null,
      },
    };

    try {
      const chunk = await loadFileChunk(filePath, startLine, CHUNK_LINES);
      const current = streamedFiles[filePath];
      const nextRaw =
        startLine === 0 || !current?.rawPatch
          ? chunk.patch
          : `${current.rawPatch}${current.rawPatch.endsWith("\n") ? "" : "\n"}${chunk.patch}`;
      const { promise } = workerClient.parsePatch(nextRaw);
      const parsedModel = await promise;
      const parsedFile = parsedModel.files[0] ?? null;

      streamedFiles = {
        ...streamedFiles,
        [filePath]: {
          rawPatch: nextRaw,
          parsed: parsedFile,
          loadedLines: chunk.next_start_line,
          totalLines: chunk.total_lines,
          nextStartLine: chunk.next_start_line,
          hasMore: chunk.has_more,
          loading: false,
          error: null,
        },
      };
    } catch (err) {
      const prevAfter = streamedFiles[filePath];
      const message = err instanceof Error ? err.message : String(err);
      streamedFiles = {
        ...streamedFiles,
        [filePath]: {
          rawPatch: prevAfter?.rawPatch ?? "",
          parsed: prevAfter?.parsed ?? null,
          loadedLines: prevAfter?.loadedLines ?? 0,
          totalLines: prevAfter?.totalLines ?? 0,
          nextStartLine: prevAfter?.nextStartLine ?? startLine,
          hasMore: prevAfter?.hasMore ?? false,
          loading: false,
          error: message,
        },
      };
    } finally {
      inFlightChunkRequests.delete(reqKey);
    }
  }

  // Reset expansion state when the underlying diff/manifest identity changes.
  const sourceIdentity = $derived(
    manifest ? `manifest:${manifest.number}:${manifest.head_oid}:${manifest.total_files}` : `patch:${patch.length}:${allFiles.length}`,
  );

  $effect(() => {
    void sourceIdentity;
    const initial: Record<string, boolean> = {};
    const expandAll = allFiles.length <= defaultExpandLimit;
    for (let i = 0; i < allFiles.length; i += 1) {
      initial[allFiles[i].key] = expandAll || i < 2;
    }
    expandedMap = initial;
    streamedFiles = {};
    inFlightChunkRequests.clear();
    fileFilter = "";

    if (manifest && loadFileChunk) {
      for (let i = 0; i < allFiles.length; i += 1) {
        const file = allFiles[i];
        if (initial[file.key] && !file.binary) {
          void requestChunk(file.path, 0);
        }
      }
    }
  });

  function isExpanded(key: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    return allFiles.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  function toggleFile(key: string) {
    const nextOpen = !isExpanded(key);
    expandedMap = { ...expandedMap, [key]: nextOpen };
    if (nextOpen && manifest && loadFileChunk) {
      const target = allFiles.find((f) => f.key === key);
      if (target && !target.binary && !streamedFiles[target.path]) {
        void requestChunk(target.path, 0);
      }
    }
  }

  function setAllExpanded(open: boolean) {
    const next: Record<string, boolean> = {};
    for (let i = 0; i < allFiles.length; i += 1) {
      next[allFiles[i].key] = open;
    }
    expandedMap = next;
    if (open && manifest && loadFileChunk) {
      // Load the first few expanded files immediately; remaining expanded files
      // stream on demand via their chunk sentinel rows as they scroll into view.
      let eager = 0;
      for (const file of allFiles) {
        if (!file.binary && !streamedFiles[file.path]) {
          if (eager < 4) {
            void requestChunk(file.path, 0);
            eager += 1;
          }
        }
      }
    }
  }

  const virtualRows = $derived.by<VirtualizedDiffRow[]>(() => {
    const rows: VirtualizedDiffRow[] = [];

    for (const file of filteredFiles) {
      const open = isExpanded(file.key);
      rows.push({
        kind: "file-header",
        rowKey: `hdr:${file.key}`,
        fileKey: file.key,
        path: file.path,
        oldPath: file.oldPath,
        status: file.status,
        additions: file.additions,
        deletions: file.deletions,
        binary: file.binary,
        expanded: open,
      });

      if (!open) continue;

      if (file.binary) {
        rows.push({
          kind: "notice",
          rowKey: `bin:${file.key}`,
          filePath: file.path,
          text: "Binary file differs.",
        });
        continue;
      }

      if (manifest) {
        const state = streamedFiles[file.path];
        if (!state) {
          rows.push({
            kind: "chunk-sentinel",
            rowKey: `sentinel:${file.key}:0`,
            filePath: file.path,
            loadedLines: 0,
            totalLines: file.totalLines,
            nextStartLine: 0,
            loading: false,
          });
          continue;
        }
        if (state.error) {
          rows.push({
            kind: "notice",
            rowKey: `err:${file.key}`,
            filePath: file.path,
            text: `Failed to load diff chunk: ${state.error}`,
          });
          continue;
        }
        if (state.loading && !state.parsed) {
          rows.push({
            kind: "notice",
            rowKey: `loading:${file.key}`,
            filePath: file.path,
            text: `Loading ${file.path}…`,
          });
          continue;
        }
        const parsed = state.parsed;
        if (!parsed || parsed.hunks.length === 0) {
          rows.push({
            kind: "notice",
            rowKey: `empty:${file.key}`,
            filePath: file.path,
            text: "No line hunks (mode/rename change only).",
          });
        } else {
          for (let hunkIdx = 0; hunkIdx < parsed.hunks.length; hunkIdx += 1) {
            const hunk = parsed.hunks[hunkIdx];
            rows.push({
              kind: "hunk-header",
              rowKey: `hunk:${file.key}:${hunkIdx}`,
              filePath: file.path,
              header: hunk.header,
            });
            for (let lineIdx = 0; lineIdx < hunk.lines.length; lineIdx += 1) {
              rows.push({
                kind: "line",
                rowKey: `${file.key}:${hunkIdx}:${lineIdx}`,
                filePath: file.path,
                line: hunk.lines[lineIdx],
              });
            }
          }
        }
        if (state.hasMore) {
          rows.push({
            kind: "chunk-sentinel",
            rowKey: `sentinel:${file.key}:${state.nextStartLine}`,
            filePath: file.path,
            loadedLines: state.loadedLines,
            totalLines: state.totalLines || file.totalLines,
            nextStartLine: state.nextStartLine,
            loading: state.loading,
          });
        }
      } else {
        const parsed = file.inlineFile;
        if (!parsed || parsed.hunks.length === 0) {
          rows.push({
            kind: "notice",
            rowKey: `empty:${file.key}`,
            filePath: file.path,
            text: "No line hunks (mode/rename change only).",
          });
          continue;
        }
        for (let hunkIdx = 0; hunkIdx < parsed.hunks.length; hunkIdx += 1) {
          const hunk = parsed.hunks[hunkIdx];
          rows.push({
            kind: "hunk-header",
            rowKey: `hunk:${file.key}:${hunkIdx}`,
            filePath: file.path,
            header: hunk.header,
          });
          for (let lineIdx = 0; lineIdx < hunk.lines.length; lineIdx += 1) {
            rows.push({
              kind: "line",
              rowKey: `${file.key}:${hunkIdx}:${lineIdx}`,
              filePath: file.path,
              line: hunk.lines[lineIdx],
            });
          }
        }
      }
    }

    return rows;
  });
</script>

<div class="space-y-2 text-meta">
  {#if redacted || truncated}
    <div class="flex flex-wrap items-center gap-2 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-text">
      {#if redacted}
        <span>Potential secrets/env values were redacted before rendering this diff.</span>
      {/if}
      {#if truncated}
        <span>
          {#if effectiveTotalBytes && effectiveTotalBytes > 0}
            Diff preview truncated (total size {formatByteCount(effectiveTotalBytes)}).
          {:else}
            Diff output exceeded the inline preview cap and was truncated.
          {/if}
        </span>
      {/if}
    </div>
  {/if}

  {#if allFiles.length === 0}
    <div class="flex items-center gap-2 rounded border border-border px-3 py-3 text-textMuted">
      <FileDiff size={14} />
      <span>{emptyMessage}</span>
    </div>
  {:else}
    <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
      <span>
        {allFiles.length.toLocaleString()} {allFiles.length === 1 ? "file" : "files"} ·
        <span class="text-ok">+{totals.additions.toLocaleString()}</span>
        <span class="mx-0.5">/</span>
        <span class="text-danger">−{totals.deletions.toLocaleString()}</span>
        {#if effectiveTotalBytes && effectiveTotalBytes > 0}
          <span class="ml-1 opacity-75">({formatByteCount(effectiveTotalBytes)})</span>
        {/if}
      </span>
      <span class="flex items-center gap-1">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          aria-pressed={wrapping}
          title={wrapping ? "Disable word wrap" : "Enable word wrap"}
          onclick={() => (wrapping = !wrapping)}
        >
          <WrapText size={11} />
          <span>Wrap</span>
        </button>
        {#if allFiles.length > 1}
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(true)}>
            Expand all
          </button>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(false)}>
            Collapse all
          </button>
        {/if}
      </span>
    </div>

    {#if allFiles.length > 4}
      <div class="flex items-center gap-1.5 rounded border border-border/65 bg-background px-2 py-1">
        <Filter size={11} class="shrink-0 text-textMuted" />
        <input
          bind:value={fileFilter}
          type="text"
          placeholder="Filter files…"
          aria-label="Filter changed files"
          class="flex-1 min-w-0 bg-transparent text-micro text-text outline-none placeholder:text-textMuted"
        />
      </div>
    {/if}

    <VirtualizedDiffBody
      items={virtualRows}
      rowHeight={20}
      {wrapping}
      variableHeight={true}
      overscan={20}
      {commentIndex}
      onToggleFile={toggleFile}
      {onAddComment}
      {onRemoveComment}
      onRequestChunk={manifest && loadFileChunk ? (fp, start) => void requestChunk(fp, start) : undefined}
      class="max-h-[70vh] min-h-[120px] rounded border border-border bg-background"
    />
  {/if}
</div>
