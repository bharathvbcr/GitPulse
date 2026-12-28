<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { untrack } from "svelte";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import FileDiff from "@lucide/svelte/icons/file-diff";
  import Filter from "@lucide/svelte/icons/filter";
  import MessageSquarePlus from "@lucide/svelte/icons/message-square-plus";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import {
    splitUnifiedPatch,
    type UnifiedDiffLine,
    type UnifiedFileStatus,
    type UnifiedPatchFile,
    type UnifiedPatchFileState,
  } from "../diff/unifiedPatch";
  import { composeLineSpans, type DiffSpan } from "../diff/highlight";
  import { detectLanguageFromPath, tokenClass, type SupportedLanguage } from "../files/syntaxHighlight";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import type { PullRequestReviewThread } from "../github/types";
  import {
    manviFindingKey,
    manviSeverityTone,
    manviSideToReviewSide,
    type PRReviewComment,
  } from "../github/manviReview";
  import Checkbox from "./Checkbox.svelte";
  import ReviewThreadCard from "./github/ReviewThreadCard.svelte";
  import {
    composerDraftStore,
    confirmDiscardDraft,
    diffCommentDraftKey,
    type DiffCommentDraft,
  } from "../stores/composerDraftStore";
  import { interfaceStore } from "../stores/interfaceStore";

  interface Props {
    patch: string;
    /** Files parsed elsewhere, shown instead of `patch`. The list may grow and its files may fill in. */
    fileList?: readonly UnifiedPatchFile[] | null;
    fileStates?: Readonly<Record<string, UnifiedPatchFileState>>;
    onLoadFile?: (path: string) => void;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    draftScopeKey?: string;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    /** GitHub review threads, drawn under the line each one is on. */
    reviewThreads?: readonly PullRequestReviewThread[];
    threadsBusy?: boolean;
    threadDraftKey?: (threadId: string) => string;
    onReplyThread?: (threadId: string, body: string) => Promise<boolean>;
    onResolveThread?: (threadId: string, resolved: boolean) => Promise<boolean>;
    /** Files the reader has marked viewed; they start folded. */
    viewedPaths?: ReadonlySet<string>;
    /** Files that changed after the reader marked them viewed. */
    changedSinceViewed?: ReadonlySet<string>;
    /** Gives every file a "Viewed" box. Without it none is drawn. */
    onToggleViewed?: (path: string, viewed: boolean) => void;
    /** Places a thread in an agent's prompt. */
    onSendThread?: (thread: PullRequestReviewThread) => void;
    sendingThread?: boolean;
    /** The checkout the threads' `#12` references belong to. */
    threadsRepoPath?: string;
    /** Inline Manvi PR review findings anchored by path, line, and side. */
    manviFindings?: readonly PRReviewComment[];
    /** Keys of dismissed Manvi findings (via `manviFindingKey`). */
    dismissedFindingKeys?: ReadonlySet<string>;
    onDismissFinding?: (key: string) => void;
    onCopyFinding?: (finding: PRReviewComment) => void;
    onPromoteFinding?: (finding: PRReviewComment) => void;
  }

  let {
    patch,
    fileList = null,
    fileStates = {},
    onLoadFile,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    draftScopeKey,
    comments = [],
    onAddComment,
    onRemoveComment,
    reviewThreads = [],
    threadsBusy = false,
    threadDraftKey,
    onReplyThread,
    onResolveThread,
    viewedPaths,
    changedSinceViewed,
    onToggleViewed,
    onSendThread,
    sendingThread = false,
    threadsRepoPath,
    manviFindings = [],
    dismissedFindingKeys,
    onDismissFinding,
    onCopyFinding,
    onPromoteFinding,
  }: Props = $props();

  interface DraftAnchor {
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    rowKey: string;
    /** `draftScopeKey` when it was opened: its line number means nothing in another. */
    scopeKey: string | undefined;
  }

  let draftAnchor = $state<DraftAnchor | null>(null);
  let draftNote = $state("");
  let hydratedDraftKey: string | null = null;

  function anchorDraftKey(anchor: DraftAnchor | null): string | null {
    if (!anchor?.scopeKey) return null;
    return diffCommentDraftKey(
      anchor.scopeKey,
      anchor.filePath,
      anchor.side,
      anchor.lineNumber,
      anchor.lineNumber,
    );
  }

  const activeDraftKey = $derived(anchorDraftKey(draftAnchor));

  $effect(() => {
    const key = activeDraftKey;
    if (!key || hydratedDraftKey !== key) return;
    if (draftNote !== "") {
      composerDraftStore.set(key, { kind: "diff-comment", note: draftNote });
    } else if (composerDraftStore.has(key)) {
      composerDraftStore.delete(key);
    }
  });

  async function openDraftAnchor(opened: Omit<DraftAnchor, "scopeKey">): Promise<void> {
    const next: DraftAnchor = { ...opened, scopeKey: draftScopeKey };
    if (draftAnchor?.rowKey === next.rowKey) return;
    if (draftAnchor && draftNote.trim().length > 0) {
      const ok = await confirmDiscardDraft({
        dirty: true,
        title: "Switch review comment?",
        message: "Discard your unsaved comment on the current line to comment on another line?",
        confirmLabel: "Discard and switch",
      });
      if (!ok || next.scopeKey !== draftScopeKey) return;
      const prevKey = anchorDraftKey(draftAnchor);
      if (prevKey) composerDraftStore.delete(prevKey);
    }
    const nextKey = anchorDraftKey(next);
    hydratedDraftKey = nextKey;
    draftAnchor = next;
    draftNote = nextKey ? (composerDraftStore.get<DiffCommentDraft>(nextKey)?.note ?? "") : "";
  }

  $effect(() => {
    const scope = draftScopeKey;
    untrack(() => {
      if (!draftAnchor || draftAnchor.scopeKey === scope) return;
      // The note itself stays in the draft store, under the scope it was written in.
      hydratedDraftKey = null;
      draftAnchor = null;
      draftNote = "";
    });
  });

  async function closeDraftAnchor(): Promise<void> {
    const ok = await confirmDiscardDraft({
      dirty: draftNote.trim().length > 0,
      title: "Discard review comment?",
      message: "Your unsaved review comment will be discarded.",
      confirmLabel: "Discard comment",
    });
    if (!ok) return;
    if (activeDraftKey) composerDraftStore.delete(activeDraftKey);
    hydratedDraftKey = null;
    draftAnchor = null;
    draftNote = "";
  }

  function submitDraftComment() {
    if (!draftAnchor || !onAddComment || !draftNote.trim()) return;
    const key = activeDraftKey;
    onAddComment({
      filePath: draftAnchor.filePath,
      startLine: draftAnchor.lineNumber,
      endLine: draftAnchor.lineNumber,
      side: draftAnchor.side,
      snippet: draftAnchor.snippet,
      note: draftNote.trim(),
    });
    if (key) composerDraftStore.delete(key);
    hydratedDraftKey = null;
    draftAnchor = null;
    draftNote = "";
  }

  function commentsForLine(filePath: string, lineNumber: number, side: ReviewCommentSide): ReviewComment[] {
    return comments.filter(
      (c) => c.filePath === filePath && c.side === side && lineNumber >= c.startLine && lineNumber <= c.endLine,
    );
  }

  let severityFilter = $state("all");
  let personaFilter = $state("all");

  const findingPersonas = $derived.by(() => {
    const unique = new Set<string>();
    for (const f of manviFindings) {
      if (f.persona) unique.add(f.persona);
    }
    return [...unique].sort();
  });

  const visibleFindings = $derived.by(() =>
    manviFindings.filter((f) => {
      if (dismissedFindingKeys?.has(manviFindingKey(f))) return false;
      if (severityFilter !== "all" && f.severity.toLowerCase() !== severityFilter) return false;
      if (personaFilter !== "all" && f.persona !== personaFilter) return false;
      return true;
    }),
  );

  function findingsForLine(
    filePath: string,
    lineNumber: number,
    side: ReviewCommentSide,
  ): PRReviewComment[] {
    return visibleFindings.filter((f) => {
      if (f.path !== filePath || f.line !== lineNumber) return false;
      const targetSide = manviSideToReviewSide(f.side);
      return targetSide === side || (side === "ctx" && targetSide === "new");
    });
  }

  function fileFindingCount(filePath: string): number {
    return visibleFindings.filter((f) => f.path === filePath).length;
  }

  // Derived so a change to any other preference does not tokenize every line again.
  const syntaxOn = $derived($interfaceStore.diffSyntaxHighlight);

  /** One line's syntax spans; a single plain one when the reader turned diff colours off. */
  function lineSpans(language: SupportedLanguage, line: UnifiedDiffLine): DiffSpan[] {
    return composeLineSpans(
      line.text,
      language,
      undefined,
      line.kind === "del" ? "Removed" : "Added",
      [],
      { syntax: line.kind !== "meta" && syntaxOn },
    );
  }

  function fileCommentCount(filePath: string): number {
    return comments.filter((c) => c.filePath === filePath).length;
  }

  const files = $derived(fileList ?? splitUnifiedPatch(patch));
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

  const viewedCount = $derived(files.filter((file) => viewedPaths?.has(file.path)).length);

  /** What the reader opened or folded. Any other file is as {@link isExpanded} has it. */
  let expandedMap = $state<Record<string, boolean>>({});
  let lineLimits = $state<Record<string, number>>({});

  const MAX_LINES_PER_FILE = 400;
  const LINE_CHUNK_SIZE = 400;
  const MAX_RENDERED_LINES_PER_FILE = 2000;

  /**
   * Which diff line each review thread goes under, keyed by {@link threadLineKey}.
   * A thread whose line is not drawn here (outdated, on the whole file, or
   * past the lines this diff shows so far) goes to `unplaced`, listed above the
   * files, so none is dropped. "Show more" then moves it under its line.
   */
  const threadPlacement = $derived.by(() => {
    const placed = new Map<string, PullRequestReviewThread[]>();
    const byFile = new Map<string, { total: number; unresolved: number }>();
    const unplaced: PullRequestReviewThread[] = [];
    if (reviewThreads.length === 0) return { placed, byFile, unplaced };

    const drawable = new Set<string>();
    files.forEach((file, idx) => {
      const limit = Math.min(lineLimits[`${idx}:${file.path}`] ?? MAX_LINES_PER_FILE, MAX_RENDERED_LINES_PER_FILE);
      for (const line of file.hunks.flatMap((hunk) => hunk.lines).slice(0, limit)) {
        for (const key of threadLineKeys(file.path, line)) drawable.add(key);
      }
    });
    for (const thread of reviewThreads) {
      const key = threadLineKey(thread.path, thread.diff_side, thread.line ?? 0);
      if (thread.is_outdated || !drawable.has(key)) {
        unplaced.push(thread);
        continue;
      }
      placed.set(key, [...(placed.get(key) ?? []), thread]);
      const counts = byFile.get(thread.path) ?? { total: 0, unresolved: 0 };
      counts.total += 1;
      if (!thread.is_resolved) counts.unresolved += 1;
      byFile.set(thread.path, counts);
    }
    return { placed, byFile, unplaced };
  });

  function threadLineKey(filePath: string, side: string, line: number): string {
    return `${side}:${line}:${filePath}`;
  }

  /** The keys a drawn line answers to: a context line is on both sides of the diff. */
  function threadLineKeys(filePath: string, line: UnifiedDiffLine): string[] {
    const keys: string[] = [];
    if (line.kind !== "add" && line.oldLine) keys.push(threadLineKey(filePath, "LEFT", line.oldLine));
    if (line.kind !== "del" && line.newLine) keys.push(threadLineKey(filePath, "RIGHT", line.newLine));
    return keys;
  }

  function threadsForLine(filePath: string, line: UnifiedDiffLine): PullRequestReviewThread[] {
    if (threadPlacement.placed.size === 0) return [];
    return threadLineKeys(filePath, line).flatMap((key) => threadPlacement.placed.get(key) ?? []);
  }

  let unplacedOpen = $state(true);

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  $effect(() => {
    // A list that grows or fills in is the same diff: keep what the reader opened.
    if (fileList) return;
    void files;
    expandedMap = {};
    lineLimits = {};
    fileFilter = "";
  });

  function isExpanded(key: string, path: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    if (viewedPaths?.has(path)) return false;
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    return files.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  function toggleFile(key: string, path: string) {
    const opening = !isExpanded(key, path);
    expandedMap = { ...expandedMap, [key]: opening };
    const state = fileStates[path];
    if (opening && state?.missing && !state.loading && !state.error) onLoadFile?.(path);
  }

  /** Folds a file marked viewed and opens one that no longer is, as GitHub does. */
  function toggleViewed(key: string, path: string, viewed: boolean) {
    if (isExpanded(key, path) === viewed) toggleFile(key, path);
    onToggleViewed?.(path, viewed);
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

{#snippet threadCard(thread: PullRequestReviewThread, showLocation: boolean)}
  <ReviewThreadCard
    {thread}
    {showLocation}
    busy={threadsBusy}
    draftKey={threadDraftKey?.(thread.id)}
    onReply={onReplyThread}
    onResolve={onResolveThread}
    onSend={onSendThread}
    sending={sendingThread}
    repoPath={threadsRepoPath}
  />
{/snippet}

<div class="space-y-2 text-meta">
  {#if redacted || truncated}
    <div class="flex flex-wrap items-center gap-2 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-textPrimary">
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

  {#if threadPlacement.unplaced.length > 0}
    {@const unplaced = threadPlacement.unplaced}
    <div class="overflow-hidden rounded border border-border bg-background" data-testid="unified-unplaced-threads">
      <button
        type="button"
        class="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-left text-micro text-textPrimary transition-colors hover:bg-background/80"
        aria-expanded={unplacedOpen}
        onclick={() => (unplacedOpen = !unplacedOpen)}
      >
        {#if unplacedOpen}
          <ChevronDown size={13} class="shrink-0 text-textMuted" />
        {:else}
          <ChevronRight size={13} class="shrink-0 text-textMuted" />
        {/if}
        <span>
          {unplaced.length} review {unplaced.length === 1 ? "thread" : "threads"} not on a line shown below ({unplaced.filter((t) => !t.is_resolved).length} unresolved)
        </span>
      </button>
      {#if unplacedOpen}
        {#each unplaced as thread (thread.id)}
          {@render threadCard(thread, true)}
        {/each}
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
        {#if onToggleViewed}
          · <span data-testid="unified-viewed-count">{viewedCount}/{files.length} viewed</span>
        {/if}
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

    {#if manviFindings.length > 0}
      <div
        class="flex flex-wrap items-center gap-2 rounded border border-warn/35 bg-warn/5 px-2.5 py-1.5 text-micro text-textMuted"
        data-testid="unified-manvi-filters"
      >
        <span class="font-medium text-textPrimary">
          Manvi findings ({visibleFindings.length}/{manviFindings.length})
        </span>
        <label class="flex items-center gap-1">
          <span>Severity</span>
          <select
            class="gp-select text-micro!"
            data-size="sm"
            aria-label="Filter Manvi findings by severity"
            data-testid="unified-manvi-severity-filter"
            bind:value={severityFilter}
          >
            <option value="all">all</option>
            <option value="critical">critical</option>
            <option value="high">high</option>
            <option value="medium">medium</option>
            <option value="low">low</option>
          </select>
        </label>
        <label class="flex items-center gap-1">
          <span>Persona</span>
          <select
            class="gp-select text-micro!"
            data-size="sm"
            aria-label="Filter Manvi findings by persona"
            data-testid="unified-manvi-persona-filter"
            bind:value={personaFilter}
          >
            <option value="all">all</option>
            {#each findingPersonas as persona (persona)}
              <option value={persona}>{persona}</option>
            {/each}
          </select>
        </label>
      </div>
    {/if}

    {#if files.length > 4}
      <div class="flex items-center gap-1.5 rounded border border-border/65 bg-background px-2 py-1">
        <Filter size={11} class="shrink-0 text-textMuted" />
        <input
          bind:value={fileFilter}
          type="text"
          placeholder="Filter files…"
          aria-label="Filter changed files"
          class="flex-1 min-w-0 bg-transparent text-micro text-textPrimary outline-none placeholder:text-textMuted"
        />
      </div>
    {/if}

    <div class="space-y-1.5">
      {#each indexedFiles as { file, key } (key)}
        {@const open = isExpanded(key, file.path)}
        {@const fileState = fileStates[file.path]}
        {@const threadCounts = threadPlacement.byFile.get(file.path)}
        <div class="rounded border border-border bg-background overflow-hidden">
          <div class="flex items-center">
          <button
            type="button"
            class="min-w-0 flex-1 flex items-center justify-between gap-2 px-2.5 py-1.5 text-left hover:bg-background/80 transition-colors"
            aria-expanded={open}
            onclick={() => toggleFile(key, file.path)}
          >
            <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro text-textPrimary">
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
              {#if threadCounts}
                <span class="gp-chip" data-tone={threadCounts.unresolved > 0 ? "warn" : "ok"} data-testid="unified-file-thread-count">
                  {threadCounts.total} thread{threadCounts.total === 1 ? "" : "s"}
                </span>
              {/if}
              {#if fileCommentCount(file.path) > 0}
                <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                  {fileCommentCount(file.path)} note{fileCommentCount(file.path) === 1 ? "" : "s"}
                </span>
              {/if}
              {#if fileFindingCount(file.path) > 0}
                <span class="gp-chip" data-tone="warn" data-testid="unified-file-manvi-count">
                  {fileFindingCount(file.path)} finding{fileFindingCount(file.path) === 1 ? "" : "s"}
                </span>
              {/if}
              {#if file.status !== "modified"}
                <span class="gp-chip" data-tone={statusTone(file.status)}>{file.status}</span>
              {/if}
              {#if !file.binary}
                <span class="text-ok">+{file.additions}</span>
                <span class="text-danger">−{file.deletions}</span>
              {/if}
              {#if changedSinceViewed?.has(file.path)}
                <span class="gp-chip" data-tone="warn" title="This file changed after you marked it viewed" data-testid="unified-file-changed-since">changed since</span>
              {/if}
            </span>
          </button>
          {#if onToggleViewed}
            <div class="shrink-0 px-2.5">
              <Checkbox
                label="Viewed"
                ariaLabel="Viewed: {file.path}"
                testId="unified-file-viewed"
                checked={viewedPaths?.has(file.path) ?? false}
                onchange={(next) => toggleViewed(key, file.path, next)}
              />
            </div>
          {/if}
          </div>

          {#if open}
            {#if fileState?.truncated}
              <div class="px-3 py-1.5 text-micro text-warn" data-testid="unified-file-truncated">
                This file's diff was cut{fileState.totalBytes ? ` (total size ${formatByteCount(fileState.totalBytes)})` : ""}. Open it on GitHub for the rest.
              </div>
            {/if}
            {#if fileState?.missing}
              <div class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-micro text-textMuted" data-testid="unified-file-missing">
                {#if fileState.error}
                  <span class="min-w-0 flex-1 text-danger" role="alert">{fileState.error}</span>
                {:else}
                  <span>{fileState.loading ? "Loading this file's diff…" : "This file's diff is not loaded yet."}</span>
                {/if}
                {#if onLoadFile && !fileState.loading}
                  <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => onLoadFile?.(file.path)}>
                    {fileState.error ? "Try again" : "Load diff"}
                  </button>
                {/if}
              </div>
            {:else if file.binary}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                Binary file differs.
              </div>
            {:else if file.hunks.length === 0}
              <div class="px-3 py-2 text-micro font-mono text-textMuted">
                No line hunks (mode/rename change only).
              </div>
            {:else}
              <!-- Its own derived: a line that read `file` would tokenize again on every key typed in the file filter. -->
              {@const language = detectLanguageFromPath(file.path)}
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
                      {@const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0)}
                      {@const rowKey = `${key}:${hunkIdx}:${lineIdx}`}
                      {@const lineComments = lineNum > 0 ? commentsForLine(file.path, lineNum, side) : []}
                      {@const lineFindings = lineNum > 0 ? findingsForLine(file.path, lineNum, side) : []}
                      <div
                        class="group flex items-stretch whitespace-pre {line.kind === 'add'
                          ? 'bg-ok/10 text-textPrimary'
                          : line.kind === 'del'
                            ? 'bg-danger/10 text-textPrimary'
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
                            onclick={() =>
                              void openDraftAnchor({
                                filePath: file.path,
                                lineNumber: lineNum,
                                side,
                                snippet: `${line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "} ${line.text}`,
                                rowKey,
                              })}
                          >
                            <MessageSquarePlus size={11} />
                          </button>
                        {/if}
                        <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{line.oldLine ?? ""}</span>
                        <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60">{line.newLine ?? ""}</span>
                        <span class="w-5 shrink-0 text-center select-none">{line.kind === "add" ? "+" : line.kind === "del" ? "-" : line.kind === "meta" ? "\\" : " "}</span>
                        <span class="px-1.5 flex-1">{#each lineSpans(language, line) as span, spanIdx (spanIdx)}{#if span.token === "text"}{span.text}{:else}<span class={tokenClass(span.token)}>{span.text}</span>{/if}{/each}</span>
                      </div>
                      {#each threadsForLine(file.path, line) as thread (thread.id)}
                        {@render threadCard(thread, false)}
                      {/each}
                      {#each lineFindings as finding (manviFindingKey(finding))}
                        {@const fKey = manviFindingKey(finding)}
                        <div
                          class="mx-4 my-1 flex flex-col gap-1 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary"
                          data-testid="unified-manvi-finding"
                        >
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            <span class="flex flex-wrap items-center gap-1.5">
                              <span class="gp-chip" data-tone={manviSeverityTone(finding.severity)}>{finding.severity}</span>
                              <span class="gp-chip" data-tone="neutral">Manvi · {finding.persona}</span>
                              <span class="font-mono text-textMuted">{finding.path}:{finding.line}</span>
                            </span>
                            <span class="flex items-center gap-1 shrink-0">
                              {#if onCopyFinding}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="ghost"
                                  data-testid="unified-manvi-copy"
                                  onclick={() => onCopyFinding?.(finding)}
                                >Copy</button>
                              {/if}
                              {#if onPromoteFinding}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="ghost"
                                  data-testid="unified-manvi-promote"
                                  onclick={() => onPromoteFinding?.(finding)}
                                >Draft comment</button>
                              {/if}
                              {#if onDismissFinding}
                                <button
                                  type="button"
                                  class="gp-btn"
                                  data-size="sm"
                                  data-variant="ghost"
                                  data-testid="unified-manvi-dismiss"
                                  onclick={() => onDismissFinding?.(fKey)}
                                >Dismiss</button>
                              {/if}
                            </span>
                          </div>
                          <p class="whitespace-pre-wrap break-words">{finding.body}</p>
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
                          <div class="text-micro font-mono text-textMuted">
                            Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}
                          </div>
                          <textarea
                            class="gp-field-multi w-full min-h-12 text-xs"
                            placeholder="Write a review comment…"
                            aria-label={`Review note for ${draftAnchor.filePath}:${draftAnchor.lineNumber}`}
                            bind:value={draftNote}
                            onkeydown={(e) => {
                              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                                e.preventDefault();
                                submitDraftComment();
                              } else if (e.key === "Escape") {
                                e.preventDefault();
                                void closeDraftAnchor();
                              }
                            }}
                          ></textarea>
                          <div class="flex items-center justify-end gap-1.5">
                            <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={() => void closeDraftAnchor()}>Cancel</button>
                            <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim()} onclick={submitDraftComment}>Add comment</button>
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
