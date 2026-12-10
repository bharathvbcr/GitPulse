<script module lang="ts">
  export type BisectVerdict = "good" | "bad" | "skip";

  /**
   * Two-stage confirm for the actions that throw work away.
   *
   * Abort discards every conflict resolution the user has typed; skip drops a
   * whole commit. Neither is undoable from this surface, and both sit next to
   * the safe "continue" button — a mis-click is a real loss, so the button
   * arms first and commits second. Exported for tests: the arming rule is the
   * safety property, not the markup around it.
   */
  export function armedLabel(label: string, armed: boolean): string {
    return armed ? `Confirm: ${label}` : label;
  }
</script>

<script lang="ts">
  import { get } from "svelte/store";
  import { keyedList } from "../ui/eachKeys";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { invoke } from "../ipc/invoke";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { runPassed, type TerminalRunResult } from "../terminal/runResult";
  import {
    actionConsequence,
    actionLabel,
    headline,
    isDestructive,
    nextStep,
    orderedActions,
    type OperationAction,
    type OperationState,
  } from "../repos/operation";
  import { AlertTriangle, GitMerge, HelpCircle, Loader2 } from "@lucide/svelte";

  async function defaultRunBisect(verdict: BisectVerdict): Promise<{ ok: boolean; output?: string; error?: string }> {
    const repoPath = get(repoStore).currentPath;
    if (!repoPath) return { ok: false, error: "No repository is open." };
    try {
      const res = await invoke<TerminalRunResult>("cmd_terminal_run", {
        repoPath,
        args: ["git", "bisect", verdict],
      });
      if (!runPassed(res)) {
        return { ok: false, error: (res.stderr_tail || res.stdout_tail || `git bisect ${verdict} failed`).trim() };
      }
      await repoStore.refresh(repoPath);
      return { ok: true, output: (res.stdout_tail || res.stderr_tail || "").trim() };
    } catch (err) {
      return { ok: false, error: err instanceof Error ? err.message : String(err) };
    }
  }

  // Named `operationState`, not `state`: a prop called `state` shadows the
  // `$state` rune inside the same module and silently turns every reactive
  // declaration below into a store subscription.
  let {
    operationState,
    compact = false,
    inConflictEditor = false,
    /** Injected in tests; defaults to the real store action. */
    run = (action: OperationAction) => repoStore.operationAction(action),
    /** Injected in tests; defaults to running `git bisect <verdict>` via `cmd_terminal_run`. */
    runBisect = defaultRunBisect,
  }: {
    operationState: OperationState;
    /** Single-row inline status strip for tight toolbars like ConflictEditor. */
    compact?: boolean;
    /** Use local resolution copy instead of pointing back to Work → Overview. */
    inConflictEditor?: boolean;
    run?: (action: OperationAction) => Promise<{ ok: boolean; error?: string }>;
    runBisect?: (verdict: BisectVerdict) => Promise<{ ok: boolean; output?: string; error?: string }>;
  } = $props();

  let busy = $state<OperationAction | null>(null);
  let bisectBusy = $state<BisectVerdict | null>(null);
  let bisectMessage = $state<string | null>(null);
  let armed = $state<OperationAction | null>(null);
  let failure = $state<string | null>(null);

  const operation = $derived(operationState.operation);
  const actions = $derived(operation ? orderedActions(operation) : []);

  // Disarm whenever the underlying operation changes shape: an armed "Abort
  // rebase" that survives into a different operation would fire at something
  // the user never looked at.
  /** Last armed signature. A plain `let`, never $state. */
  let armedFor: string | null = null;
  $effect(() => {
    const signature = operation
      ? `${operation.kind}:${operation.current_step ?? ""}:${operation.conflicted_total}`
      : "idle";
    if (signature !== armedFor) {
      armedFor = signature;
      armed = null;
    }
  });

  async function activate(action: OperationAction) {
    if (busy || bisectBusy) return;
    if (isDestructive(action) && armed !== action) {
      armed = action;
      return;
    }
    armed = null;
    busy = action;
    failure = null;
    try {
      const outcome = await run(action);
      if (!outcome.ok) {
        const copy = describeFailure({ verb: "finish", object: "the operation" }, outcome.error);
        failure = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
        toastStore.error(failure);
      }
    } finally {
      // Always released: a stuck spinner would leave the only escape from a
      // parked repository permanently disabled.
      busy = null;
    }
  }

  async function markBisect(verdict: BisectVerdict) {
    if (busy || bisectBusy) return;
    armed = null;
    bisectBusy = verdict;
    failure = null;
    bisectMessage = null;
    try {
      const outcome = await runBisect(verdict);
      if (!outcome.ok) {
        const copy = describeFailure({ verb: "step", object: `bisect (${verdict})` }, outcome.error);
        failure = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
        toastStore.error(failure);
      } else if (outcome.output) {
        bisectMessage = outcome.output;
        toastStore.info(outcome.output.split(/\r?\n/)[0]);
      }
    } finally {
      bisectBusy = null;
    }
  }
</script>

{#if operationState.probeFailed}
  <!--
    The probe itself failed. Saying nothing here would render exactly like a
    clean repository, so the unknown state is stated outright.
  -->
  <div
    class="gp-notice {compact ? 'flex items-center gap-2 px-3 py-1.5' : 'px-3.5 py-2.5'}"
    data-tone="unknown"
    data-compact={compact ? "true" : undefined}
    role="status"
  >
    <HelpCircle size={compact ? 14 : 15} class="{compact ? '' : 'mt-0.5 '}shrink-0 text-unknown" />
    {#if compact}
      <p class="min-w-0 flex-1 truncate text-meta text-textMuted">
        <strong class="font-semibold text-textPrimary">Repository state unknown.</strong>
        Run <code class="rounded bg-surfaceHover px-1">git status</code> in Terminal before making changes.
      </p>
    {:else}
      <div class="min-w-0">
        <p class="text-xs font-semibold text-textPrimary">
          Repository state unknown
        </p>
        <p class="mt-0.5 text-meta leading-relaxed text-textMuted">
          Waylode couldn't check whether a merge, rebase or cherry-pick is in
          progress here. Run <code class="rounded bg-surfaceHover px-1">git status</code>
          in the Terminal view before making changes.
        </p>
      </div>
    {/if}
  </div>
{:else if operation}
  {@const guidance = nextStep(operation, { inConflictEditor })}
  {#if compact}
    <div
      class="gp-card gp-pop rounded-lg bg-accent/6 px-3 py-1.5"
      data-compact="true"
      role="status"
      aria-live="polite"
    >
      <div class="flex flex-wrap items-center gap-x-2.5 gap-y-1">
        <GitMerge size={14} class="shrink-0 text-accent" />
        <span class="shrink-0 text-xs font-semibold text-textPrimary">
          {headline(operation)}
        </span>
        {#if operation.incoming_ref}
          <span class="max-w-44 truncate text-meta text-textMuted" title="Applying {operation.incoming_ref}">
            · <span class="font-mono text-textPrimary">{operation.incoming_ref}</span>
          </span>
        {/if}
        <span class="min-w-0 flex-1 truncate text-meta text-textMuted" title={guidance}>
          {guidance}
        </span>
        <div class="ml-auto flex shrink-0 flex-wrap items-center gap-1.5">
          {#if operation.kind === "Bisect"}
            <button
              type="button"
              onclick={() => void markBisect("good")}
              disabled={busy !== null || bisectBusy !== null}
              data-testid="bisect-good"
              title="Mark current commit as good (git bisect good)"
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
            >
              {#if bisectBusy === "good"}<Loader2 size={11} class="animate-spin" />{/if}
              <span>Good</span>
            </button>
            <button
              type="button"
              onclick={() => void markBisect("bad")}
              disabled={busy !== null || bisectBusy !== null}
              data-testid="bisect-bad"
              title="Mark current commit as bad (git bisect bad)"
              class="gp-btn"
              data-size="sm"
              data-variant="danger"
            >
              {#if bisectBusy === "bad"}<Loader2 size={11} class="animate-spin" />{/if}
              <span>Bad</span>
            </button>
            <button
              type="button"
              onclick={() => void markBisect("skip")}
              disabled={busy !== null || bisectBusy !== null}
              data-testid="bisect-skip"
              title="Skip untestable commit (git bisect skip)"
              class="gp-btn"
              data-size="sm"
            >
              {#if bisectBusy === "skip"}<Loader2 size={11} class="animate-spin" />{/if}
              <span>Skip</span>
            </button>
          {/if}
          {#each actions as action (action)}
            {@const label = actionLabel(operation.kind, action)}
            {@const isArmed = armed === action}
            <button
              type="button"
              onclick={() => activate(action)}
              disabled={busy !== null || bisectBusy !== null}
              title={actionConsequence(operation.kind, action)}
              aria-label={armedLabel(label, isArmed)}
              class="gp-btn"
              data-size="sm"
              data-variant={action === 'continue' ? 'primary' : isArmed ? 'danger' : undefined}
            >
              {#if busy === action}
                <Loader2 size={11} class="animate-spin" />
              {/if}
              <span>{armedLabel(label, isArmed)}</span>
            </button>
          {/each}

          {#if armed}
            <button
              type="button"
              onclick={() => (armed = null)}
              class="gp-btn"
              data-size="sm"
            >
              Cancel
            </button>
          {/if}
        </div>
      </div>

      {#if operation.warnings && operation.warnings.length > 0}
        <ul class="mt-1 space-y-0.5">
          {#each keyedList(operation.warnings, (warning) => warning) as { item: warning, key: renderKey } (renderKey)}
            <li class="flex items-start gap-1.5 text-meta text-warn">
              <AlertTriangle size={11} class="mt-0.5 shrink-0" />
              <span class="min-w-0 wrap-break-word">{warning}</span>
            </li>
          {/each}
        </ul>
      {/if}

      {#if bisectMessage}
        <pre class="mt-1 max-h-24 overflow-auto rounded border border-edge bg-background/70 px-2 py-1 font-mono text-micro text-textPrimary whitespace-pre-wrap" data-testid="bisect-output">{bisectMessage}</pre>
      {/if}

      {#if failure}
        <p class="mt-1 text-meta leading-relaxed text-danger">{failure}</p>
      {/if}

      {#if armed}
        <p class="mt-1 text-meta leading-relaxed text-danger">
          {actionConsequence(operation.kind, armed)}
        </p>
      {/if}
    </div>
  {:else}
    <div
      class="gp-card gp-pop rounded-xl bg-accent/6 px-3.5 py-3"
      role="status"
      aria-live="polite"
    >
      <div class="flex items-start gap-2.5">
        <GitMerge size={15} class="mt-0.5 shrink-0 text-accent" />
        <div class="min-w-0 flex-1">
          <p class="text-xs font-semibold text-textPrimary">
            {headline(operation)}
          </p>
          <p class="mt-0.5 text-meta leading-relaxed text-textMuted">
            {guidance}
          </p>

          {#if operation.incoming_ref}
            <p class="mt-1 truncate text-meta text-textMuted">
              Applying <span class="font-mono text-textPrimary">{operation.incoming_ref}</span>
            </p>
          {/if}

          {#if operation.warnings && operation.warnings.length > 0}
            <!--
              A degraded read is shown, not swallowed: the difference between
              "no conflicts" and "the conflict list could not be read" decides
              whether continuing is safe.
            -->
            <ul class="mt-1.5 space-y-0.5">
              {#each keyedList(operation.warnings, (warning) => warning) as { item: warning, key: renderKey } (renderKey)}
                <li class="flex items-start gap-1.5 text-meta text-warn">
                  <AlertTriangle size={11} class="mt-0.5 shrink-0" />
                  <span class="min-w-0 wrap-break-word">{warning}</span>
                </li>
              {/each}
            </ul>
          {/if}

          {#if bisectMessage}
            <pre class="mt-1.5 max-h-24 overflow-auto rounded border border-edge bg-background/70 px-2 py-1 font-mono text-micro text-textPrimary whitespace-pre-wrap" data-testid="bisect-output">{bisectMessage}</pre>
          {/if}

          {#if failure}
            <p class="mt-1.5 text-meta leading-relaxed text-danger">{failure}</p>
          {/if}

          <div class="mt-2.5 flex flex-wrap items-center gap-1.5">
            {#if operation.kind === "Bisect"}
              <button
                type="button"
                onclick={() => void markBisect("good")}
                disabled={busy !== null || bisectBusy !== null}
                data-testid="bisect-good"
                title="Mark current commit as good (git bisect good)"
                class="gp-btn"
                data-size="sm"
                data-variant="primary"
              >
                {#if bisectBusy === "good"}<Loader2 size={11} class="animate-spin" />{/if}
                <span>Good</span>
              </button>
              <button
                type="button"
                onclick={() => void markBisect("bad")}
                disabled={busy !== null || bisectBusy !== null}
                data-testid="bisect-bad"
                title="Mark current commit as bad (git bisect bad)"
                class="gp-btn"
                data-size="sm"
                data-variant="danger"
              >
                {#if bisectBusy === "bad"}<Loader2 size={11} class="animate-spin" />{/if}
                <span>Bad</span>
              </button>
              <button
                type="button"
                onclick={() => void markBisect("skip")}
                disabled={busy !== null || bisectBusy !== null}
                data-testid="bisect-skip"
                title="Skip untestable commit (git bisect skip)"
                class="gp-btn"
                data-size="sm"
              >
                {#if bisectBusy === "skip"}<Loader2 size={11} class="animate-spin" />{/if}
                <span>Skip</span>
              </button>
            {/if}
            {#each actions as action (action)}
              {@const label = actionLabel(operation.kind, action)}
              {@const isArmed = armed === action}
              <button
                type="button"
                onclick={() => activate(action)}
                disabled={busy !== null || bisectBusy !== null}
                title={actionConsequence(operation.kind, action)}
                aria-label={armedLabel(label, isArmed)}
                class="gp-btn"
                data-size="sm"
                data-variant={action === 'continue' ? 'primary' : isArmed ? 'danger' : undefined}
              >
                {#if busy === action}
                  <Loader2 size={11} class="animate-spin" />
                {/if}
                <span>{armedLabel(label, isArmed)}</span>
              </button>
            {/each}

            {#if armed}
              <button
                type="button"
                onclick={() => (armed = null)}
                class="gp-btn"
                data-size="sm"
              >
                Cancel
              </button>
            {/if}
          </div>

          {#if armed}
            <p class="mt-1.5 text-meta leading-relaxed text-danger">
              {actionConsequence(operation.kind, armed)}
            </p>
          {/if}
        </div>
      </div>
    </div>
  {/if}
{/if}
