<script lang="ts">
  import { ChevronDown, ChevronRight, Columns2, FileDiff, Filter, MessageSquarePlus, Rows3, Trash2 } from "@lucide/svelte";
  import { buildUnifiedSplitRows, splitUnifiedPatch, type UnifiedFileStatus } from "../diff/unifiedPatch";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";

  interface Props {
    patch: string;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    /** Diff layout mode; defaults to `"unified"` to preserve existing callers. */
    layout?: "unified" | "split";
    /**
     * When set (e.g. inside the PR review drawer alongside `DiffFileRail`),
     * renders only the selected file expanded without multi-file accordion chrome.
     */
    selectedPath?: string | null;
  }

  let {
    patch,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    onAddComment,
    onRemoveComment,
    layout = $bindable<"unified" | "split">("unified"),
    selectedPath = null,
  }: Props = $props();

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
  } | null>(null);
  let draftNote = $state("");

  function submitDraftComment() {
    if (!draftAnchor || !onAddComment || !draftNote.trim()) return;
    onAddComment({
      filePath: draftAnchor.filePath,
      startLine: draftAnchor.lineNumber,
      endLine: draftAnchor.lineNumber,
      side: draftAnchor.side,
      snippet: draftAnchor.snippet,
      note: draftNote.trim(),
    });
    draftAnchor = null;
    draftNote = "";
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  const files = $derived(splitUnifiedPatch(patch));
  let fileFilter = $state("");
  const singleFileMode = $derived(selectedPath !== null && selectedPath !== "");
  const indexedFiles = $derived.by(() => {
    if (singleFileMode) {
      const idx = files.findIndex((file) => file.path === selectedPath);
      if (idx < 0) return [];
      return [{ file: files[idx], key: `${idx}:${files[idx].path}` }];
    }
    const query = fileFilter.trim().toLowerCase();
    return files
      .map((file, idx) => ({ file, key: `${idx}:${file.path}` }))
      .filter(({ file }) => {
        if (!query) return true;
        return (
          file.path.toLowerCase().includes(query) ||
          (file.oldPath?.toLowerCase().includes(query) ?? false)
        );
      });
  });

  function setLayout(next: "unified" | "split") {
    if (layout === next) return;
    layout = next;
    draftAnchor = null;
  }

  const totals = $derived.by(() => {
    let additions = 0;
    let deletions = 0;
    for (const file of files) {
      additions += file.additions;
      deletions += file.deletions;
    }
    return { additions, deletions };
  });

  let expandedMap = $state<Record<string, boolean>>({});
  let lineLimits = $state<Record<string, number>>({});

  const MAX_LINES_PER_FILE = 400;
  const LINE_CHUNK_SIZE = 400;
  const MAX_RENDERED_LINES_PER_FILE = 2000;

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  $effect(() => {
    const initial: Record<string, boolean> = {};
    const expandAll = files.length <= defaultExpandLimit;
    for (let i = 0; i < files.length; i += 1) {
      initial[`${i}:${files[i].path}`] = expandAll || i < 2;
    }
    expandedMap = initial;
    lineLimits = {};
    fileFilter = "";
  });

  function isExpanded(key: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    return files.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  function toggleFile(key: string) {
    expandedMap = { ...expandedMap, [key]: !isExpanded(key) };
  }

  function setAllExpanded(open: boolean) {
    const next: Record<string, boolean> = {};
    for (let i = 0; i < files.length; i += 1) {
      next[`${i}:${files[i].path}`] = open;
    }
    expandedMap = next;
  }

  function statusTone(status: UnifiedFileStatus): string {
    switch (status) {
      case "added":
        return "ok";
      case "deleted":
        return "danger";
      case "renamed":
        return "accent";
      default:
        return "neutral";
    }
  }
</script>

<div class="space-y-2 text-meta">
  {#if redacted || truncated}
    <div class="flex flex-wrap items-center gap-2 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-text">
      {#if redacted}
        <span>Potential secrets/env values were redacted before rendering this diff.</span>
      {/if}
      {#if truncated}
        <span>
          {#if totalBytes && totalBytes > 0}
            Diff preview truncated (total size {formatByteCount(totalBytes)}).
          {:else}
            Diff output exceeded the inline preview cap and was truncated.
          {/if}
        </span>
      {/if}
    </div>
  {/if}

  {#if files.length === 0}
    <div class="flex items-center gap-2 rounded border border-border px-3 py-3 text-textMuted">
      <FileDiff size={14} />
      <span>{emptyMessage}</span>
    </div>
  {:else}
    <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
      <span>
        {#if singleFileMode && indexedFiles.length === 1}
          {indexedFiles[0].file.path} ·
          <span class="text-ok">+{indexedFiles[0].file.additions}</span>
          <span class="mx-0.5">/</span>
          <span class="text-danger">−{indexedFiles[0].file.deletions}</span>
        {:else}
          {files.length} {files.length === 1 ? "file" : "files"} ·
          <span class="text-ok">+{totals.additions}</span>
          <span class="mx-0.5">/</span>
          <span class="text-danger">−{totals.deletions}</span>
        {/if}
      </span>
      <span class="flex items-center gap-1.5 font-sans">
        <div class="gp-segmented p-0.5!" role="group" aria-label="Diff layout">
          <button
            type="button"
            class="gp-seg-btn flex items-center gap-1 px-1.5! text-micro"
            aria-pressed={layout === "unified"}
            data-active={layout === "unified" ? "true" : "false"}
            data-testid="unified-layout-btn"
            onclick={() => setLayout("unified")}
          >
            <Rows3 size={11} />
            <span>Unified</span>
          </button>
          <button
            type="button"
            class="gp-seg-btn flex items-center gap-1 px-1.5! text-micro"
            aria-pressed={layout === "split"}
            data-active={layout === "split" ? "true" : "false"}
            data-testid="split-layout-btn"
            onclick={() => setLayout("split")}
          >
            <Columns2 size={11} />
            <span>Split</span>
          </button>
        </div>
        {#if !singleFileMode && files.length > 1}
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(true)}>
            Expand all
          </button>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(false)}>
            Collapse all
          </button>
        {/if}
      </span>
    </div>

    {#if !singleFileMode && files.length > 4}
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

    {#snippet commentCard(c: ReviewComment)}
      <div class="mx-3 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
        <div class="min-w-0 flex-1">
          <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
          <p class="mt-0.5 whitespace-pre-wrap break-words">{c.note}</p>
        </div>
        {#if onRemoveComment}
          <button
            type="button"
            class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
            data-size="sm"
            aria-label="Remove review comment"
            onclick={() => onRemoveComment?.(c.id)}
          >
            <Trash2 size={11} />
          </button>
        {/if}
      </div>
    {/snippet}

    {#snippet commentComposer()}
      {#if draftAnchor}
        <div class="mx-3 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
          <div class="text-micro font-mono text-textMuted">
            Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}
          </div>
          <textarea
            class="gp-field-multi w-full min-h-12 text-xs"
            placeholder="Write review note for the agent…"
            aria-label={`Review note for ${draftAnchor.filePath}:${draftAnchor.lineNumber}`}
            bind:value={draftNote}
            onkeydown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                submitDraftComment();
              } else if (e.key === "Escape") {
                e.preventDefault();
                draftAnchor = null;
              }
            }}
          ></textarea>
          <div class="flex items-center justify-end gap-1.5">
            <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={() => (draftAnchor = null)}>Cancel</button>
            <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim()} onclick={submitDraftComment}>Add comment</button>
          </div>
        </div>
      {/if}
    {/snippet}

    <div class="space-y-1.5">
      {#each indexedFiles as { file, key } (key)}
        {@const open = singleFileMode || isExpanded(key)}
        <div class="rounded border border-border bg-background overflow-hidden">
          {#if !singleFileMode}
          <button
            type="button"
            class="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 text-left hover:bg-background/80 transition-colors"
            aria-expanded={open}
            onclick={() => toggleFile(key)}
          >
            <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro text-text">
              {#if open}
                <ChevronDown size={13} class="shrink-0 text-textMuted" />
              {:else}
                <ChevronRight size={13} class="shrink-0 text-textMuted" />
              {/if}
              <span class="truncate">
                {#if file.oldPath && file.status === "renamed"}
                  {file.oldPath} → {file.path}
                {:else}
                  {file.path}
                {/if}
              </span>
            </span>
            <span class="flex items-center gap-2 shrink-0 font-mono text-micro">
              {#if fileCommentCount(file.path) > 0}
                <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                  {fileCommentCount(file.path)} note{fileCommentCount(file.path) === 1 ? "" : "s"}
                </span>
              {/if}
              {#if file.status !== "modified"}
                <span class="gp-chip" data-tone={statusTone(file.status)}>{file.status}</span>
              {/if}
              {#if !file.binary}
                <span class="text-ok">+{file.additions}</span>
                <span class="text-danger">−{file.deletions}</span>
              {/if}
            </span>
          </button>
          {/if}

          {#if open}
            {#if file.binary}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                Binary file differs.
              </div>
            {:else if file.hunks.length === 0}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                No line hunks (mode/rename change only).
              </div>
            {:else}
              {@const requestedLimit = lineLimits[key] ?? MAX_LINES_PER_FILE}
              {@const limit = Math.min(requestedLimit, MAX_RENDERED_LINES_PER_FILE)}
              {@const totalLines = file.hunks.reduce((acc, h) => acc + h.lines.length, 0)}
              {@const shownLines = Math.min(limit, totalLines)}
              {@const remaining = Math.max(0, totalLines - shownLines)}
              {@const canExpandMore = limit < MAX_RENDERED_LINES_PER_FILE}
              {@const nextStep = Math.min(LINE_CHUNK_SIZE, Math.max(0, MAX_RENDERED_LINES_PER_FILE - shownLines), remaining)}
              <div class="overflow-x-auto font-mono text-micro leading-[18px] pb-1" data-diff-layout={layout}>
                {#each file.hunks as hunk, hunkIdx (hunkIdx)}
                  {@const priorLines = file.hunks.slice(0, hunkIdx).reduce((acc, h) => acc + h.lines.length, 0)}
                  {#if priorLines < limit}
                    {@const visibleLines = hunk.lines.slice(0, Math.max(0, limit - priorLines))}
                    <div class="bg-accent/5 text-textMuted px-2.5 py-0.5 select-none">
                      {hunk.header}
                    </div>
                    {#if layout === "split"}
                      {@const splitModel = buildUnifiedSplitRows(visibleLines)}
                      {#each splitModel.rows as row, rowIdx (rowIdx)}
                        {#if row.kind === "span"}
                          <div class="px-2.5 py-0.5 text-textMuted italic whitespace-pre">
                            {row.line.content}
                          </div>
                        {:else}
                          {@const isCtx = row.left !== null && row.left === row.right}
                          {@const leftSide = row.left ? (row.left.type === "del" ? "old" : "ctx") : "old"}
                          {@const leftLineNum = row.left ? (leftSide === "old" ? (row.left.oldNo ?? 0) : (row.left.newNo ?? row.left.oldNo ?? 0)) : 0}
                          {@const rightSide = row.right ? (row.right.type === "add" ? "new" : "ctx") : "new"}
                          {@const rightLineNum = row.right ? (rightSide === "new" ? (row.right.newNo ?? 0) : (row.right.newNo ?? row.right.oldNo ?? 0)) : 0}
                          {@const leftRowKey = `${key}:${hunkIdx}:L:${rowIdx}`}
                          {@const rightRowKey = `${key}:${hunkIdx}:R:${rowIdx}`}
                          {@const ctxComments = isCtx && rightLineNum > 0 ? commentsForLine(file.path, rightLineNum, "ctx") : []}
                          {@const leftComments = !isCtx && row.left && leftLineNum > 0 ? commentsForLine(file.path, leftLineNum, leftSide) : []}
                          {@const rightComments = !isCtx && row.right && rightLineNum > 0 ? commentsForLine(file.path, rightLineNum, rightSide) : []}
                          <div class="grid grid-cols-2 divide-x divide-border/50" data-testid="split-diff-row">
                            <div
                              class="group flex items-stretch min-w-0 whitespace-pre overflow-x-auto {row.left?.type === 'del'
                                ? 'bg-danger/10 text-text'
                                : row.left
                                  ? 'text-textMuted'
                                  : 'bg-surface/40'}"
                              data-split-side="left"
                            >
                              {#if onAddComment && row.left && leftLineNum > 0}
                                <button
                                  type="button"
                                  class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                                  aria-label={`Comment on ${file.path}:${leftLineNum} (left)`}
                                  title={`Add review comment at ${file.path}:${leftLineNum}`}
                                  data-testid="split-left-comment-btn"
                                  onclick={() => {
                                    draftAnchor = {
                                      filePath: file.path,
                                      lineNumber: leftLineNum,
                                      side: leftSide,
                                      snippet: `${row.left?.type === "del" ? "-" : " "} ${row.left?.content ?? ""}`,
                                      rowKey: leftRowKey,
                                    };
                                    draftNote = "";
                                  }}
                                >
                                  <MessageSquarePlus size={11} />
                                </button>
                              {:else if onAddComment}
                                <span class="w-5 shrink-0"></span>
                              {/if}
                              <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{row.left?.oldNo ?? ""}</span>
                              <span class="w-4 shrink-0 text-center select-none">{row.left?.type === "del" ? "-" : row.left ? " " : ""}</span>
                              <span class="px-1.5 flex-1 min-w-0">{row.left?.content ?? ""}</span>
                            </div>
                            <div
                              class="group flex items-stretch min-w-0 whitespace-pre overflow-x-auto {row.right?.type === 'add'
                                ? 'bg-ok/10 text-text'
                                : row.right
                                  ? 'text-textMuted'
                                  : 'bg-surface/40'}"
                              data-split-side="right"
                            >
                              {#if onAddComment && row.right && rightLineNum > 0}
                                <button
                                  type="button"
                                  class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                                  aria-label={`Comment on ${file.path}:${rightLineNum} (right)`}
                                  title={`Add review comment at ${file.path}:${rightLineNum}`}
                                  data-testid="split-right-comment-btn"
                                  onclick={() => {
                                    draftAnchor = {
                                      filePath: file.path,
                                      lineNumber: rightLineNum,
                                      side: rightSide,
                                      snippet: `${row.right?.type === "add" ? "+" : " "} ${row.right?.content ?? ""}`,
                                      rowKey: rightRowKey,
                                    };
                                    draftNote = "";
                                  }}
                                >
                                  <MessageSquarePlus size={11} />
                                </button>
                              {:else if onAddComment}
                                <span class="w-5 shrink-0"></span>
                              {/if}
                              <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{row.right?.newNo ?? ""}</span>
                              <span class="w-4 shrink-0 text-center select-none">{row.right?.type === "add" ? "+" : row.right ? " " : ""}</span>
                              <span class="px-1.5 flex-1 min-w-0">{row.right?.content ?? ""}</span>
                            </div>
                          </div>
                          {#if isCtx}
                            {#each ctxComments as c (c.id)}
                              {@render commentCard(c)}
                            {/each}
                            {#if draftAnchor?.rowKey === leftRowKey || draftAnchor?.rowKey === rightRowKey}
                              {@render commentComposer()}
                            {/if}
                          {:else if leftComments.length > 0 || rightComments.length > 0 || draftAnchor?.rowKey === leftRowKey || draftAnchor?.rowKey === rightRowKey}
                            <div class="grid grid-cols-2 divide-x divide-border/50">
                              <div class="min-w-0">
                                {#each leftComments as c (c.id)}
                                  {@render commentCard(c)}
                                {/each}
                                {#if draftAnchor?.rowKey === leftRowKey}
                                  {@render commentComposer()}
                                {/if}
                              </div>
                              <div class="min-w-0">
                                {#each rightComments as c (c.id)}
                                  {@render commentCard(c)}
                                {/each}
                                {#if draftAnchor?.rowKey === rightRowKey}
                                  {@render commentComposer()}
                                {/if}
                              </div>
                            </div>
                          {/if}
                        {/if}
                      {/each}
                    {:else}
                      {#each visibleLines as line, lineIdx (lineIdx)}
                        {@const side = line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx"}
                        {@const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0)}
                        {@const rowKey = `${key}:${hunkIdx}:${lineIdx}`}
                        {@const lineComments = lineNum > 0 ? commentsForLine(file.path, lineNum, side) : []}
                        <div
                          class="group flex items-stretch whitespace-pre {line.kind === 'add'
                            ? 'bg-ok/10 text-text'
                            : line.kind === 'del'
                              ? 'bg-danger/10 text-text'
                              : line.kind === 'meta'
                                ? 'text-textMuted italic'
                                : 'text-textMuted'}"
                        >
                          {#if onAddComment && lineNum > 0 && line.kind !== "meta"}
                            <button
                              type="button"
                              class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                              aria-label={`Comment on ${file.path}:${lineNum}`}
                              title={`Add review comment at ${file.path}:${lineNum}`}
                              data-testid="unified-line-comment-btn"
                              onclick={() => {
                                draftAnchor = {
                                  filePath: file.path,
                                  lineNumber: lineNum,
                                  side,
                                  snippet: `${line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "} ${line.text}`,
                                  rowKey,
                                };
                                draftNote = "";
                              }}
                            >
                              <MessageSquarePlus size={11} />
                            </button>
                          {/if}
                          <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{line.oldLine ?? ""}</span>
                          <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60">{line.newLine ?? ""}</span>
                          <span class="w-5 shrink-0 text-center select-none">{line.kind === "add" ? "+" : line.kind === "del" ? "-" : line.kind === "meta" ? "\\" : " "}</span>
                          <span class="px-1.5 flex-1">{line.text}</span>
                        </div>
                        {#each lineComments as c (c.id)}
                          {@render commentCard(c)}
                        {/each}
                        {#if draftAnchor?.rowKey === rowKey}
                          {@render commentComposer()}
                        {/if}
                      {/each}
                    {/if}
                  {/if}
                {/each}
                {#if remaining > 0}
                  <div class="px-2.5 py-1.5 flex items-center justify-between gap-2 text-micro text-textMuted">
                    {#if canExpandMore}
                      <span>Showing first {shownLines} of {totalLines} lines in {file.path}</span>
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-size="sm"
                        onclick={() => (lineLimits = { ...lineLimits, [key]: Math.min(MAX_RENDERED_LINES_PER_FILE, shownLines + LINE_CHUNK_SIZE) })}
                      >
                        Show {nextStep} more
                      </button>
                    {:else}
                      <span>Showing first {shownLines} of {totalLines} lines in {file.path} (capped at {MAX_RENDERED_LINES_PER_FILE} lines)</span>
                    {/if}
                  </div>
                {/if}
              </div>
            {/if}
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>
