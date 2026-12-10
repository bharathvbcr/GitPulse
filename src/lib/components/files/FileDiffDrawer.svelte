<script lang="ts">
  import { untrack } from "svelte";
  import {
    ArrowUpRight,
    Check,
    Layers,
    RefreshCw,
    ShieldAlert,
    Undo2,
    X,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { repoStore, type DiffPayload } from "../../stores/repoStore";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { parseUnifiedDiff, type AnnotatedDiffLine } from "../../diff/wordDiff";
  import { buildFilePatchForHunk } from "../../diff/patchBuilder";
  import { extractDiffDrawerHunks, type DiffDrawerHunk } from "../../diff/fileDiffHunks";
  import { requestReveal } from "../../files/revealRequests";
  import { isUntrackedStatusCode, type StatusLike } from "../../files/fileStatus";
  import { describeError } from "../../ui/copy/describeFailure";

  let {
    repoPath,
    filePath,
    status = null,
    onOpenHistoryDiff,
    onClose,
  }: {
    repoPath: string | null;
    filePath: string;
    status?: StatusLike | null;
    onOpenHistoryDiff?: () => void;
    onClose?: () => void;
  } = $props();

  let unstagedPayload = $state<DiffPayload | null>(null);
  let stagedPayload = $state<DiffPayload | null>(null);
  let loading = $state(false);
  let errorMsg = $state<string | null>(null);
  let mutatingKey = $state<string | null>(null);
  let inflight: AsyncGuard | null = null;
  const contentRevisions = repoStore.contentRevisions;

  const unstagedLines = $derived<AnnotatedDiffLine[]>(
    unstagedPayload?.text ? parseUnifiedDiff(unstagedPayload.text) : [],
  );
  const stagedLines = $derived<AnnotatedDiffLine[]>(
    stagedPayload?.text ? parseUnifiedDiff(stagedPayload.text) : [],
  );

  const unstagedHunks = $derived<DiffDrawerHunk[]>(extractDiffDrawerHunks(unstagedLines));
  const stagedHunks = $derived<DiffDrawerHunk[]>(extractDiffDrawerHunks(stagedLines));

  const isBinary = $derived(
    unstagedLines.some((l) => l.type === "binary") ||
      stagedLines.some((l) => l.type === "binary"),
  );
  const isUntracked = $derived(Boolean(status && isUntrackedStatusCode(status.status_code)));
  const totalHunks = $derived(unstagedHunks.length + stagedHunks.length);

  async function loadDiffs(repo: string | null, path: string) {
    if (!repo || !path) {
      inflight?.cancel();
      unstagedPayload = null;
      stagedPayload = null;
      errorMsg = null;
      loading = false;
      return;
    }
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loading = true;
    errorMsg = null;
    try {
      const [unstaged, staged] = await Promise.all([
        invoke<DiffPayload>("cmd_get_file_diff", {
          repoPath: repo,
          filePath: path,
          isStaged: false,
          ignoreWhitespace: false,
        }),
        invoke<DiffPayload>("cmd_get_file_diff", {
          repoPath: repo,
          filePath: path,
          isStaged: true,
          ignoreWhitespace: false,
        }),
      ]);
      if (!guard.isLive()) return;
      unstagedPayload = unstaged;
      stagedPayload = staged;
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      errorMsg = describeError(err, "repo");
      unstagedPayload = null;
      stagedPayload = null;
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  $effect(() => {
    const repo = repoPath;
    const path = filePath;
    const code = status?.status_code ?? "";
    const adds = status?.additions ?? 0;
    const dels = status?.deletions ?? 0;
    const rev = $contentRevisions;
    void code;
    void adds;
    void dels;
    void rev;
    untrack(() => {
      void loadDiffs(repo, path);
    });
  });

  $effect(() => {
    return () => {
      inflight?.cancel();
    };
  });

  function jumpToHunk(hunk: DiffDrawerHunk) {
    if (!filePath) return;
    requestReveal(filePath, hunk.revealLine, 1);
  }

  async function handleHunkAction(hunk: DiffDrawerHunk, isStaging: boolean) {
    if (mutatingKey !== null || !filePath) return;
    const sourceLines = isStaging ? unstagedLines : stagedLines;
    const patch = buildFilePatchForHunk(sourceLines, filePath, hunk.headerIndex);
    if (!patch) return;
    const key = `${isStaging ? "stage" : "unstage"}:${hunk.headerIndex}`;
    mutatingKey = key;
    errorMsg = null;
    try {
      const outcome = await repoStore.stageSelectivePatch(patch, isStaging);
      if (!outcome.ok) {
        errorMsg = outcome.error ?? (isStaging ? "Couldn't stage hunk" : "Couldn't unstage hunk");
        return;
      }
      await loadDiffs(repoPath, filePath);
    } finally {
      if (mutatingKey === key) mutatingKey = null;
    }
  }

  async function stageWholeUntrackedFile() {
    if (mutatingKey !== null || !filePath) return;
    mutatingKey = "stage-file";
    errorMsg = null;
    try {
      const outcome = await repoStore.stageFile(filePath);
      if (!outcome.ok) {
        errorMsg = outcome.error ?? "Couldn't stage file";
        return;
      }
      await loadDiffs(repoPath, filePath);
    } finally {
      if (mutatingKey === "stage-file") mutatingKey = null;
    }
  }
</script>

{#snippet hunkCard(hunk: DiffDrawerHunk, staged: boolean, truncated: boolean)}
  {@const actionKey = `${staged ? "unstage" : "stage"}:${hunk.headerIndex}`}
  {@const isBusy = mutatingKey === actionKey}
  <section
    class="rounded-lg border border-edgeSoft bg-surface/40 overflow-hidden"
    data-diff-hunk={staged ? "staged" : "unstaged"}
  >
    <div class="flex items-center justify-between gap-2 px-2 py-1 bg-surface/80">
      <button
        type="button"
        onclick={() => jumpToHunk(hunk)}
        class="flex-1 min-w-0 flex items-center gap-1.5 text-left font-mono text-micro text-info hover:text-textPrimary transition-colors cursor-pointer truncate"
        title="Scroll editor to line {hunk.revealLine}"
        data-hunk-jump={hunk.revealLine}
      >
        <span class="shrink-0 font-semibold">L{hunk.revealLine}</span>
        <span class="truncate text-textMuted">{hunk.contextHeading || hunk.header}</span>
      </button>

      <div class="flex items-center gap-1.5 shrink-0">
        {#if hunk.additions > 0}
          <span class="text-micro font-mono text-ok">+{hunk.additions}</span>
        {/if}
        {#if hunk.deletions > 0}
          <span class="text-micro font-mono text-danger">-{hunk.deletions}</span>
        {/if}
        <button
          type="button"
          onclick={() => void handleHunkAction(hunk, !staged)}
          disabled={mutatingKey !== null || truncated}
          class="gp-btn px-1.5! text-micro flex items-center gap-1 {staged
            ? 'text-warn hover:text-warn'
            : 'text-ok hover:text-ok'}"
          data-size="sm"
          data-hunk-action={staged ? "unstage" : "stage"}
          title={truncated
            ? "Diff was truncated; open in History Diff to stage"
            : staged
              ? "Unstage this hunk"
              : "Stage this hunk"}
        >
          {#if staged}
            <Undo2 size={11} />
            <span>{isBusy ? "Unstaging…" : "Unstage hunk"}</span>
          {:else}
            <Check size={11} />
            <span>{isBusy ? "Staging…" : "Stage hunk"}</span>
          {/if}
        </button>
      </div>
    </div>

    <div class="overflow-x-auto font-mono text-micro leading-5 select-text">
      {#each hunk.lines as line, lineIdx (`${hunk.headerIndex}:${lineIdx}`)}
        <div
          class="flex items-baseline whitespace-pre px-2 {line.type === 'add'
            ? 'bg-ok/10 text-textPrimary'
            : line.type === 'del'
              ? 'bg-danger/10 text-textPrimary'
              : 'text-textMuted'}"
        >
          <span class="w-8 shrink-0 text-right pr-2 text-faint select-none">
            {line.newNo ?? line.oldNo ?? ""}
          </span>
          <span
            class="w-3 shrink-0 select-none font-semibold {line.type === 'add'
              ? 'text-ok'
              : line.type === 'del'
                ? 'text-danger'
                : 'text-faint'}"
          >
            {line.type === "add" ? "+" : line.type === "del" ? "-" : " "}
          </span>
          <span class="flex-1 min-w-0">
            {line.type === "add" || line.type === "del" || line.type === "ctx"
              ? line.content.slice(1)
              : line.content}
          </span>
        </div>
      {/each}
    </div>
  </section>
{/snippet}

<div class="flex-1 flex flex-col min-h-0 min-w-0 bg-background overflow-hidden" data-file-diff-drawer>
  <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 gp-section-edge shrink-0 text-xs">
    <div class="flex items-center gap-1.5 min-w-0">
      <Layers size={12} class="text-info shrink-0" />
      <span class="font-semibold text-textPrimary truncate">Changes</span>
      {#if totalHunks > 0}
        <span class="gp-chip font-mono shrink-0" data-kind="count" data-tone="neutral">
          {totalHunks}
        </span>
      {/if}
    </div>

    <div class="flex items-center gap-1 shrink-0">
      {#if onOpenHistoryDiff}
        <button
          type="button"
          onclick={onOpenHistoryDiff}
          class="gp-btn px-1.5! text-micro flex items-center gap-1 text-info"
          data-size="sm"
          data-open-history-diff
          title="Open this file in History Diff"
        >
          <span>Open in History Diff</span>
          <ArrowUpRight size={11} />
        </button>
      {/if}
      <button
        type="button"
        onclick={() => void loadDiffs(repoPath, filePath)}
        disabled={loading}
        class="gp-icon-btn text-textMuted hover:text-textPrimary"
        data-size="sm"
        aria-label="Refresh file changes"
        title="Refresh file changes"
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
      </button>
      {#if onClose}
        <button
          type="button"
          onclick={onClose}
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          aria-label="Close Changes drawer"
          title="Close Changes drawer"
        >
          <X size={12} />
        </button>
      {/if}
    </div>
  </div>

  <div class="flex-1 overflow-y-auto p-2.5 space-y-3 min-h-0">
    {#if errorMsg}
      <div class="gp-notice text-xs flex items-start gap-2" data-tone="danger" role="alert">
        <ShieldAlert size={14} class="shrink-0 mt-0.5 text-danger" />
        <span class="min-w-0 break-words">{errorMsg}</span>
      </div>
    {/if}

    {#if loading && unstagedPayload === null && stagedPayload === null}
      <div class="py-8 text-center text-xs text-textMuted">Loading file changes…</div>
    {:else if isBinary}
      <div class="py-8 px-3 text-center text-xs text-textMuted space-y-2">
        <p class="font-medium text-textPrimary">Binary file changed</p>
        <p class="text-micro">Hunk-level staging is unavailable for binary files.</p>
      </div>
    {:else if totalHunks === 0}
      <div class="py-8 px-3 text-center text-xs text-textMuted space-y-2">
        {#if isUntracked}
          <p class="font-medium text-textPrimary">Untracked file</p>
          <p class="text-micro">Stage this file to track its contents in the Git index.</p>
          <button
            type="button"
            onclick={() => void stageWholeUntrackedFile()}
            disabled={mutatingKey !== null}
            class="gp-btn text-ok mx-auto inline-flex items-center gap-1"
            data-size="sm"
          >
            <Check size={11} />
            <span>{mutatingKey === "stage-file" ? "Staging…" : "Stage file"}</span>
          </button>
        {:else}
          <p class="font-medium text-textPrimary">No uncommitted hunks</p>
          <p class="text-micro">This file matches HEAD and the Git index.</p>
        {/if}
      </div>
    {:else}
      {#if unstagedHunks.length > 0}
        <div class="space-y-2" data-diff-section="unstaged">
          <div class="flex items-center justify-between gap-2">
            <span class="gp-label text-warn">Unstaged ({unstagedHunks.length})</span>
            {#if unstagedPayload?.truncated}
              <span class="text-micro text-warn">Truncated</span>
            {/if}
          </div>
          {#each unstagedHunks as hunk (`u:${hunk.headerIndex}`)}
            {@render hunkCard(hunk, false, Boolean(unstagedPayload?.truncated))}
          {/each}
        </div>
      {/if}

      {#if stagedHunks.length > 0}
        <div class="space-y-2" data-diff-section="staged">
          <div class="flex items-center justify-between gap-2">
            <span class="gp-label text-ok">Staged ({stagedHunks.length})</span>
            {#if stagedPayload?.truncated}
              <span class="text-micro text-warn">Truncated</span>
            {/if}
          </div>
          {#each stagedHunks as hunk (`s:${hunk.headerIndex}`)}
            {@render hunkCard(hunk, true, Boolean(stagedPayload?.truncated))}
          {/each}
        </div>
      {/if}
    {/if}
  </div>
</div>
