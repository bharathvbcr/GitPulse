<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import type { LanguageInfo } from "../../files/types";
  import { loadFileHistory, type FileHistoryCommit } from "../../files/fileHistory";
  import { onMount, untrack } from "svelte";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { currentHeadTip } from "../../stores/headTip";
  import { invoke } from "../../ipc/invoke";
  import Activity from "@lucide/svelte/icons/activity";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Check from "@lucide/svelte/icons/check";
  import Undo2 from "@lucide/svelte/icons/undo-2";
  import Layers from "@lucide/svelte/icons/layers";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import FileText from "@lucide/svelte/icons/file-text";
  import Clock from "@lucide/svelte/icons/clock";
  import CheckCircle2 from "@lucide/svelte/icons/check-circle-2";
  import Flame from "@lucide/svelte/icons/flame";
  import PanelRightClose from "@lucide/svelte/icons/panel-right-close";
  import MessagesSquare from "@lucide/svelte/icons/messages-square";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import { maviStore } from "../../mavi/store.svelte";
  import { formatAge } from "../../storage/format";
  import { askConfirm } from "../../stores/modalStore";
  import { reportFailure } from "../../stores/mutationOutcome";
  import { runBatchDiscard } from "../../files/discardFlow";
  import { toastStore } from "../../stores/toastStore";
  import { promptQuickCommit } from "../../commit/quickCommit";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import {
    classifyFileChange,
    hasUnstagedChanges,
    statusBadgeClass,
    statusBadgeLabel,
    statusLiveKey,
    summarizeStatuses,
    understatedChurnTitle,
    understatedTotalTitle,
  } from "../../files/fileStatus";
  import { formatPathParts } from "../../files/formatPath";
  import LanguageLogo from "../LanguageLogo.svelte";
  import Skeleton from "../Skeleton.svelte";

  let {
    selectedFile = null,
    onSelectFile,
    onHide,
  }: {
    selectedFile?: string | null;
    onSelectFile?: (path: string) => void;
    /** Hides this column; the host remembers the choice. */
    onHide?: () => void;
  } = $props();

  let isRefreshing = $state(false);
  let lastRefreshed = $state<number>(Date.now());
  let recentCommits = $state<FileHistoryCommit[]>([]);
  /** Why the history list is empty when it is not "no commits": a failed or unsupported read. */
  let historyNote = $state<string | null>(null);
  let isLoadingCommits = $state(false);
  let commitGuard: AsyncGuard | null = null;

  // Language info for selected file
  let detectedLang = $state<{ name: string; color_hex: string; category: string } | null>(null);

  // Periodic refresh ticker for "just now" / relative age
  let tick = $state(0);
  onMount(() => {
    // Relative-age labels only need re-rendering while someone is looking at
    // them. The status poll already refuses to work on a hidden window; this
    // ticker used to keep firing behind other windows, invalidating derived
    // state across the pane every five seconds for a label nobody could see.
    const stopTicking = createAdaptiveTimer(() => (tick += 1), 5000);
    return () => {
      stopTicking();
      commitGuard?.cancel();
    };
  });

  let nowMs = $derived.by(() => {
    void tick;
    return Date.now();
  });

  // Mavi threads working in this repository. Git status alone says a file
  // changed; this says which conversation changed it, and whether it is
  // still at it, so a file is not discarded or committed from under an agent.
  onMount(() => {
    void maviStore.initMetadata().catch(() => {});
  });
  let agentEdits = $derived($currentRepoPath ? maviStore.touchedIn($currentRepoPath) : []);
  let agentThreads = $derived.by(() => {
    const byKey = new Map<string, { key: string; title: string; working: boolean; files: number; waiting: boolean }>();
    for (const edit of agentEdits) {
      const entry = byKey.get(edit.key) ?? { key: edit.key, title: edit.title, working: edit.working, files: 0, waiting: false };
      entry.files += 1;
      byKey.set(edit.key, entry);
    }
    for (const record of maviStore.records) {
      const entry = byKey.get(record.key);
      if (entry) entry.waiting = maviStore.status(record) === "needs_you";
    }
    return [...byKey.values()];
  });
  let agentByPath = $derived(new Map(agentEdits.map((e) => [e.path, e])));

  function openThread(key: string) {
    repoStore.setActiveTab("mavi");
    void maviStore.open(key);
  }

  let rawStatuses = $derived($repoStore.statuses);
  // Files an agent is editing right now lead the list.
  let statuses = $derived(
    agentEdits.some((e) => e.working)
      ? [...rawStatuses].sort((a, b) => Number(!!agentByPath.get(b.path)?.working) - Number(!!agentByPath.get(a.path)?.working))
      : rawStatuses,
  );
  let dash = $derived(summarizeStatuses(statuses));

  let stagedFiles = $derived(statuses.filter((s) => classifyFileChange(s) === "staged"));
  let unstagedFiles = $derived(statuses.filter((s) => classifyFileChange(s) === "unstaged"));
  let untrackedFiles = $derived(statuses.filter((s) => classifyFileChange(s) === "untracked"));
  let conflictedFiles = $derived(statuses.filter((s) => classifyFileChange(s) === "conflict"));
  let discardableFiles = $derived(statuses.filter((s) => hasUnstagedChanges(s)));

  let totalAdditions = $derived(dash.additions);
  let totalDeletions = $derived(dash.deletions);
  let totalTitle = $derived(understatedTotalTitle(dash));
  let isDirty = $derived(dash.dirty > 0);

  let activeFileStatus = $derived.by(() => {
    if (!selectedFile) return null;
    return statuses.find((s) => s.path === selectedFile) || null;
  });

  async function handleRefresh() {
    isRefreshing = true;
    try {
      await repoStore.refresh();
      lastRefreshed = Date.now();
    } finally {
      isRefreshing = false;
    }
  }

  async function stageAll() {
    return await repoStore.stageAll();
  }

  async function unstageAll() {
    return await repoStore.unstageAll();
  }

  async function stageFile(path: string) {
    return await repoStore.stageFile(path);
  }

  async function unstageFile(path: string) {
    return await repoStore.unstageFile(path);
  }

  async function discardFile(path: string) {
    // The repository this file belongs to, held across the confirm.
    const target = repoStore.captureTarget();
    const agent = agentByPath.get(path);
    const confirmed = await askConfirm({
      title: "Discard changes",
      message: agent?.working
        ? `The Mavi thread "${agent.title}" is editing ${path} right now. Discard all uncommitted changes to it anyway? This cannot be undone, and the agent may write to it again.`
        : `Discard all uncommitted changes to ${path}? This cannot be undone.`,
      confirmLabel: "Discard changes",
    });
    if (!confirmed) return;
    const outcome = await repoStore.discardChanges(path, target);
    reportFailure(outcome, "Couldn't discard the changes");
  }

  async function discardBatch(newOnly: boolean) {
    await runBatchDiscard({
      store: { ...repoStore, discardShown: repoStore.discardChangesBatch },
      ask: askConfirm,
      say: toastStore.add,
      shownPath: $currentRepoPath,
      newOnly,
      agentByPath: async () => agentByPath,
    });
  }

  // Load commit history & language detection when selectedFile changes
  async function loadFileDetails(repo: string, path: string) {
    commitGuard?.cancel();
    const guard = createAsyncGuard();
    commitGuard = guard;
    isLoadingCommits = true;
    // The heading changes to the new path synchronously. Clear the previous
    // path's payload in the same turn so its language/history can never be
    // presented under the new identity while either command is pending.
    detectedLang = null;
    recentCommits = [];
    historyNote = null;

    try {
      // 1. Language detection
      try {
        const langInfo = await invoke<LanguageInfo>(
          "cmd_detect_language",
          { filePath: path }
        );
        if (guard.isLive()) detectedLang = langInfo;
      } catch {
        if (guard.isLive()) detectedLang = null;
      }

      // 2. Commit history touching this file. A read that failed, or a path
      // the history query cannot express, says so instead of reading as
      // "no prior commits".
      const history = await loadFileHistory(invoke, repo, path, 6);
      if (!guard.isLive()) return;
      recentCommits = history.status === "loaded" ? history.commits : [];
      historyNote =
        history.status === "error"
          ? `Couldn't read this file's history: ${history.message}`
          : history.status === "unsupported"
            ? history.reason
            : null;
    } finally {
      if (guard.isLive()) isLoadingCommits = false;
    }
  }

  const statusKey = $derived(statusLiveKey($repoStore.statuses));
  $effect(() => {
    void statusKey;
    untrack(() => (lastRefreshed = Date.now()));
  });

  // Keyed by value on the repository, the selection and HEAD (see
  // `currentHeadTip`): a commit, pull or checkout is what can change this
  // file's history, and the store's other publishes are not. No teardown
  // cancels the load: `loadFileDetails` cancels its own predecessor, and
  // unmount is handled in `onMount`.
  $effect(() => {
    const repo = $currentRepoPath;
    const file = selectedFile;
    void $currentHeadTip;
    untrack(() => {
      if (repo && file) {
        void loadFileDetails(repo, file);
      } else {
        commitGuard?.cancel();
        commitGuard = null;
        isLoadingCommits = false;
        recentCommits = [];
        historyNote = null;
        detectedLang = null;
      }
    });
  });
</script>

<div class="flex flex-col h-full font-sans text-xs min-h-0 select-none overflow-y-auto gp-scroll">
  <!-- Top Live Pulse Header -->
  <div class="flex items-center justify-between px-3 py-2.5 shrink-0">
    <div class="flex items-center gap-2">
      {#if isDirty}
        <span class="relative flex h-2.5 w-2.5">
          <span class="animate-ping absolute inline-flex h-full w-full rounded-full bg-warn opacity-75"></span>
          <span class="relative inline-flex rounded-full h-2.5 w-2.5 bg-warn"></span>
        </span>
      {:else}
        <span class="relative inline-flex rounded-full h-2.5 w-2.5 bg-ok"></span>
      {/if}
      <span class="text-meta font-semibold text-textPrimary">Live pulse</span>
      <span class="text-micro text-textMuted font-mono">({formatAge(lastRefreshed, nowMs)})</span>
    </div>

    <div class="flex items-center gap-1">
      <button
        type="button"
        onclick={handleRefresh}
        title="Refresh status"
        aria-label="Refresh status"
        class="gp-icon-btn"
        data-size="sm"
      >
        <RefreshCw size={12} class={isRefreshing || $repoStore.isLoading ? "animate-spin" : ""} />
      </button>
      {#if onHide}
        <button
          type="button"
          onclick={onHide}
          title="Hide Live pulse"
          aria-label="Hide Live pulse"
          class="gp-icon-btn"
          data-size="sm"
          data-live-pulse-hide
        >
          <PanelRightClose size={12} />
        </button>
      {/if}
    </div>
  </div>

  <div class="p-3 space-y-4">
    <!-- Uncommitted Churn Metrics Grid -->
    <div>
      <div class="flex items-center justify-between gp-label mb-2">
        <div class="flex items-center gap-1.5">
          <Activity size={12} class="text-accent" />
          <span>Uncommitted status</span>
        </div>
        {#if totalAdditions > 0 || totalDeletions > 0 || totalTitle}
          <!-- Amber with a tilde when any row's count was flagged: the total
               is then a lower bound, not a measurement. -->
          <div class="flex items-center gap-1.5 font-mono text-micro" title={totalTitle}>
            <span class="{totalTitle ? 'text-warn' : 'text-ok'} font-semibold">{totalTitle ? "~" : ""}+{totalAdditions}</span>
            <span class="{totalTitle ? 'text-warn' : 'text-danger'} font-semibold">-{totalDeletions}</span>
          </div>
        {/if}
      </div>

      <div class="grid grid-cols-2 gap-2">
        <div class="p-2.5 rounded-xl border border-edgeSoft bg-surface/60 shadow-xs flex flex-col">
          <span class="text-micro text-textMuted">Staged</span>
          <span class="text-base font-semibold text-ok tabular-nums">{stagedFiles.length}</span>
        </div>
        <div class="p-2.5 rounded-xl border border-edgeSoft bg-surface/60 shadow-xs flex flex-col">
          <span class="text-micro text-textMuted">Modified</span>
          <span class="text-base font-semibold text-warn tabular-nums">{unstagedFiles.length}</span>
        </div>
        <div class="p-2.5 rounded-xl border border-edgeSoft bg-surface/60 shadow-xs flex flex-col">
          <span class="text-micro text-textMuted">Untracked</span>
          <span class="text-base font-semibold text-info tabular-nums">{untrackedFiles.length}</span>
        </div>
        <div class="p-2.5 rounded-xl border border-edgeSoft bg-surface/60 shadow-xs flex flex-col">
          <span class="text-micro text-textMuted">Conflicted</span>
          <span class="text-base font-semibold {conflictedFiles.length > 0 ? 'text-danger' : 'text-textMuted'} tabular-nums">{conflictedFiles.length}</span>
        </div>
      </div>

      {#if statuses.length > 0}
        <div class="flex items-center gap-2 mt-2.5">
          {#if unstagedFiles.length > 0 || untrackedFiles.length > 0}
            <button
              type="button"
              onclick={stageAll}
              class="gp-btn flex-1 justify-center text-ok" data-size="sm"
            >
              <Check size={11} />
              <span>Stage all</span>
            </button>
          {/if}
          {#if stagedFiles.length > 0}
            <button
              type="button"
              onclick={unstageAll}
              class="gp-btn flex-1 justify-center text-warn" data-size="sm"
            >
              <Undo2 size={11} />
              <span>Unstage all</span>
            </button>
            <button
              type="button"
              onclick={() => void promptQuickCommit()}
              class="gp-btn flex-1 justify-center" data-variant="primary" data-size="sm"
            >
              <GitCommit size={11} />
              <span>Commit</span>
            </button>
          {/if}
        </div>
        {#if discardableFiles.length > 0 || untrackedFiles.length > 0}
          <div class="flex items-center gap-2 mt-1.5">
            {#if discardableFiles.length > 0}
              <button
                type="button"
                onclick={() => discardBatch(false)}
                class="gp-btn flex-1 justify-center text-danger" data-size="sm"
              >
                <Undo2 size={11} />
                <span>Discard all</span>
              </button>
            {/if}
            {#if untrackedFiles.length > 0}
              <button
                type="button"
                onclick={() => discardBatch(true)}
                class="gp-btn flex-1 justify-center text-danger" data-size="sm"
              >
                <Trash2 size={11} />
                <span>Delete new files</span>
              </button>
            {/if}
          </div>
        {/if}
      {/if}
    </div>

    <!-- Live Uncommitted Modifications Stream -->
    {#if agentThreads.length}
      <div class="space-y-1.5" aria-label="Agents editing this repository">
        {#each agentThreads as thread (thread.key)}
          <button
            type="button"
            class="w-full p-2 rounded-xl border border-edgeSoft bg-surface/50 hover:border-border flex items-center gap-2 text-left"
            onclick={() => openThread(thread.key)}
            title="Open this conversation in Mavi"
          >
            <MessagesSquare size={13} class="shrink-0 {thread.waiting ? 'text-warn' : thread.working ? 'text-accent' : 'text-textMuted'}" />
            <span class="min-w-0 flex-1">
              <span class="block text-xs text-textPrimary truncate">{thread.title}</span>
              <span class="block text-micro {thread.waiting ? 'text-warn' : 'text-textMuted'}">
                {thread.waiting ? "Waiting for your answer" : thread.working ? "Editing now" : "Idle"} · {thread.files} {thread.files === 1 ? "file" : "files"} edited
              </span>
            </span>
          </button>
        {/each}
      </div>
    {/if}

    <div>
      <div class="flex items-center justify-between gp-label mb-2">
        <div class="flex items-center gap-1.5">
          <Flame size={12} class="text-warn" />
          <span>Active changes ({statuses.length})</span>
        </div>
      </div>

      {#if statuses.length === 0}
        <div class="p-4 rounded-xl border border-edgeSoft bg-surface/30 text-center text-textMuted text-xs flex flex-col items-center gap-1.5">
          <CheckCircle2 size={16} class="text-ok" />
          <span class="font-medium text-textPrimary">Working tree clean</span>
          <span class="text-micro text-textMuted">No pending or uncommitted modifications</span>
        </div>
      {:else}
        <div class="space-y-1.5 pr-0.5">
          {#each statuses as s}
            {@const churnTitle = understatedChurnTitle(s)}
            {@const isSelected = selectedFile === s.path}
            {@const kind = classifyFileChange(s)}
            <div
              class="p-2 rounded-xl border transition-colors flex items-center justify-between gap-2 {isSelected
                ? 'border-accent bg-accent/10 shadow-xs'
                : 'border-edgeSoft bg-surface/50 hover:border-border'}"
            >
              <button
                type="button"
                onclick={() => onSelectFile?.(s.path)}
                class="flex-1 min-w-0 text-left cursor-pointer"
              >
                <div class="flex items-center gap-1.5 min-w-0">
                  <LanguageLogo filePath={s.path} size={12} class="shrink-0" />
                  <span class="px-1 py-0.2 text-micro font-semibold rounded {statusBadgeClass(kind)}">{statusBadgeLabel(kind)}</span>
                  <span class="min-w-0 text-xs font-medium text-textPrimary truncate">{formatPathParts(s.path).name}</span>
                  {#if agentByPath.get(s.path)}
                    {@const agent = agentByPath.get(s.path)!}
                    <span
                      class="gp-chip shrink-0"
                      data-kind="label"
                      data-tone={agent.working ? "accent" : "neutral"}
                      title="Edited by the Mavi thread “{agent.title}”"
                    >
                      <MessagesSquare size={9} aria-hidden="true" />{agent.working ? "Agent editing" : "Agent"}
                    </span>
                  {/if}
                </div>
                <div class="text-micro text-textMuted font-mono truncate max-w-[180px] pl-4">
                  {s.path}
                </div>
              </button>

              <div class="flex items-center gap-1 shrink-0">
                <!-- Same rule as the file tree: a flagged count shows amber
                     with a tilde, even at 0/0 (an uncounted file). -->
                {#if s.additions > 0 || s.deletions > 0 || churnTitle}
                  <span class="text-micro font-mono {churnTitle ? 'text-warn' : 'text-ok'}" title={churnTitle}>{churnTitle ? "~" : ""}+{s.additions}</span>
                  <span class="text-micro font-mono {churnTitle ? 'text-warn' : 'text-danger'}">-{s.deletions}</span>
                {/if}

                {#if s.is_staged}
                  <button
                    type="button"
                    onclick={() => unstageFile(s.path)}
                    title="Unstage"
                    aria-label="Unstage"
                    class="gp-icon-btn hover:text-warn"
                    data-size="sm"
                  >
                    <Undo2 size={12} />
                  </button>
                {:else}
                  <button
                    type="button"
                    onclick={() => stageFile(s.path)}
                    title="Stage"
                    aria-label="Stage"
                    class="gp-icon-btn hover:text-ok"
                    data-size="sm"
                  >
                    <Check size={12} />
                  </button>
                  <button
                    type="button"
                    onclick={() => discardFile(s.path)}
                    title="Discard changes"
                    aria-label="Discard changes"
                    class="gp-icon-btn hover:text-danger"
                    data-size="sm"
                  >
                    <Undo2 size={12} />
                  </button>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </div>

    <!-- Active File Inspector -->
    {#if selectedFile}
      <div class="pt-3">
        <div class="flex items-center justify-between gp-label mb-2">
          <div class="flex items-center gap-1.5">
            <FileText size={12} class="text-accent" />
            <span>File inspector</span>
          </div>
          {#if detectedLang}
            <span
              class="px-1.5 py-0.5 text-micro font-mono font-semibold rounded flex items-center gap-1"
              style="background-color: {detectedLang.color_hex}25; color: {detectedLang.color_hex};"
            >
              <LanguageLogo language={detectedLang.name} size={11} class="shrink-0" />
              <span>{detectedLang.name}</span>
            </span>
          {/if}
        </div>

        <div class="p-3 rounded-xl border border-edgeSoft bg-surface/50 space-y-2.5">
          <div class="flex items-center justify-between">
            <span class="text-micro text-textMuted font-mono truncate max-w-[200px]" title={selectedFile}>{selectedFile}</span>
            {#if activeFileStatus}
              {@const kind = classifyFileChange(activeFileStatus)}
              <span class="px-1.5 py-0.5 text-micro font-semibold rounded {kind === 'conflict'
                ? 'bg-danger/15 text-danger'
                : kind === 'staged'
                  ? 'bg-ok/15 text-ok'
                  : kind === 'untracked'
                    ? 'bg-info/15 text-info'
                    : 'bg-warn/15 text-warn'}">
                {kind === "conflict" ? "Conflict" : kind === "staged" ? "Staged" : kind === "untracked" ? "Untracked" : "Modified"}
              </span>
            {:else}
              <span class="px-1.5 py-0.5 text-micro font-semibold rounded bg-ok/15 text-ok">
                Clean (HEAD)
              </span>
            {/if}
          </div>

          <div class="flex items-center gap-2 pt-2">
            <button
              type="button"
              onclick={() => { repoStore.selectFilePath(selectedFile); repoStore.setActiveTab('history', 'diff'); }}
              class="gp-btn flex-1 justify-center" data-size="sm"
            >
              <Layers size={11} class="text-info" />
              <span>Diff</span>
            </button>
            <button
              type="button"
              onclick={() => { repoStore.selectFilePath(selectedFile); repoStore.setActiveTab('code', 'blame'); }}
              class="gp-btn flex-1 justify-center" data-size="sm"
            >
              <GitCommit size={11} class="text-accent" />
              <span>Blame</span>
            </button>
          </div>
        </div>

        <!-- Recent Commits Touching This File -->
        <div class="mt-3">
          <div class="flex items-center gap-1.5 gp-label mb-2">
            <Clock size={12} />
            <span>Recent file history</span>
          </div>

          {#if isLoadingCommits}
            <div class="p-1">
              <Skeleton variant="text" count={3} />
              <span class="sr-only">Loading file history…</span>
            </div>
          {:else if historyNote}
            <div class="p-3 rounded-xl border border-edgeSoft bg-surface/30 text-center text-warn text-meta" data-file-history-note>
              {historyNote}
            </div>
          {:else if recentCommits.length === 0}
            <div class="p-3 rounded-xl border border-edgeSoft bg-surface/30 text-center text-textMuted text-meta">
              No prior commits recorded for this path
            </div>
          {:else}
            <div class="space-y-1.5">
              {#each recentCommits as c}
                <button
                  type="button"
                  onclick={() => repoStore.inspectCommitInHistory(c.id)}
                  class="w-full text-left p-2 rounded-lg border border-edgeSoft bg-surface/40 hover:bg-surface/70 transition-colors"
                  title="Inspect {c.id.slice(0, 7)} on the graph"
                >
                  <div class="flex items-center justify-between text-micro">
                    <span class="font-mono text-accent font-semibold">{c.id.slice(0, 7)}</span>
                    <span class="text-textMuted font-mono">{formatAge(c.date, nowMs)}</span>
                  </div>
                  <div class="text-xs text-textPrimary font-medium truncate mt-0.5" title={c.message}>
                    {c.message}
                  </div>
                  <div class="text-micro text-textMuted truncate mt-0.5">
                    by {c.author}
                  </div>
                </button>
              {/each}
            </div>
          {/if}
        </div>
      </div>
    {/if}
  </div>
</div>
