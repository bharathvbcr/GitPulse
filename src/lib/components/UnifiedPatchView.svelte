<script lang="ts">
  import { ChevronDown, ChevronRight, FileDiff, Funnel, MessageSquarePlus, Trash } from "@lucide/svelte";
  import MarkdownBody from "./MarkdownBody.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { highlightDiffSides, resolveLineTokens, usesBackendHighlight } from "../diff/highlight";
  import {
    detectBackendLanguageFromPath,
    detectLanguageFromPath,
    tokenClass,
    type SyntaxToken,
  } from "../files/syntaxHighlight";
  import {
    splitUnifiedPatch,
    type UnifiedDiffLine,
    type UnifiedFileStatus,
  } from "../diff/unifiedPatch";
  import {
    extractIdentifierFromPointerEvent,
    resolveSymbolDefinitionDetailed,
    type ResolvedSymbolPeek,
    type SymbolPeekResult,
  } from "../codeintel/inlineNavigation";
  import { saveDiffReturnBookmark } from "../diff/returnBookmark";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import { requestReveal } from "../files/revealRequests";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import type { PopoverAnchor } from "../ui/popover";
  import SymbolPeekPopover from "./SymbolPeekPopover.svelte";
  import type { PreReviewFinding } from "../diff/preReview";
  import PreReviewFindingCard from "./PreReviewFindingCard.svelte";

  interface Props {
    patch: string;
    repoPath?: string | null;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    onSymbolClick?: (symbolName: string, context: { filePath: string; lineNumber: number }) => void;
    findings?: readonly PreReviewFinding[];
    promotedFindingIds?: ReadonlySet<string>;
    onPromoteFinding?: (finding: PreReviewFinding, snippet: string) => void;
    onDismissFinding?: (findingId: string) => void;
  }

  let {
    patch,
    repoPath = null,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    onAddComment,
    onRemoveComment,
    onSymbolClick,
    findings = [],
    promotedFindingIds = new Set<string>(),
    onPromoteFinding,
    onDismissFinding,
  }: Props = $props();

  const activeRepoPath = $derived(repoPath ?? $currentRepoPath ?? "");

  let peekOpen = $state(false);
  let peekLoading = $state(false);
  let peekSymbolName = $state("");
  let peekFilePath = $state("");
  let peekLineNumber = $state(0);
  let peekResult = $state<SymbolPeekResult | null>(null);
  let peekAnchor = $state<PopoverAnchor | null>(null);
  let peekGuard: AsyncGuard | null = null;

  function closeSymbolPeek(): void {
    peekGuard?.cancel();
    peekGuard = null;
    peekOpen = false;
    peekLoading = false;
  }

  async function openSymbolPeek(
    symbolName: string,
    filePath: string,
    anchor: PopoverAnchor,
    lineNumber = 0,
  ): Promise<void> {
    const repo = activeRepoPath;
    if (!repo || !symbolName) return;
    peekGuard?.cancel();
    const guard = createAsyncGuard();
    peekGuard = guard;
    peekSymbolName = symbolName;
    peekFilePath = filePath;
    peekLineNumber = lineNumber;
    peekAnchor = anchor;
    peekResult = null;
    peekLoading = true;
    peekOpen = true;

    const resolved = await resolveSymbolDefinitionDetailed(repo, symbolName, filePath);
    if (!guard.isLive()) return;
    peekResult = resolved;
    peekLoading = false;
  }

  function retrySymbolPeek(): void {
    if (!peekSymbolName || !peekAnchor) return;
    void openSymbolPeek(peekSymbolName, peekFilePath, peekAnchor, peekLineNumber);
  }

  function handlePatchLineClick(event: MouseEvent, filePath: string, lineNumber: number): void {
    if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
    if (!activeRepoPath && !onSymbolClick) return;
    const extracted = extractIdentifierFromPointerEvent(event);
    if (!extracted) return;
    event.preventDefault();
    event.stopPropagation();
    if (!activeRepoPath) {
      // No repository to resolve against here: hand the jump straight to the host.
      onSymbolClick?.(extracted.name, { filePath, lineNumber });
      return;
    }
    void openSymbolPeek(
      extracted.name,
      filePath,
      {
        kind: "point",
        x: event.clientX,
        y: event.clientY + 10,
      },
      lineNumber,
    );
  }

  function openPeekInCode(resolved: ResolvedSymbolPeek): void {
    const repo = activeRepoPath;
    const state = $repoStore;
    if (repo) {
      const activeTab = state.activeTab;
      saveDiffReturnBookmark({
        repoPath: repo,
        sourceTab: activeTab,
        sourceSection: state.viewSections[activeTab] ?? null,
        filePath: peekFilePath || null,
        commitId: null,
        isStaged: false,
        unifiedScroll: 0,
        splitScroll: 0,
        viewMode: "unified",
      });
    }
    if (onSymbolClick) {
      // The host owns cross-tab navigation (return stack with PR context,
      // DevMap build/refresh notices), so let it perform the jump.
      const symbolName = peekSymbolName || resolved.symbolName;
      const context = { filePath: peekFilePath, lineNumber: peekLineNumber };
      closeSymbolPeek();
      onSymbolClick(symbolName, context);
      return;
    }
    closeSymbolPeek();
    requestReveal(resolved.filePath, resolved.line, 1);
    repoStore.selectFilePath(resolved.filePath);
    repoStore.setActiveTab("code", "explorer");
  }

  $effect(() => () => {
    peekGuard?.cancel();
  });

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

  function findingsForLine(
    filePath: string,
    lineNumber: number,
    side: ReviewCommentSide,
  ): PreReviewFinding[] {
    if (findings.length === 0) return [];
    return findings.filter((f) => {
      if (f.anchor_status !== "line" || f.file_path !== filePath || f.start_line == null) return false;
      const sideMatches = f.side === side || (f.side === "new" && side === "ctx");
      return sideMatches && f.start_line === lineNumber;
    });
  }

  function fileLevelFindings(filePath: string): PreReviewFinding[] {
    if (findings.length === 0) return [];
    return findings.filter((f) => f.anchor_status === "file" && f.file_path === filePath);
  }

  function fileFindingCount(filePath: string): number {
    return findings.filter((f) => f.file_path === filePath).length;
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
  let backendTokensByLine = new WeakMap<UnifiedDiffLine, SyntaxToken[]>();
  let backendTokenRev = $state(0);
  let requestedFileKeys = new Set<string>();
  let patchHighlightGuard: AsyncGuard | null = null;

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

    patchHighlightGuard?.cancel();
    const guard = createAsyncGuard();
    patchHighlightGuard = guard;
    backendTokensByLine = new WeakMap();
    requestedFileKeys = new Set();

    return () => {
      guard.cancel();
    };
  });

  $effect(() => {
    const currentFiles = files;
    const guard = patchHighlightGuard;
    if (!guard) return;
    void expandedMap;

    for (let i = 0; i < currentFiles.length; i += 1) {
      const file = currentFiles[i];
      const key = `${i}:${file.path}`;
      if (!isExpanded(key) || file.binary || file.hunks.length === 0) continue;
      if (requestedFileKeys.has(key)) continue;
      requestedFileKeys.add(key);

      const backendLang = detectBackendLanguageFromPath(file.path);
      if (!usesBackendHighlight(backendLang)) continue;

      const fileLines: UnifiedDiffLine[] = [];
      for (const hunk of file.hunks) {
        for (const line of hunk.lines) {
          fileLines.push(line);
        }
      }
      if (fileLines.length === 0) continue;

      void highlightDiffSides(backendLang, fileLines).then((tokens) => {
        if (!guard.isLive() || !tokens) return;
        let updated = false;
        for (let j = 0; j < fileLines.length; j += 1) {
          const lineTokens = tokens[j];
          if (lineTokens) {
            backendTokensByLine.set(fileLines[j], lineTokens);
            updated = true;
          }
        }
        if (updated) backendTokenRev += 1;
      });
    }
  });

  function tokensForLine(filePath: string, line: UnifiedDiffLine): SyntaxToken[] {
    void backendTokenRev;
    const documentTokens = backendTokensByLine.get(line);
    return resolveLineTokens(line.text, detectLanguageFromPath(filePath), { documentTokens });
  }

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
      <div class="gp-field-shell flex items-center gap-1.5 rounded border border-border/65 bg-background px-2 py-1">
        <Funnel size={11} class="shrink-0 text-textMuted" />
        <input
          bind:value={fileFilter}
          type="text"
          placeholder="Filter files…"
          aria-label="Filter changed files"
          class="flex-1 min-w-0 bg-transparent text-micro text-text placeholder:text-textMuted"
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
              {#if fileFindingCount(file.path) > 0}
                <span class="gp-chip" data-tone="danger" data-testid="unified-file-finding-count">
                  {fileFindingCount(file.path)} finding{fileFindingCount(file.path) === 1 ? "" : "s"}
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
                {#each fileLevelFindings(file.path) as finding (finding.id)}
                  <div class="mx-3 my-1.5 font-sans">
                    <PreReviewFindingCard
                      {finding}
                      compact={true}
                      promoted={promotedFindingIds.has(finding.id)}
                      onPromote={onPromoteFinding ? (f) => onPromoteFinding?.(f, "") : undefined}
                      onDismiss={onDismissFinding}
                    />
                  </div>
                {/each}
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
                      {@const lineSnippet = `${line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "} ${line.text}`}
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
                        <!-- Justified: Cmd/Ctrl+click opens the inline symbol definition peek without adding thousands of tab stops. -->
                        <!-- svelte-ignore a11y_no_static_element_interactions -->
                        <!-- svelte-ignore a11y_click_events_have_key_events -->
                        <span
                          class="px-1.5 flex-1 {(onSymbolClick || activeRepoPath) && line.kind !== 'meta' ? 'cursor-text' : ''}"
                          data-diff-line-text
                          onclick={(e) => {
                            if (line.kind !== "meta") handlePatchLineClick(e, file.path, lineNum);
                          }}
                        >{#if line.kind === "meta"}{line.text}{:else}{#each tokensForLine(file.path, line) as token}<span class={tokenClass(token.type)}>{token.text}</span>{/each}{/if}</span>
                      </div>
                      {#each lineFindings as finding (finding.id)}
                        <div class="mx-4 my-1.5 font-sans" data-testid="unified-inline-finding">
                          <PreReviewFindingCard
                            {finding}
                            compact={true}
                            promoted={promotedFindingIds.has(finding.id)}
                            onPromote={onPromoteFinding ? (f) => onPromoteFinding?.(f, lineSnippet) : undefined}
                            onDismiss={onDismissFinding}
                          />
                        </div>
                      {/each}
                      {#each lineComments as c (c.id)}
                        <div class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
                          <div class="min-w-0 flex-1">
                            <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                            <MarkdownBody source={c.note} density="dense" class="mt-0.5 text-micro text-textPrimary select-text" />
                          </div>
                          {#if onRemoveComment}
                            <button
                              type="button"
                              class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                              data-size="sm"
                              aria-label="Remove review comment"
                              onclick={() => onRemoveComment?.(c.id)}
                            >
                              <Trash size={11} />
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

  <SymbolPeekPopover
    open={peekOpen}
    repoPath={activeRepoPath}
    symbolName={peekSymbolName}
    anchor={peekAnchor}
    loading={peekLoading}
    result={peekResult}
    onClose={closeSymbolPeek}
    onOpenInCode={openPeekInCode}
    onRetry={retrySymbolPeek}
  />
</div>
