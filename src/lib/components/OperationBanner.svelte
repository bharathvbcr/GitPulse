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
  import { AlertTriangle, ChevronDown, ChevronRight, GitMerge, HelpCircle, Info, Loader2 } from "@lucide/svelte";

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
    /** Injected in tests; defaults to the real store action. */
    run = (action: OperationAction) => repoStore.operationAction(action),
    /** Injected in tests; defaults to running `git bisect <verdict>` via `cmd_terminal_run`. */
    runBisect = defaultRunBisect,
  }: {
    operationState: OperationState;
    run?: (action: OperationAction) => Promise<{ ok: boolean; error?: string }>;
    runBisect?: (verdict: BisectVerdict) => Promise<{ ok: boolean; output?: string; error?: string }>;
  } = $props();

  let busy = $state<OperationAction | null>(null);
  let bisectBusy = $state<BisectVerdict | null>(null);
  let bisectMessage = $state<string | null>(null);
  let armed = $state<OperationAction | null>(null);
  let failure = $state<string | null>(null);
  let stepsExpanded = $state(true);

  const operation = $derived(operationState.operation);
  const actions = $derived(operation ? orderedActions(operation) : []);
  const remainingSteps = $derived(operation?.remaining_steps ?? []);
  const remainingRangeLabel = $derived(
    remainingSteps.length > 0
      ? remainingSteps.length === 1
        ? `${remainingSteps[0].step_number}`
        : `${remainingSteps[0].step_number}–${remainingSteps[remainingSteps.length - 1].step_number}`
      : null,
  );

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
    class="gp-notice px-3.5 py-2.5"
    data-tone="unknown"
    role="status"
  >
    <HelpCircle size={15} class="mt-0.5 shrink-0 text-unknown" />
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
  </div>
{:else if operation}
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
        <div class="mt-0.5 flex flex-wrap items-center justify-between gap-2">
          <p class="text-meta leading-relaxed text-textMuted">
            {nextStep(operation)}
          </p>
          {#if operation.waylode_managed}
            <div
              class="inline-flex items-center gap-1.5 rounded-lg border border-edge bg-warn/10 px-2 py-0.5 text-micro text-warn"
              data-testid="waylode-rebase-notice"
            >
              <Info size={12} class="shrink-0" />
              <span>Waylode-managed rebase — continue or abort from this banner rather than an external terminal.</span>
            </div>
          {/if}
        </div>

        {#if operation.incoming_ref}
          <p class="mt-1 truncate text-meta text-textMuted">
            Applying <span class="font-mono text-textPrimary">{operation.incoming_ref}</span>
          </p>
        {/if}

        {#if operation.waylode_managed && (remainingSteps.length > 0 || operation.last_output)}
          <div class="mt-2.5 grid grid-cols-1 gap-2 lg:grid-cols-2">
            {#if remainingSteps.length > 0}
              <div class="overflow-hidden rounded-lg border border-edge bg-background/60">
                <button
                  type="button"
                  onclick={() => (stepsExpanded = !stepsExpanded)}
                  aria-expanded={stepsExpanded}
                  data-testid="toggle-remaining-steps"
                  class="flex w-full items-center justify-between px-2.5 py-1.5 text-meta text-textMuted hover:bg-surfaceHover hover:text-textPrimary"
                >
                  <span class="flex items-center gap-1.5 font-medium">
                    {#if stepsExpanded}
                      <ChevronDown size={13} />
                    {:else}
                      <ChevronRight size={13} />
                    {/if}
                    <span>Remaining queued steps ({remainingSteps.length})</span>
                  </span>
                  {#if remainingRangeLabel}
                    <span class="font-mono text-micro text-textMuted">{remainingRangeLabel}</span>
                  {/if}
                </button>
                {#if stepsExpanded}
                  <div class="flex flex-col gap-1 bg-background/90 px-2.5 py-1.5" data-testid="remaining-steps-list">
                    {#each remainingSteps as step (step.step_number)}
                      <div class="flex items-center gap-2 font-mono text-micro">
                        <span class="w-12 shrink-0 text-textMuted">step {step.step_number}</span>
                        <span class={step.action_label === "exec" ? "text-warn" : step.action_label === "pick" ? "text-accent" : "text-textPrimary"}>
                          {step.action_label}
                        </span>
                        {#if step.detail}
                          <span class="min-w-0 truncate text-textMuted">{step.detail}</span>
                        {/if}
                      </div>
                    {/each}
                  </div>
                {/if}
              </div>
            {/if}

            {#if operation.last_output}
              <div class="flex flex-col justify-between rounded-lg border border-edge bg-background/90 p-2.5" data-testid="rebase-last-output">
                <div class="mb-1 flex items-center justify-between text-micro text-textMuted">
                  <span>{operation.pause_reason === "ExecFailed" ? "Last exec output" : "Last git output"}</span>
                  {#if operation.last_exit_code !== undefined && operation.last_exit_code !== null}
                    <span class="font-mono text-danger">exit {operation.last_exit_code}</span>
                  {/if}
                </div>
                <pre class="max-h-28 overflow-auto rounded border border-edge bg-danger/10 px-2 py-1.5 font-mono text-micro text-danger whitespace-pre-wrap break-words">{operation.last_output}</pre>
              </div>
            {/if}
          </div>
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
