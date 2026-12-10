<script lang="ts">
  import { onDestroy } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import {
    AlertTriangle,
    Check,
    ChevronDown,
    ChevronRight,
    GitCommit,
    Loader2,
    Play,
    SkipForward,
    Square,
    Terminal,
    X,
  } from "@lucide/svelte";
  import { isTauri } from "../platform";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { describeFailure } from "../ui/copy/describeFailure";
  import {
    actionConsequence,
    progressLabel,
    type OperationState,
  } from "../repos/operation";
  import {
    bisectRunPanelRequest,
    formatBisectRemaining,
    type BisectRunProgressEvent,
    type BisectVerdict,
  } from "../repos/bisect";
  import { armedLabel } from "./OperationBanner.svelte";

  const MAX_LOG_CHARS = 32_000;
  const DEFAULT_TIMEOUT_SECS = 120;

  const operationStore = repoStore.operation;

  let {
    operationState = undefined,
  }: {
    /** Optional override for SSR/unit tests; defaults to the live repoStore operation facet. */
    operationState?: OperationState;
  } = $props();

  const resolvedState = $derived(operationState ?? $operationStore);
  const operation = $derived(resolvedState.operation);
  const isBisect = $derived(operation?.kind === "Bisect");
  const bisect = $derived(isBisect ? (operation?.bisect ?? null) : null);

  let busy = $state<BisectVerdict | "reset" | null>(null);
  let endArmed = $state(false);
  let failure = $state<string | null>(null);
  let lastMessage = $state<string | null>(null);

  let runPanelOpen = $state(false);
  let runCommand = $state("");
  let timeoutSecs = $state(DEFAULT_TIMEOUT_SECS);
  let isRunningAutomated = $state(false);
  let runOutput = $state("");
  let runStepLabel = $state<string | null>(null);
  let commandInputEl = $state<HTMLInputElement | undefined>();

  let activeUnlisten: (() => void) | null = null;
  let activeRunId: string | null = null;

  const hasRange = $derived(Boolean(bisect?.bad_ref && bisect.good_refs.length > 0));
  const culpritOid = $derived(bisect?.culprit ?? null);
  const progress = $derived(operation ? progressLabel(operation) : null);
  const remainingText = $derived(formatBisectRemaining(bisect));

  // Disarm End bisect whenever the bisect state changes shape.
  let armedSignature: string | null = null;
  $effect(() => {
    const sig = isBisect
      ? `${bisect?.current_commit ?? ""}:${bisect?.bad_ref ?? ""}:${bisect?.good_refs.length ?? 0}:${bisect?.culprit ?? ""}`
      : "idle";
    if (sig !== armedSignature) {
      armedSignature = sig;
      endArmed = false;
    }
  });

  // Expand and focus the automated runner when requested by the command palette.
  let lastPanelRequest = 0;
  $effect(() => {
    const req = $bisectRunPanelRequest;
    if (req > lastPanelRequest) {
      lastPanelRequest = req;
      runPanelOpen = true;
      setTimeout(() => commandInputEl?.focus(), 0);
    }
  });

  function stopProgressListener() {
    if (activeUnlisten) {
      activeUnlisten();
      activeUnlisten = null;
    }
    activeRunId = null;
  }

  onDestroy(() => {
    stopProgressListener();
  });

  function appendLog(chunk: string) {
    if (!chunk) return;
    const next = runOutput ? `${runOutput}\n${chunk}` : chunk;
    runOutput = next.length > MAX_LOG_CHARS ? next.slice(next.length - MAX_LOG_CHARS) : next;
  }

  function jumpToCommit(oid: string | null | undefined) {
    if (!oid) return;
    repoStore.selectHistoryCommit(oid);
  }

  async function mark(verdict: BisectVerdict) {
    if (busy || isRunningAutomated) return;
    endArmed = false;
    busy = verdict;
    failure = null;
    lastMessage = null;
    try {
      const outcome = await repoStore.bisectMark(verdict);
      if (!outcome.ok) {
        const copy = describeFailure({ verb: "mark", object: `bisect ${verdict}` }, outcome.error);
        failure = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
        toastStore.error(failure);
      } else if (outcome.output) {
        if (outcome.output.culprit_oid) {
          const summary = outcome.output.culprit_summary ?? outcome.output.culprit_oid.slice(0, 7);
          lastMessage = `First bad commit: ${summary}`;
          toastStore.info(lastMessage);
        } else if (outcome.output.output.trim()) {
          lastMessage = outcome.output.output.trim().split(/\r?\n/)[0];
        }
      }
    } finally {
      busy = null;
    }
  }

  async function activateEndBisect() {
    if (busy || isRunningAutomated) return;
    if (!endArmed) {
      endArmed = true;
      return;
    }
    endArmed = false;
    busy = "reset";
    failure = null;
    lastMessage = null;
    try {
      const outcome = await repoStore.bisectReset();
      if (!outcome.ok) {
        const copy = describeFailure({ verb: "end", object: "the bisect" }, outcome.error);
        failure = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
        toastStore.error(failure);
      } else {
        runPanelOpen = false;
        runOutput = "";
        runStepLabel = null;
        toastStore.info("Bisect ended; restored starting commit.");
      }
    } finally {
      busy = null;
    }
  }

  async function startAutomatedRun(e?: Event) {
    e?.preventDefault();
    const cmd = runCommand.trim();
    if (!cmd || busy || isRunningAutomated || !hasRange) return;

    endArmed = false;
    failure = null;
    lastMessage = null;
    runOutput = "";
    runStepLabel = "Starting automated bisect…";
    isRunningAutomated = true;

    const runId = `bisect-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    activeRunId = runId;
    const repoPath = $currentRepoPath;

    if (isTauri()) {
      try {
        const unlisten = await listen<BisectRunProgressEvent>("bisect-run-progress", (event) => {
          const payload = event.payload;
          if (!payload) return;
          if (payload.run_id && payload.run_id !== activeRunId) return;
          if (repoPath && payload.repo_path !== repoPath) return;

          if (payload.status === "running") {
            const target = payload.commit_summary ?? payload.commit_oid?.slice(0, 7) ?? "HEAD";
            runStepLabel = `Step ${payload.step}: testing ${target}`;
          } else if (payload.status === "step") {
            const verdict = payload.verdict ?? "";
            runStepLabel = `Step ${payload.step} marked ${verdict}`;
          } else if (payload.status === "finished") {
            runStepLabel = "Automated bisect finished";
          } else if (payload.status === "cancelled") {
            runStepLabel = "Automated bisect cancelled";
          } else if (payload.status === "failed") {
            runStepLabel = "Automated bisect stopped";
          }

          if (payload.output_chunk) {
            appendLog(payload.output_chunk);
          }
        });
        if (activeRunId === runId) {
          activeUnlisten = unlisten;
        } else {
          unlisten();
        }
      } catch {
        // Non-fatal: the command still returns final output.
      }
    }

    const boundedTimeout = Math.max(1, Math.min(3600, Math.round(Number(timeoutSecs) || DEFAULT_TIMEOUT_SECS)));

    try {
      const outcome = await repoStore.bisectRun(cmd, boundedTimeout, runId);
      if (!outcome.ok) {
        const copy = describeFailure({ verb: "run", object: "automated bisect" }, outcome.error);
        failure = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
        toastStore.error(failure);
      } else if (outcome.output) {
        const res = outcome.output;
        if (res.output && !runOutput) {
          runOutput = res.output;
        }
        if (res.cancelled) {
          lastMessage = "Automated bisect cancelled.";
          toastStore.info(lastMessage);
        } else if (res.timed_out) {
          failure = `A bisect step timed out after ${boundedTimeout}s.`;
          toastStore.error(failure);
        } else if (res.culprit_oid) {
          const summary = res.culprit_summary ?? res.culprit_oid.slice(0, 7);
          lastMessage = `First bad commit: ${summary}`;
          toastStore.info(lastMessage);
        } else if (res.output) {
          lastMessage = res.output.split(/\r?\n/).pop() ?? "Automated bisect finished.";
        }
      }
    } finally {
      stopProgressListener();
      isRunningAutomated = false;
    }
  }

  async function cancelAutomatedRun() {
    if (!isRunningAutomated) return;
    runStepLabel = "Cancelling…";
    await repoStore.bisectRunCancel();
  }
</script>

{#if isBisect && operation}
  <section
    class="shrink-0 border-b border-edge bg-accent/6 px-3 py-2 text-xs"
    aria-label="Git bisect controls"
    data-testid="bisect-bar"
  >
    <div class="flex flex-wrap items-center justify-between gap-2">
      <!-- Left: status, current commit, progress, range bounds -->
      <div class="flex min-w-0 flex-wrap items-center gap-2">
        <span class="inline-flex items-center gap-1.5 font-semibold text-textPrimary">
          <GitCommit size={13} class="shrink-0 text-accent" />
          <span>{culpritOid ? "Bisect culprit found" : "Git bisect"}</span>
        </span>

        {#if progress}
          <span class="gp-chip font-mono" data-tone="accent" data-testid="bisect-progress">
            {progress}
          </span>
        {/if}

        <span class="text-meta text-textMuted" data-testid="bisect-remaining">
          {remainingText}
        </span>

        {#if bisect?.current_commit}
          <button
            type="button"
            onclick={() => jumpToCommit(bisect.current_commit)}
            class="gp-chip font-mono hover:bg-surfaceHover transition-colors"
            data-tone="neutral"
            title="Jump to current bisect HEAD ({bisect.current_commit})"
            data-testid="bisect-current-commit"
          >
            HEAD: {bisect.current_summary ?? bisect.current_commit.slice(0, 7)}
          </button>
        {/if}

        {#if bisect?.bad_ref}
          <button
            type="button"
            onclick={() => jumpToCommit(bisect.bad_ref)}
            class="gp-chip font-mono hover:bg-surfaceHover transition-colors"
            data-tone="danger"
            title="Jump to bad commit ({bisect.bad_ref})"
            data-testid="bisect-range-bad"
          >
            bad {bisect.bad_ref.slice(0, 7)}
          </button>
        {/if}

        {#if bisect && bisect.good_refs.length > 0}
          <button
            type="button"
            onclick={() => jumpToCommit(bisect.good_refs[0])}
            class="gp-chip font-mono hover:bg-surfaceHover transition-colors"
            data-tone="ok"
            title="Jump to good commit ({bisect.good_refs[0]})"
            data-testid="bisect-range-good"
          >
            good {bisect.good_refs[0].slice(0, 7)}{bisect.good_refs.length > 1 ? ` +${bisect.good_refs.length - 1}` : ""}
          </button>
        {/if}
      </div>

      <!-- Right: manual verdict buttons, automated runner toggle, armed End bisect -->
      <div class="flex flex-wrap items-center gap-1.5">
        {#if !culpritOid}
          <button
            type="button"
            onclick={() => void mark("good")}
            disabled={busy !== null || isRunningAutomated}
            title="Mark current commit as good (git bisect good)"
            class="gp-btn"
            data-size="sm"
            data-variant="primary"
            data-testid="bisect-bar-good"
          >
            {#if busy === "good"}
              <Loader2 size={11} class="animate-spin" />
            {:else}
              <Check size={11} />
            {/if}
            <span>Good</span>
          </button>

          <button
            type="button"
            onclick={() => void mark("bad")}
            disabled={busy !== null || isRunningAutomated}
            title="Mark current commit as bad (git bisect bad)"
            class="gp-btn"
            data-size="sm"
            data-variant="danger"
            data-testid="bisect-bar-bad"
          >
            {#if busy === "bad"}
              <Loader2 size={11} class="animate-spin" />
            {:else}
              <X size={11} />
            {/if}
            <span>Bad</span>
          </button>

          <button
            type="button"
            onclick={() => void mark("skip")}
            disabled={busy !== null || isRunningAutomated}
            title="Skip untestable commit (git bisect skip)"
            class="gp-btn"
            data-size="sm"
            data-testid="bisect-bar-skip"
          >
            {#if busy === "skip"}
              <Loader2 size={11} class="animate-spin" />
            {:else}
              <SkipForward size={11} />
            {/if}
            <span>Skip</span>
          </button>

          <button
            type="button"
            onclick={() => (runPanelOpen = !runPanelOpen)}
            aria-expanded={runPanelOpen}
            class="gp-btn"
            data-size="sm"
            data-testid="bisect-bar-run-toggle"
            title="Run an automated test command across the bisect range"
          >
            {#if runPanelOpen}
              <ChevronDown size={11} />
            {:else}
              <ChevronRight size={11} />
            {/if}
            <Terminal size={11} />
            <span>Run test command</span>
          </button>
        {/if}

        <button
          type="button"
          onclick={() => void activateEndBisect()}
          disabled={busy !== null || isRunningAutomated}
          title={actionConsequence("Bisect", "abort")}
          aria-label={armedLabel("End bisect", endArmed)}
          class="gp-btn"
          data-size="sm"
          data-variant={endArmed ? "danger" : undefined}
          data-testid="bisect-bar-end"
        >
          {#if busy === "reset"}
            <Loader2 size={11} class="animate-spin" />
          {/if}
          <span>{armedLabel("End bisect", endArmed)}</span>
        </button>

        {#if endArmed}
          <button
            type="button"
            onclick={() => (endArmed = false)}
            class="gp-btn"
            data-size="sm"
            data-testid="bisect-bar-end-cancel"
          >
            Cancel
          </button>
        {/if}
      </div>
    </div>

    {#if endArmed}
      <p class="mt-1.5 text-meta text-danger" data-testid="bisect-end-warning">
        {actionConsequence("Bisect", "abort")}
      </p>
    {/if}

    {#if culpritOid}
      <div
        class="mt-2 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-danger/35 bg-danger/10 px-2.5 py-1.5"
        data-testid="bisect-culprit-banner"
      >
        <span class="text-meta font-medium text-textPrimary">
          First bad commit: <code class="font-mono">{culpritOid.slice(0, 10)}</code>
        </span>
        <button
          type="button"
          onclick={() => jumpToCommit(culpritOid)}
          class="gp-btn"
          data-size="sm"
        >
          Inspect culprit
        </button>
      </div>
    {/if}

    {#if lastMessage && !culpritOid}
      <p class="mt-1.5 truncate font-mono text-micro text-textMuted" data-testid="bisect-bar-message">
        {lastMessage}
      </p>
    {/if}

    {#if failure}
      <p class="mt-1.5 flex items-center gap-1.5 text-meta text-danger" role="alert" data-testid="bisect-bar-error">
        <AlertTriangle size={12} class="shrink-0" />
        <span>{failure}</span>
      </p>
    {/if}

    {#if runPanelOpen}
      <div
        class="mt-2 rounded-lg border border-edge bg-background/80 p-2.5"
        data-testid="bisect-run-panel"
      >
        <form onsubmit={startAutomatedRun} class="flex flex-wrap items-center gap-2">
          <input
            bind:this={commandInputEl}
            bind:value={runCommand}
            type="text"
            placeholder="Test command (e.g. npm test, cargo test --lib)"
            aria-label="Bisect test command"
            disabled={isRunningAutomated}
            class="gp-input min-w-[220px] flex-1 font-mono text-meta"
            data-testid="bisect-run-command"
          />
          <label class="inline-flex items-center gap-1 text-meta text-textMuted">
            <span>Step timeout (s)</span>
            <input
              bind:value={timeoutSecs}
              type="number"
              min="1"
              max="3600"
              disabled={isRunningAutomated}
              aria-label="Per-step timeout in seconds"
              class="gp-input w-20 font-mono text-meta"
              data-testid="bisect-run-timeout"
            />
          </label>
          {#if isRunningAutomated}
            <button
              type="button"
              onclick={() => void cancelAutomatedRun()}
              class="gp-btn"
              data-size="sm"
              data-variant="danger"
              data-testid="bisect-run-cancel"
            >
              <Square size={11} />
              <span>Cancel run</span>
            </button>
          {:else}
            <button
              type="submit"
              disabled={!runCommand.trim() || !hasRange || busy !== null}
              title={!hasRange ? "Mark both a bad commit and a good commit first" : "Start automated bisect"}
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
              data-testid="bisect-run-start"
            >
              <Play size={11} />
              <span>Run</span>
            </button>
          {/if}
        </form>

        {#if runStepLabel}
          <p class="mt-1.5 flex items-center gap-1.5 text-micro text-textMuted" data-testid="bisect-run-status">
            {#if isRunningAutomated}
              <Loader2 size={11} class="animate-spin text-accent" />
            {/if}
            <span>{runStepLabel}</span>
          </p>
        {/if}

        {#if runOutput}
          <pre
            class="mt-1.5 max-h-32 overflow-auto rounded border border-edge bg-surface px-2 py-1.5 font-mono text-micro text-textPrimary whitespace-pre-wrap"
            data-testid="bisect-run-output"
          >{runOutput}</pre>
        {/if}
      </div>
    {/if}
  </section>
{/if}
