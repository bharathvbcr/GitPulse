<script lang="ts">
  import { ChevronDown, ChevronRight, FileDiff, Filter, MessageSquarePlus, Trash2 } from "@lucide/svelte";
  import { splitUnifiedPatch, type UnifiedFileStatus } from "../diff/unifiedPatch";
  import { tokensFromSpans } from "../diff/highlight";
  import type { SyntaxToken, TokenType } from "../files/syntaxHighlight";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import type { DiffHighlightSpan, HighlightedDiffFile } from "../github/types";
  import type { ForgeReviewSide, ForgeReviewThread, PrReviewDraft } from "../forge/client";

  export interface AddForgeDraftInput {
    filePath: string;
    startLine: number | null;
    endLine: number;
    side: ForgeReviewSide;
    body: string;
  }

  interface Props {
    patch: string;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    /** Pre-tokenized diff files returned by Rust (`cmd_github_pr_diff`). */
    highlightedFiles?: readonly HighlightedDiffFile[];
    /** Local agent review notes (`src/lib/diff/reviewComments.ts`). */
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    /** Persisted SQLite forge review drafts for batched PR/MR review submission. */
    forgeDrafts?: readonly PrReviewDraft[];
    /** Existing review threads fetched from the forge. */
    forgeThreads?: readonly ForgeReviewThread[];
    onAddForgeDraft?: (input: AddForgeDraftInput) => void;
    onDeleteForgeDraft?: (id: number) => void;
  }

  let {
    patch,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    highlightedFiles = [],
    comments = [],
    onAddComment,
    onRemoveComment,
    forgeDrafts = [],
    forgeThreads = [],
    onAddForgeDraft,
    onDeleteForgeDraft,
  }: Props = $props();

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    forgeSide: ForgeReviewSide;
    snippet: string;
    rowKey: string;
    target: "forge" | "agent";
  } | null>(null);
  let draftNote = $state("");

  function submitDraftComment() {
    if (!draftAnchor || !draftNote.trim()) return;
    if (draftAnchor.target === "forge" && onAddForgeDraft) {
      onAddForgeDraft({
        filePath: draftAnchor.filePath,
        startLine: null,
        endLine: draftAnchor.lineNumber,
        side: draftAnchor.forgeSide,
        body: draftNote.trim(),
      });
    } else if (onAddComment) {
      onAddComment({
        filePath: draftAnchor.filePath,
        startLine: draftAnchor.lineNumber,
        endLine: draftAnchor.lineNumber,
        side: draftAnchor.side,
        snippet: draftAnchor.snippet,
        note: draftNote.trim(),
      });
    }
    draftAnchor = null;
    draftNote = "";
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  function draftsForLine(filePath: string, lineNumber: number, forgeSide: ForgeReviewSide): PrReviewDraft[] {
    return forgeDrafts.filter(
      (d) => d.file_path === filePath && d.side === forgeSide && d.end_line === lineNumber,
    );
  }

  function threadsForLine(filePath: string, lineNumber: number, forgeSide: ForgeReviewSide): ForgeReviewThread[] {
    return forgeThreads.filter(
      (t) =>
        t.file_path === filePath &&
        t.line === lineNumber &&
        (t.side === forgeSide || (t.side === "right" && forgeSide === "right")),
    );
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  function fileForgeDraftCount(filePath: string): number {
    return forgeDrafts.filter((d) => d.file_path === filePath).length;
  }

  function fileThreadCount(filePath: string): number {
    return forgeThreads.filter((t) => t.file_path === filePath).length;
  }

  const highlightedByPath = $derived.by(() => {
    const map = new Map<string, HighlightedDiffFile>();
    for (const f of highlightedFiles) {
      map.set(f.path, f);
    }
    return map;
  });

  function spansForLine(
    filePath: string,
    hunkIdx: number,
    lineIdx: number,
  ): readonly DiffHighlightSpan[] | null {
    const hf = highlightedByPath.get(filePath);
    if (!hf || hf.highlight_skipped) return null;
    const hLine = hf.hunks[hunkIdx]?.lines[lineIdx];
    if (!hLine || hLine.spans.length === 0) return null;
    return hLine.spans;
  }

  function lineTokens(
    text: string,
    filePath: string,
    hunkIdx: number,
    lineIdx: number,
  ): SyntaxToken[] | null {
    const spans = spansForLine(filePath, hunkIdx, lineIdx);
    if (!spans) return null;
    return tokensFromSpans(text, spans);
  }

  function tokenClass(type: TokenType): string {
    switch (type) {
      case "keyword":
        return "text-syntax-keyword";
      case "type":
        return "text-syntax-type";
      case "string":
        return "text-syntax-string";
      case "number":
        return "text-syntax-number";
      case "comment":
        return "text-textMuted italic";
      case "function":
        return "text-syntax-function";
      case "operator":
        return "text-syntax-operator";
      case "attribute":
        return "text-syntax-attribute";
      case "property":
        return "text-syntax-property";
      case "regex":
        return "text-syntax-regex";
      case "variable":
        return "text-syntax-variable";
      case "punctuation":
        return "text-syntax-punctuation";
      default:
        return "";
    }
  }

  const files = $derived(splitUnifiedPatch(patch));
  let fileFilter = $state("");
  const indexedFiles = $derived.by(() => {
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
        {files.length} {files.length === 1 ? "file" : "files"} ·
        <span class="text-ok">+{totals.additions}</span>
        <span class="mx-0.5">/</span>
        <span class="text-danger">−{totals.deletions}</span>
      </span>
      {#if files.length > 1}
        <span class="flex items-center gap-1">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(true)}>
            Expand all
          </button>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(false)}>
            Collapse all
          </button>
        </span>
      {/if}
    </div>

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
        <div class="rounded border border-border bg-background overflow-hidden">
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
              {#if highlightedByPath.get(file.path)?.highlight_skipped}
                <span class="gp-chip" data-tone="neutral" data-testid="unified-highlight-skipped">plain</span>
              {/if}
              {#if fileForgeDraftCount(file.path) > 0}
                <span class="gp-chip" data-tone="warn" data-testid="unified-file-draft-count">
                  {fileForgeDraftCount(file.path)} draft{fileForgeDraftCount(file.path) === 1 ? "" : "s"}
                </span>
              {/if}
              {#if fileThreadCount(file.path) > 0}
                <span class="gp-chip" data-tone="neutral" data-testid="unified-file-thread-count">
                  {fileThreadCount(file.path)} thread{fileThreadCount(file.path) === 1 ? "" : "s"}
                </span>
              {/if}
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
              <div class="overflow-x-auto font-mono text-micro leading-[18px] pb-1">
                {#each file.hunks as hunk, hunkIdx (hunkIdx)}
                  {@const priorLines = file.hunks.slice(0, hunkIdx).reduce((acc, h) => acc + h.lines.length, 0)}
                  {#if priorLines < limit}
                    <div class="bg-accent/5 text-textMuted px-2.5 py-0.5 select-none">
                      {hunk.header}
                    </div>
                    {#each hunk.lines.slice(0, Math.max(0, limit - priorLines)) as line, lineIdx (lineIdx)}
                      {@const side = line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx"}
                      {@const forgeSide: ForgeReviewSide = line.kind === "del" ? "left" : "right"}
                      {@const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0)}
                      {@const rowKey = `${key}:${hunkIdx}:${lineIdx}`}
                      {@const lineComments = lineNum > 0 ? commentsForLine(file.path, lineNum, side) : []}
                      {@const lineDrafts = lineNum > 0 ? draftsForLine(file.path, lineNum, forgeSide) : []}
                      {@const lineThreads = lineNum > 0 ? threadsForLine(file.path, lineNum, forgeSide) : []}
                      {@const tokens = line.kind !== "meta" ? lineTokens(line.text, file.path, hunkIdx, lineIdx) : null}
                      <div
                        class="group flex items-stretch whitespace-pre {line.kind === 'add'
                          ? 'bg-ok/10 text-text'
                          : line.kind === 'del'
                            ? 'bg-danger/10 text-text'
                            : line.kind === 'meta'
                              ? 'text-textMuted italic'
                              : 'text-textMuted'}"
                      >
                        {#if (onAddComment || onAddForgeDraft) && lineNum > 0 && line.kind !== "meta"}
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
                                forgeSide,
                                snippet: `${line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "} ${line.text}`,
                                rowKey,
                                target: onAddForgeDraft ? "forge" : "agent",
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
                        <span class="px-1.5 flex-1" data-highlighted={tokens ? "true" : "false"}>
                          {#if tokens}
                            {#each tokens as tok, tokIdx (tokIdx)}
                              {@const cls = tokenClass(tok.type)}
                              {#if !cls}{tok.text}{:else}<span class={cls}>{tok.text}</span>{/if}
                            {/each}
                          {:else}
                            {line.text}
                          {/if}
                        </span>
                      </div>
                      {#each lineThreads as thread (thread.id)}
                        <div class="mx-4 my-1 rounded border border-border bg-surface px-2.5 py-1.5 font-sans text-micro text-textPrimary space-y-1" data-testid="unified-inline-forge-thread">
                          <div class="flex items-center justify-between gap-2">
                            <span class="font-mono text-textMuted">
                              {thread.file_path}:{thread.line ?? lineNum}
                            </span>
                            {#if thread.is_resolved}
                              <span class="gp-chip" data-tone="ok">resolved</span>
                            {:else}
                              <span class="gp-chip" data-tone="neutral">review thread</span>
                            {/if}
                          </div>
                          {#each thread.comments as tc (tc.id)}
                            <div class="space-y-0.5">
                              <div class="font-mono text-textMuted">{tc.author || "reviewer"}</div>
                              <p class="whitespace-pre-wrap break-words">{tc.body}</p>
                            </div>
                          {/each}
                        </div>
                      {/each}
                      {#each lineDrafts as d (d.id)}
                        <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-forge-draft">
                          <div class="min-w-0 flex-1">
                            <div class="flex flex-wrap items-center gap-1.5">
                              <span class="font-mono text-warn">{d.file_path}:{d.start_line && d.start_line !== d.end_line ? `${d.start_line}-${d.end_line}` : d.end_line}</span>
                              <span class="gp-chip" data-tone="warn">pending review draft</span>
                              {#if d.is_stale}
                                <span class="gp-chip" data-tone="danger" data-testid="unified-draft-stale-badge">stale commit</span>
                              {/if}
                            </div>
                            <p class="mt-0.5 whitespace-pre-wrap break-words">{d.body}</p>
                          </div>
                          {#if onDeleteForgeDraft}
                            <button
                              type="button"
                              class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                              data-size="sm"
                              aria-label="Delete review draft"
                              onclick={() => onDeleteForgeDraft?.(d.id)}
                            >
                              <Trash2 size={11} />
                            </button>
                          {/if}
                        </div>
                      {/each}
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
                          <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
                            <span>Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}</span>
                            {#if onAddForgeDraft && onAddComment}
                              <div class="gp-segmented" role="group" aria-label="Comment destination">
                                <button
                                  type="button"
                                  class="gp-seg-btn px-2! text-micro"
                                  aria-pressed={draftAnchor.target === "forge"}
                                  data-active={draftAnchor.target === "forge" ? "true" : "false"}
                                  onclick={() => { if (draftAnchor) draftAnchor = { ...draftAnchor, target: "forge" }; }}
                                >
                                  Forge draft
                                </button>
                                <button
                                  type="button"
                                  class="gp-seg-btn px-2! text-micro"
                                  aria-pressed={draftAnchor.target === "agent"}
                                  data-active={draftAnchor.target === "agent" ? "true" : "false"}
                                  onclick={() => { if (draftAnchor) draftAnchor = { ...draftAnchor, target: "agent" }; }}
                                >
                                  Agent note
                                </button>
                              </div>
                            {/if}
                          </div>
                          <textarea
                            class="gp-field-multi w-full min-h-12 text-xs"
                            placeholder={draftAnchor.target === "forge" ? "Write PR review draft (saved locally until submitted)…" : "Write review note for the agent…"}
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
                            <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim()} onclick={submitDraftComment}>
                              {draftAnchor.target === "forge" ? "Save review draft" : "Add comment"}
                            </button>
                          </div>
                        </div>
                      {/if}
                    {/each}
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
