<script lang="ts">
  import { tick, untrack } from "svelte";
  import { Check, ChevronDown, ChevronRight, FileDiff, Filter, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import Checkbox from "./Checkbox.svelte";
  import { splitUnifiedPatch, type UnifiedDiffLine, type UnifiedFileStatus } from "../diff/unifiedPatch";
  import { buildSplitRows, type SplitCodeRow, type SplitRow } from "../diff/rowModel";
  import type { AnnotatedDiffLine } from "../diff/wordDiff";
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
    viewedPaths?: ReadonlySet<string>;
    onToggleViewed?: (filePath: string, viewed: boolean) => void;
    layoutMode?: "unified" | "split";
    onLayoutModeChange?: (mode: "unified" | "split") => void;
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
    viewedPaths,
    onToggleViewed,
    layoutMode,
    onLayoutModeChange,
  }: Props = $props();

  let activeLayout = $state<"unified" | "split">("unified");
  $effect(() => {
    if (layoutMode === "unified" || layoutMode === "split") {
      activeLayout = layoutMode;
    }
  });
  const effectiveLayout = $derived<"unified" | "split">(layoutMode ?? activeLayout);

  function setLayout(next: "unified" | "split") {
    activeLayout = next;
    onLayoutModeChange?.(next);
  }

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

  function commentsForSplitRow(filePath: string, row: SplitCodeRow): ReviewComment[] {
    const out: ReviewComment[] = [];
    const seen = new Set<string>();
    const addFrom = (line: AnnotatedDiffLine | null, side: ReviewCommentSide) => {
      if (!line) return;
      const num = side === "old" ? (line.oldNo ?? 0) : (line.newNo ?? line.oldNo ?? 0);
      if (num <= 0) return;
      for (const c of commentsForLine(filePath, num, side)) {
        if (!seen.has(c.id)) {
          seen.add(c.id);
          out.push(c);
        }
      }
    };
    if (row.left) {
      const leftSide: ReviewCommentSide = row.left.type === "del" ? "old" : "ctx";
      addFrom(row.left, leftSide);
    }
    if (row.right && row.right !== row.left) {
      const rightSide: ReviewCommentSide = row.right.type === "add" ? "new" : "ctx";
      addFrom(row.right, rightSide);
    }
    return out;
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  const files = $derived(splitUnifiedPatch(patch));
  let fileFilter = $state("");
  const allIndexedFiles = $derived(files.map((file, idx) => ({ file, key: `${idx}:${file.path}` })));
  const indexedFiles = $derived.by(() => {
    const query = fileFilter.trim().toLowerCase();
    return allIndexedFiles.filter(({ file }) => {
      if (!query) return true;
      return (
        file.path.toLowerCase().includes(query) ||
        (file.oldPath?.toLowerCase().includes(query) ?? false)
      );
    });
  });

  const hasViewedTracking = $derived(viewedPaths !== undefined || onToggleViewed !== undefined);
  const viewedStats = $derived.by(() => {
    let viewed = 0;
    for (const file of files) {
      if (viewedPaths?.has(file.path)) viewed += 1;
    }
    return { viewed, unviewed: files.length - viewed };
  });

  function isFileViewed(filePath: string): boolean {
    return viewedPaths?.has(filePath) ?? false;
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
  let lastFocusedFileKey = $state<string | null>(null);
  const fileElements: Record<string, HTMLElement | undefined> = {};

  function registerFileElement(node: HTMLElement, key: string) {
    let currentKey = key;
    fileElements[currentKey] = node;
    return {
      update(nextKey: string) {
        if (nextKey !== currentKey) {
          delete fileElements[currentKey];
          currentKey = nextKey;
          fileElements[currentKey] = node;
        }
      },
      destroy() {
        if (fileElements[currentKey] === node) {
          delete fileElements[currentKey];
        }
      },
    };
  }

  const MAX_LINES_PER_FILE = 400;
  const LINE_CHUNK_SIZE = 400;
  const MAX_RENDERED_LINES_PER_FILE = 2000;

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  function fileBasename(filePath: string): string {
    const idx = filePath.lastIndexOf("/");
    return idx >= 0 ? filePath.slice(idx + 1) : filePath;
  }

  function buildBoundedSplitRows(lines: readonly UnifiedDiffLine[], maxLines: number): SplitRow[] {
    if (maxLines <= 0 || lines.length === 0) return [];
    const annotated: AnnotatedDiffLine[] = lines.slice(0, maxLines).map((line) => ({
      type: line.kind,
      content: line.text,
      oldNo: line.oldLine ?? undefined,
      newNo: line.newLine ?? undefined,
    }));
    return buildSplitRows(annotated).rows;
  }

  $effect(() => {
    const initialViewed = untrack(() => viewedPaths);
    const initial: Record<string, boolean> = {};
    const expandAll = files.length <= defaultExpandLimit;
    for (let i = 0; i < files.length; i += 1) {
      const file = files[i];
      const viewed = initialViewed?.has(file.path) ?? false;
      initial[`${i}:${file.path}`] = !viewed && (expandAll || i < 2);
    }
    expandedMap = initial;
    lineLimits = {};
    fileFilter = "";
    lastFocusedFileKey = null;
  });

  function isExpanded(key: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    const path = sep >= 0 ? key.slice(sep + 1) : "";
    if (viewedPaths?.has(path)) return false;
    return files.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  function toggleFile(key: string) {
    lastFocusedFileKey = key;
    expandedMap = { ...expandedMap, [key]: !isExpanded(key) };
  }

  function handleToggleViewed(key: string, filePath: string, next: boolean) {
    lastFocusedFileKey = key;
    onToggleViewed?.(filePath, next);
    expandedMap = { ...expandedMap, [key]: !next };
  }

  async function jumpToFile(key: string) {
    const clearingFilter = Boolean(
      fileFilter.trim() && !indexedFiles.some((entry) => entry.key === key),
    );
    if (clearingFilter) {
      fileFilter = "";
    }
    lastFocusedFileKey = key;
    expandedMap = { ...expandedMap, [key]: true };
    if (clearingFilter) {
      await tick();
    }
    fileElements[key]?.scrollIntoView?.({ behavior: "smooth", block: "nearest" });
  }

  function jumpToNextUnviewed() {
    if (allIndexedFiles.length === 0 || viewedStats.unviewed === 0) return;
    const currentIdx = lastFocusedFileKey
      ? allIndexedFiles.findIndex((entry) => entry.key === lastFocusedFileKey)
      : -1;
    for (let step = 1; step <= allIndexedFiles.length; step += 1) {
      const idx = (currentIdx + step + allIndexedFiles.length) % allIndexedFiles.length;
      const candidate = allIndexedFiles[idx];
      if (candidate && !isFileViewed(candidate.file.path)) {
        void jumpToFile(candidate.key);
        return;
      }
    }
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
      <span class="flex flex-wrap items-center gap-2">
        <span>
          {files.length} {files.length === 1 ? "file" : "files"} ·
          <span class="text-ok">+{totals.additions}</span>
          <span class="mx-0.5">/</span>
          <span class="text-danger">−{totals.deletions}</span>
        </span>
        {#if hasViewedTracking}
          <span class="gp-chip" data-tone={viewedStats.unviewed === 0 ? "ok" : "neutral"} data-testid="unified-viewed-summary">
            {viewedStats.viewed}/{files.length} viewed · {viewedStats.unviewed} unviewed
          </span>
        {/if}
      </span>
      <span class="flex flex-wrap items-center gap-1">
        <span class="gp-segmented inline-flex p-0.5!" role="group" aria-label="Diff layout mode">
          <button
            type="button"
            class="gp-seg-btn px-1.5! text-micro"
            aria-pressed={effectiveLayout === "unified"}
            data-active={effectiveLayout === "unified" ? "true" : "false"}
            data-testid="unified-layout-unified"
            onclick={() => setLayout("unified")}
          >
            Unified
          </button>
          <button
            type="button"
            class="gp-seg-btn px-1.5! text-micro"
            aria-pressed={effectiveLayout === "split"}
            data-active={effectiveLayout === "split" ? "true" : "false"}
            data-testid="unified-layout-split"
            onclick={() => setLayout("split")}
          >
            Split
          </button>
        </span>
        {#if hasViewedTracking}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={viewedStats.unviewed === 0}
            data-testid="unified-next-unviewed-btn"
            onclick={jumpToNextUnviewed}
          >
            Next unviewed
          </button>
        {/if}
        {#if files.length > 1}
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(true)}>
            Expand all
          </button>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(false)}>
            Collapse all
          </button>
        {/if}
      </span>
    </div>

    {#if files.length > 1}
      <nav
        class="flex items-center gap-1 overflow-x-auto pb-1"
        aria-label="Jump to changed file"
        data-testid="unified-file-jump-strip"
      >
        {#each allIndexedFiles as { file, key } (key)}
          {@const viewed = isFileViewed(file.path)}
          <button
            type="button"
            class="gp-btn shrink-0 max-w-48 font-mono text-micro {viewed ? 'opacity-65' : ''}"
            data-size="sm"
            title={file.path}
            data-testid="unified-file-jump-chip"
            onclick={() => jumpToFile(key)}
          >
            {#if viewed}
              <Check size={11} class="shrink-0 text-ok" />
            {/if}
            <span class="truncate">{fileBasename(file.path)}</span>
          </button>
        {/each}
      </nav>
    {/if}

    {#if files.length > 4}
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

    <div class="space-y-1.5">
      {#each indexedFiles as { file, key } (key)}
        {@const open = isExpanded(key)}
        {@const viewed = isFileViewed(file.path)}
        <div
          use:registerFileElement={key}
          data-file-path={file.path}
          class="rounded border border-border bg-background overflow-hidden"
        >
          <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 hover:bg-background/80 transition-colors">
            <button
              type="button"
              class="flex-1 min-w-0 flex items-center justify-between gap-2 text-left"
              aria-expanded={open}
              onclick={() => toggleFile(key)}
            >
              <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro {viewed ? 'text-textMuted' : 'text-text'}">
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
            {#if hasViewedTracking}
              <label
                class="flex items-center gap-1 shrink-0 font-sans text-micro text-textMuted cursor-pointer select-none pl-2"
                data-testid="unified-file-viewed-label"
              >
                <Checkbox
                  ariaLabel={`Mark ${file.path} as viewed`}
                  checked={viewed}
                  disabled={!onToggleViewed}
                  testId="unified-file-viewed-checkbox"
                  onchange={(next) => handleToggleViewed(key, file.path, next)}
                />
                <span>Viewed</span>
              </label>
            {/if}
          </div>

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
              <div
                class="overflow-x-auto font-mono text-micro leading-[18px] pb-1"
                data-testid={effectiveLayout === "split" ? "unified-split-view" : "unified-single-view"}
              >
                {#each file.hunks as hunk, hunkIdx (hunkIdx)}
                  {@const priorLines = file.hunks.slice(0, hunkIdx).reduce((acc, h) => acc + h.lines.length, 0)}
                  {#if priorLines < limit}
                    {@const hunkLimit = Math.max(0, limit - priorLines)}
                    <div class="bg-accent/5 text-textMuted px-2.5 py-0.5 select-none">
                      {hunk.header}
                    </div>
                    {#if effectiveLayout === "split"}
                      {@const splitRows = buildBoundedSplitRows(hunk.lines, hunkLimit)}
                      {#each splitRows as row, rowIdx (rowIdx)}
                        {#if row.kind === "span"}
                          <div class="px-2.5 text-textMuted italic whitespace-pre">
                            {row.line.content}
                          </div>
                        {:else}
                          {@const leftLine = row.left}
                          {@const rightLine = row.right}
                          {@const leftSide = leftLine?.type === "del" ? "old" : "ctx"}
                          {@const rightSide = rightLine?.type === "add" ? "new" : "ctx"}
                          {@const leftNum = leftLine ? (leftSide === "old" ? (leftLine.oldNo ?? 0) : (leftLine.newNo ?? leftLine.oldNo ?? 0)) : 0}
                          {@const rightNum = rightLine ? (rightSide === "new" ? (rightLine.newNo ?? 0) : (rightLine.newNo ?? rightLine.oldNo ?? 0)) : 0}
                          {@const leftRowKey = `${key}:${hunkIdx}:split:${rowIdx}:left`}
                          {@const rightRowKey = `${key}:${hunkIdx}:split:${rowIdx}:right`}
                          {@const rowComments = commentsForSplitRow(file.path, row)}
                          <div class="grid grid-cols-2 gap-1 min-w-[640px]" data-testid="unified-split-row">
                            <div
                              class="group flex items-stretch min-w-0 whitespace-pre {leftLine?.type === 'del'
                                ? 'bg-danger/10 text-text'
                                : leftLine
                                  ? 'text-textMuted'
                                  : 'bg-surface/30 text-textMuted/50'}"
                            >
                              {#if onAddComment && leftLine && leftNum > 0}
                                <button
                                  type="button"
                                  class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                                  aria-label={`Comment on ${file.path}:${leftNum}`}
                                  title={`Add review comment at ${file.path}:${leftNum}`}
                                  data-testid="unified-line-comment-btn"
                                  onclick={() => {
                                    draftAnchor = {
                                      filePath: file.path,
                                      lineNumber: leftNum,
                                      side: leftSide,
                                      snippet: `${leftLine.type === "del" ? "-" : " "} ${leftLine.content}`,
                                      rowKey: leftRowKey,
                                    };
                                    draftNote = "";
                                  }}
                                >
                                  <MessageSquarePlus size={11} />
                                </button>
                              {/if}
                              <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{leftLine?.oldNo ?? ""}</span>
                              <span class="w-4 shrink-0 text-center select-none">{leftLine?.type === "del" ? "-" : " "}</span>
                              <span class="px-1.5 flex-1 min-w-0">{leftLine?.content ?? ""}</span>
                            </div>
                            <div
                              class="group flex items-stretch min-w-0 whitespace-pre {rightLine?.type === 'add'
                                ? 'bg-ok/10 text-text'
                                : rightLine
                                  ? 'text-textMuted'
                                  : 'bg-surface/30 text-textMuted/50'}"
                            >
                              {#if onAddComment && rightLine && rightNum > 0}
                                <button
                                  type="button"
                                  class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                                  aria-label={`Comment on ${file.path}:${rightNum}`}
                                  title={`Add review comment at ${file.path}:${rightNum}`}
                                  data-testid="unified-line-comment-btn"
                                  onclick={() => {
                                    draftAnchor = {
                                      filePath: file.path,
                                      lineNumber: rightNum,
                                      side: rightSide,
                                      snippet: `${rightLine.type === "add" ? "+" : " "} ${rightLine.content}`,
                                      rowKey: rightRowKey,
                                    };
                                    draftNote = "";
                                  }}
                                >
                                  <MessageSquarePlus size={11} />
                                </button>
                              {/if}
                              <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{rightLine?.newNo ?? ""}</span>
                              <span class="w-4 shrink-0 text-center select-none">{rightLine?.type === "add" ? "+" : " "}</span>
                              <span class="px-1.5 flex-1 min-w-0">{rightLine?.content ?? ""}</span>
                            </div>
                          </div>
                          {#each rowComments as c (c.id)}
                            <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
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
                          {/each}
                          {#if draftAnchor?.rowKey === leftRowKey || draftAnchor?.rowKey === rightRowKey}
                            <div class="mx-4 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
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
                        {/if}
                      {/each}
                    {:else}
                      {#each hunk.lines.slice(0, hunkLimit) as line, lineIdx (lineIdx)}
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
                          <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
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
                        {/each}
                        {#if draftAnchor?.rowKey === rowKey}
                          <div class="mx-4 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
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
