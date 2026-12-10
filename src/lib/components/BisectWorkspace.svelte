<script lang="ts">
  /**
   * Dedicated History → Graph → Bisect workspace.
   *
   * Two columns above `CommitDetails`:
   * - Left: range setup, active bisect progress, verdict controls (Good / Bad /
   *   Skip), Undo last step (`BISECT_LOG` atomic replay), End bisect, and the
   *   structured tested-commit timeline. Clicking any commit in the timeline
   *   selects it in `CommitDetails` below via `repoStore.selectHistoryCommit`.
   * - Right: live `git bisect run` stdout/stderr output pane backed by the
   *   capped `bisectStore` buffer so verbose test suites cannot exhaust
   *   renderer memory.
   */
  import { onMount, tick } from "svelte";
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import {
    CheckCircle2,
    Copy,
    GitCommit,
    Loader2,
    Play,
    RotateCcw,
    SkipForward,
    Terminal,
    Trash2,
    Undo2,
    XCircle,
  } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { graphStore } from "../stores/graphStore";
  import { toastStore } from "../stores/toastStore";
  import { copyText } from "../desktop/clipboard";
  import { isTauri } from "../platform";
  import { shortHash } from "../format";
  import { progressLabel, type BisectLogAction } from "../repos/operation";
  import {
    bisectMark,
    bisectReplay,
    bisectReset,
    bisectRun,
    bisectStart,
    bisectStore,
    MAX_RUNNER_LOG_LINES_PER_STEP,
    type BisectRunOutputEvent,
    type BisectVerdict,
  } from "../bisect/bisectStore";

  const repoPath = $derived($currentRepoPath);
  const operationStore = repoStore.operation;
  const operation = $derived($operationStore.operation);
  const isBisecting = $derived(operation?.kind === "Bisect");
  const bisect = $derived(isBisecting ? operation?.bisect ?? null : null);
  const stepLabel = $derived(operation && isBisecting ? progressLabel(operation) : null);
  const selectedCommitId = $derived($graphStore.selectedCommit?.id ?? null);

  let busy = $state<string | null>(null);
  let logEl = $state<HTMLDivElement | undefined>();

  $effect(() => {
    bisectStore.bindRepo(repoPath);
  });

  const draft = $derived($bisectStore.draft);
  const runner = $derived($bisectStore.runner);
  const entries = $derived(bisect?.log_entries ?? []);

  onMount(() => {
    if (!isTauri()) return;
    let unlisten: UnlistenFn | null = null;
    let disposed = false;
    void listen<BisectRunOutputEvent>("bisect-run-output", (event) => {
      bisectStore.appendRunOutput(event.payload);
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  });

  $effect(() => {
    const lineCount = runner.lines.length;
    if (lineCount > 0 && logEl) {
      void tick().then(() => {
        if (logEl) {
          logEl.scrollTop = logEl.scrollHeight;
        }
      });
    }
  });

  function selectCommit(oid: string | null, label: string) {
    if (!oid) return;
    repoStore.selectHistoryCommit(oid, { summary: label, pin: true });
  }

  function actionBadgeClass(action: BisectLogAction): string {
    switch (action) {
      case "good":
        return "border-ok/35 bg-ok/10 text-ok";
      case "bad":
        return "border-danger/35 bg-danger/10 text-danger";
      case "skip":
        return "border-warn/35 bg-warn/10 text-warn";
      case "start":
        return "border-accent/35 bg-accent/10 text-accent";
    }
  }

  async function handleStart() {
    if (!repoPath || busy || runner.running) return;
    busy = "start";
    try {
      const goods = draft.goodRef
        .split(",")
        .map((r) => r.trim())
        .filter(Boolean);
      const outcome = await bisectStart(repoPath, draft.badRef, goods);
      if (!outcome.ok) {
        toastStore.error(outcome.error ?? "Could not start bisect.");
      }
    } finally {
      busy = null;
    }
  }

  async function handleRun() {
    if (!repoPath || busy || runner.running) return;
    const command = draft.testCommand.trim();
    if (!command) {
      toastStore.error("Enter a test command to run for git bisect run.");
      return;
    }
    busy = "run";
    try {
      if (!isBisecting) {
        const goods = draft.goodRef
          .split(",")
          .map((r) => r.trim())
          .filter(Boolean);
        const started = await bisectStart(repoPath, draft.badRef, goods);
        if (!started.ok) {
          toastStore.error(started.error ?? "Could not start bisect.");
          return;
        }
      }
      const res = await bisectRun(repoPath, command);
      if (!res.ok) {
        toastStore.error(res.error ?? "git bisect run failed.");
      }
    } finally {
      busy = null;
    }
  }

  async function handleMark(verdict: BisectVerdict) {
    if (!repoPath || busy || runner.running) return;
    busy = verdict;
    try {
      const res = await bisectMark(repoPath, verdict);
      if (!res.ok) {
        toastStore.error(res.error ?? `Could not mark commit ${verdict}.`);
      }
    } finally {
      busy = null;
    }
  }

  async function handleUndo() {
    if (!repoPath || busy || runner.running) return;
    busy = "undo";
    try {
      const res = await bisectReplay(repoPath, { undoLast: true });
      if (!res.ok) {
        toastStore.error(res.error ?? "Could not undo the last bisect step.");
      }
    } finally {
      busy = null;
    }
  }

  async function handleReset() {
    if (!repoPath || busy || runner.running) return;
    busy = "reset";
    try {
      const res = await bisectReset(repoPath);
      if (!res.ok) {
        toastStore.error(res.error ?? "Could not end bisect.");
      }
    } finally {
      busy = null;
    }
  }

  async function handleCopyLog() {
    if (runner.lines.length === 0) return;
    const text = runner.lines.map((entry) => entry.line).join("\n");
    if (await copyText(text)) {
      toastStore.info("Copied bisect runner log", undefined, 2000);
    } else {
      toastStore.error("Could not copy runner log.");
    }
  }
</script>

<div
  class="flex flex-1 min-h-0 flex-col gap-2 overflow-hidden px-3 py-2 font-sans"
  aria-label="Bisect workspace"
  data-testid="bisect-workspace"
>
  {#if !repoPath}
    <div class="flex flex-1 items-center justify-center rounded-lg border border-border/65 bg-background/60 p-6 text-xs text-textMuted">
      Open a repository to start a bisect session.
    </div>
  {:else}
    <!-- Two-column workspace: left controls & tested-commit timeline, right live runner log -->
    <div class="grid flex-1 min-h-0 grid-cols-1 gap-3 lg:grid-cols-[minmax(320px,1.05fr)_minmax(280px,1fr)]">
      <!-- Left Column: Setup, Verdict Controls, and Timeline -->
      <section
        class="flex min-h-0 flex-col gap-2 rounded-lg border border-border/65 bg-background/60 p-3 overflow-hidden"
        aria-label="Bisect session and timeline"
      >
        <!-- Session Status Header -->
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex flex-wrap items-center gap-2">
            <span class="text-xs font-semibold text-textPrimary">Git Bisect</span>
            {#if isBisecting}
              <span class="inline-flex items-center rounded border border-accent/35 bg-accent/10 px-1.5 py-0.5 font-mono text-micro text-accent">
                {#if bisect?.first_bad_oid}
                  First bad found
                {:else if stepLabel}
                  {stepLabel}
                {:else}
                  Active
                {/if}
              </span>
              {#if operation?.incoming_ref}
                <span class="font-mono text-micro text-textMuted" title="Bisect range (good..bad)">
                  {operation.incoming_ref}
                </span>
              {/if}
              {#if bisect?.remaining_commits != null && !bisect.first_bad_oid}
                <span class="font-mono text-micro tabular-nums text-textMuted">
                  {bisect.remaining_commits} left
                </span>
              {/if}
            {:else}
              <span class="text-micro text-textMuted">Configure bad and good refs to start</span>
            {/if}
          </div>

          {#if isBisecting}
            <div class="flex items-center gap-1.5">
              <button
                type="button"
                class="gp-btn"
                disabled={Boolean(busy) || runner.running || !bisect?.can_undo}
                onclick={handleUndo}
                title="Replay BISECT_LOG up to the previous verdict"
              >
                <Undo2 size={12} />
                <span>Undo last step</span>
              </button>
              <button
                type="button"
                class="gp-btn text-danger"
                disabled={Boolean(busy) || runner.running}
                onclick={handleReset}
                title="End bisect and return to the original checkout"
              >
                <RotateCcw size={12} />
                <span>End bisect</span>
              </button>
            </div>
          {/if}
        </div>

        {#if runner.error}
          <p class="gp-notice mx-0 my-0" data-tone="danger" role="alert">
            {runner.error}
          </p>
        {/if}

        {#if bisect?.first_bad_oid}
          <div class="flex flex-wrap items-center justify-between gap-2 rounded-md border border-danger/35 bg-danger/10 px-2.5 py-2">
            <div class="flex items-center gap-2 text-xs text-textPrimary">
              <XCircle size={14} class="shrink-0 text-danger" />
              <span>First bad commit:</span>
              <button
                type="button"
                class="font-mono text-xs text-danger underline"
                onclick={() => selectCommit(bisect.first_bad_oid, "First bad commit")}
              >
                {shortHash(bisect.first_bad_oid)}
              </button>
            </div>
            <button
              type="button"
              class="gp-btn"
              onclick={() => selectCommit(bisect.first_bad_oid, "First bad commit")}
            >
              Inspect diff
            </button>
          </div>
        {/if}

        <!-- Active Commit & Verdict Controls -->
        {#if isBisecting}
          <div class="flex flex-col gap-2 rounded-md border border-border/65 bg-surface/60 p-2.5">
            <div class="flex items-center justify-between gap-2">
              <div class="flex min-w-0 items-center gap-1.5">
                <GitCommit size={13} class="shrink-0 text-accent" />
                <span class="gp-label shrink-0">Testing</span>
                {#if bisect?.current_oid}
                  <button
                    type="button"
                    class="truncate font-mono text-xs text-textPrimary hover:text-accent"
                    onclick={() => selectCommit(bisect.current_oid, "Current bisect commit")}
                    title="Inspect current bisect commit in CommitDetails"
                  >
                    {shortHash(bisect.current_oid)}
                  </button>
                {/if}
                {#if bisect?.current_subject}
                  <span class="truncate text-xs text-textSecondary">
                    {bisect.current_subject}
                  </span>
                {/if}
              </div>
            </div>

            <div class="flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                class="gp-btn text-ok"
                disabled={Boolean(busy) || runner.running}
                onclick={() => void handleMark("good")}
              >
                <CheckCircle2 size={12} />
                <span>Good</span>
              </button>
              <button
                type="button"
                class="gp-btn text-danger"
                disabled={Boolean(busy) || runner.running}
                onclick={() => void handleMark("bad")}
              >
                <XCircle size={12} />
                <span>Bad</span>
              </button>
              <button
                type="button"
                class="gp-btn text-warn"
                disabled={Boolean(busy) || runner.running}
                onclick={() => void handleMark("skip")}
              >
                <SkipForward size={12} />
                <span>Skip</span>
              </button>
            </div>

            <!-- Inline automated run trigger while bisect is active -->
            <div class="flex items-center gap-1.5">
              <input
                type="text"
                class="gp-field flex-1 font-mono text-xs"
                placeholder="Test command for git bisect run (e.g. npm test)…"
                value={draft.testCommand}
                oninput={(e) => bisectStore.setDraft({ testCommand: (e.currentTarget as HTMLInputElement).value })}
                disabled={Boolean(busy) || runner.running}
                aria-label="Automated bisect test command"
              />
              <button
                type="button"
                class="gp-btn gp-btn-primary shrink-0"
                disabled={Boolean(busy) || runner.running || !draft.testCommand.trim()}
                onclick={handleRun}
              >
                {#if runner.running}
                  <Loader2 size={12} class="animate-spin" />
                  <span>Running…</span>
                {:else}
                  <Play size={12} />
                  <span>Run bisect</span>
                {/if}
              </button>
            </div>
          </div>
        {:else}
          <!-- Range Setup Form -->
          <div class="flex flex-col gap-2 rounded-md border border-border/65 bg-surface/60 p-2.5">
            <div class="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <label class="flex flex-col gap-1">
                <span class="gp-label">Bad ref</span>
                <input
                  type="text"
                  class="gp-field font-mono text-xs"
                  placeholder="HEAD or commit SHA"
                  value={draft.badRef}
                  oninput={(e) => bisectStore.setDraft({ badRef: (e.currentTarget as HTMLInputElement).value })}
                  disabled={Boolean(busy) || runner.running}
                />
              </label>
              <label class="flex flex-col gap-1">
                <span class="gp-label">Good ref</span>
                <input
                  type="text"
                  class="gp-field font-mono text-xs"
                  placeholder="Known-good commit, tag, or branch"
                  value={draft.goodRef}
                  oninput={(e) => bisectStore.setDraft({ goodRef: (e.currentTarget as HTMLInputElement).value })}
                  disabled={Boolean(busy) || runner.running}
                />
              </label>
            </div>

            <label class="flex flex-col gap-1">
              <span class="gp-label">Test command (optional, for git bisect run)</span>
              <input
                type="text"
                class="gp-field font-mono text-xs"
                placeholder="e.g. bun test src/regression.test.ts"
                value={draft.testCommand}
                oninput={(e) => bisectStore.setDraft({ testCommand: (e.currentTarget as HTMLInputElement).value })}
                disabled={Boolean(busy) || runner.running}
              />
            </label>

            <div class="flex flex-wrap items-center gap-2 pt-0.5">
              <button
                type="button"
                class="gp-btn"
                disabled={Boolean(busy) || runner.running}
                onclick={handleStart}
              >
                {#if busy === "start"}
                  <Loader2 size={12} class="animate-spin" />
                {:else}
                  <GitCommit size={12} />
                {/if}
                <span>Start bisect</span>
              </button>
              <button
                type="button"
                class="gp-btn gp-btn-primary"
                disabled={Boolean(busy) || runner.running || !draft.testCommand.trim()}
                onclick={handleRun}
              >
                {#if runner.running || busy === "run"}
                  <Loader2 size={12} class="animate-spin" />
                  <span>Running…</span>
                {:else}
                  <Play size={12} />
                  <span>Run bisect</span>
                {/if}
              </button>
            </div>
          </div>
        {/if}

        <!-- Tested-Commit Timeline -->
        <div class="flex min-h-0 flex-1 flex-col gap-1.5 overflow-hidden">
          <div class="flex items-center justify-between">
            <span class="gp-label">Tested commit timeline</span>
            <span class="font-mono text-micro tabular-nums text-textMuted">
              {entries.length} {entries.length === 1 ? "entry" : "entries"}
            </span>
          </div>

          <div
            class="flex-1 min-h-0 overflow-auto rounded-md border border-border/65 bg-surface/40 p-1.5"
            role="list"
            aria-label="Bisect verdict timeline"
          >
            {#if entries.length === 0}
              <div class="flex h-full items-center justify-center p-4 text-center text-xs text-textMuted">
                {#if isBisecting}
                  Waiting for the first commit verdict.
                {:else}
                  Start a bisect session or right-click any commit in Graph → Commits and choose “Start bisect here”.
                {/if}
              </div>
            {:else}
              <div class="flex flex-col gap-1">
                {#each entries as entry (entry.index)}
                  {@const isSelected = Boolean(entry.oid && selectedCommitId === entry.oid)}
                  <div role="listitem">
                    <button
                      type="button"
                      class="flex w-full items-center gap-2 rounded px-2 py-1.5 text-left text-xs transition-colors {isSelected
                        ? 'bg-accent/15 text-textPrimary'
                        : 'hover:bg-surfaceHover text-textSecondary'}"
                      disabled={!entry.oid}
                      onclick={() => selectCommit(entry.oid, `Bisect ${entry.action}`)}
                    >
                      <span class="w-5 shrink-0 font-mono text-micro tabular-nums text-textMuted">
                        #{entry.index + 1}
                      </span>
                      <span
                        class="inline-flex w-11 shrink-0 items-center justify-center rounded border px-1 py-0.2 font-mono text-micro {actionBadgeClass(entry.action)}"
                      >
                        {entry.action}
                      </span>
                      {#if entry.oid}
                        <span class="shrink-0 font-mono text-micro text-textPrimary">
                          {shortHash(entry.oid)}
                        </span>
                      {/if}
                      <span class="min-w-0 flex-1 truncate text-xs text-textSecondary">
                        {entry.subject ?? entry.raw}
                      </span>
                    </button>
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        </div>
      </section>

      <!-- Right Column: Live `git bisect run` Output Pane -->
      <section
        class="flex min-h-0 flex-col gap-2 rounded-lg border border-border/65 bg-background/60 p-3 overflow-hidden"
        aria-label="Bisect runner log"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <Terminal size={13} class="text-textMuted" />
            <span class="text-xs font-semibold text-textPrimary">Runner log</span>
            {#if runner.running}
              <span class="inline-flex items-center gap-1 rounded border border-accent/35 bg-accent/10 px-1.5 py-0.2 font-mono text-micro text-accent">
                <Loader2 size={10} class="animate-spin" />
                <span>Live</span>
              </span>
            {:else if runner.lastExitCode !== null}
              <span
                class="inline-flex items-center rounded border px-1.5 py-0.2 font-mono text-micro {runner.lastExitCode === 0
                  ? 'border-ok/35 bg-ok/10 text-ok'
                  : 'border-danger/35 bg-danger/10 text-danger'}"
              >
                exit {runner.lastExitCode}
              </span>
            {/if}
            {#if runner.droppedLines > 0}
              <span
                class="rounded border border-warn/35 bg-warn/10 px-1.5 py-0.2 font-mono text-micro text-warn"
                title="Output is capped at {MAX_RUNNER_LOG_LINES_PER_STEP} lines per step to protect renderer memory"
              >
                {runner.droppedLines.toLocaleString()} lines capped
              </span>
            {/if}
          </div>

          <div class="flex items-center gap-1">
            <button
              type="button"
              class="gp-btn"
              disabled={runner.lines.length === 0}
              onclick={handleCopyLog}
              title="Copy runner output"
            >
              <Copy size={11} />
              <span>Copy</span>
            </button>
            <button
              type="button"
              class="gp-btn"
              disabled={runner.lines.length === 0 && !runner.error}
              onclick={() => bisectStore.clearLog()}
              title="Clear runner output"
            >
              <Trash2 size={11} />
              <span>Clear</span>
            </button>
          </div>
        </div>

        <div
          bind:this={logEl}
          class="flex-1 min-h-0 overflow-auto rounded-md border border-border/65 bg-surface p-2 font-mono text-micro leading-relaxed"
          role="log"
          aria-live="polite"
          aria-label="Live git bisect run output"
        >
          {#if runner.lines.length === 0}
            <div class="flex h-full items-center justify-center p-4 text-center font-sans text-xs text-textMuted">
              {#if runner.running}
                Waiting for command output…
              {:else if runner.lastMessage}
                <pre class="whitespace-pre-wrap text-left font-mono text-micro text-textSecondary">{runner.lastMessage}</pre>
              {:else}
                Enter a test command and click Run bisect to stream live stdout and stderr here.
              {/if}
            </div>
          {:else}
            {#each runner.lines as entry (entry.id)}
              <div class="whitespace-pre-wrap break-words {entry.stream === 'stderr' ? 'text-danger' : 'text-textSecondary'}">
                {entry.line}
              </div>
            {/each}
          {/if}
        </div>
      </section>
    </div>
  {/if}
</div>
