<script module lang="ts">
  import type { BisectVerdict } from "../repos/operation";
  export type { BisectVerdict };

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
  import { keyedList } from "../ui/eachKeys";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import {
    actionConsequence,
    actionLabel,
    headline,
    isDestructive,
    nextStep,
    orderedActions,
    type BisectStatus,
    type OperationAction,
    type OperationState,
  } from "../repos/operation";
  import {
    AlertTriangle,
    CheckCircle2,
    ChevronDown,
    GitMerge,
    HelpCircle,
    Loader2,
  } from "@lucide/svelte";

  // Named `operationState`, not `state`: a prop called `state` shadows the
  // `$state` rune inside the same module and silently turns every reactive
  // declaration below into a store subscription.
  let {
    operationState,
    /** Optional initial/controlled bisect status (used in tests and SSR). */
    bisectStatus: initialBisectStatus = null,
    /** Injected in tests; defaults to the real store action. */
    run = (action: OperationAction) => repoStore.operationAction(action),
    /** Injected in tests; defaults to native `cmd_bisect_step`. */
    runBisect = (verdict: BisectVerdict) => repoStore.bisectStep(verdict),
    /** Injected in tests; defaults to native `cmd_bisect_status`. */
    loadBisectStatus = () => repoStore.bisectStatus(),
    /** Injected in tests; defaults to native `cmd_bisect_reset`. */
    resetBisect = () => repoStore.bisectReset(),
  }: {
    operationState: OperationState;
    bisectStatus?: BisectStatus | null;
    run?: (action: OperationAction) => Promise<{ ok: boolean; error?: string }>;
    runBisect?: (
      verdict: BisectVerdict,
    ) => Promise<{ ok: boolean; output?: BisectStatus; error?: string }>;
    loadBisectStatus?: () => Promise<BisectStatus | null>;
    resetBisect?: () => Promise<{ ok: boolean; output?: BisectStatus; error?: string }>;
  } = $props();

  let busy = $state<OperationAction | null>(null);
  let bisectBusy = $state<BisectVerdict | null>(null);
  let fetchedBisectStatus = $state<BisectStatus | null>(null);
  let armed = $state<OperationAction | null>(null);
  let failure = $state<string | null>(null);

  const operation = $derived(operationState.operation);
  const actions = $derived(operation ? orderedActions(operation) : []);
  const bisect = $derived(fetchedBisectStatus ?? initialBisectStatus);
  const bisectConcluded = $derived(
    Boolean(bisect?.culprit || bisect?.only_skipped_left || (bisect?.possible_culprits.length ?? 0) > 0),
  );
  const combinedWarnings = $derived([
    ...(operation?.warnings ?? []),
    ...(bisect?.warnings ?? []).filter((w) => !(operation?.warnings ?? []).includes(w)),
  ]);
  const testingSummary = $derived(bisect?.current_commit ?? operation?.incoming_ref ?? null);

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

  /** Monotonic token so stale bisect status fetches never overwrite newer steps. */
  let bisectFetchToken = 0;
  $effect(() => {
    const isBisect = operation?.kind === "Bisect";
    const repo = $currentRepoPath;
    // Track key operation fields so external or store-driven refreshes reload status.
    const _key = `${repo ?? ""}:${operation?.current_step ?? ""}:${operation?.total_steps ?? ""}:${operation?.incoming_ref ?? ""}`;
    void _key;
    if (!isBisect) {
      fetchedBisectStatus = null;
      return;
    }
    const mine = ++bisectFetchToken;
    void loadBisectStatus()
      .then((status) => {
        if (mine === bisectFetchToken && status) {
          fetchedBisectStatus = status;
        }
      })
      .catch(() => {
        // Non-fatal: the banner still renders RepoOperation headline, progress, and buttons.
      });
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
      const outcome =
        operation?.kind === "Bisect" && action === "abort"
          ? await resetBisect()
          : await run(action);
      if (!outcome.ok) {
        const copy = describeFailure({ verb: "finish", object: "the operation" }, outcome.error);
        failure = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
        toastStore.error(failure);
      } else if (operation?.kind === "Bisect" && action === "abort") {
        fetchedBisectStatus = null;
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
    try {
      const outcome = await runBisect(verdict);
      if (!outcome.ok) {
        const copy = describeFailure({ verb: "step", object: `bisect (${verdict})` }, outcome.error);
        failure = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
        toastStore.error(failure);
      } else if (outcome.output) {
        fetchedBisectStatus = outcome.output;
        if (outcome.output.culprit) {
          toastStore.info(
            `First bad commit found: ${outcome.output.culprit.oid.slice(0, 7)} ${outcome.output.culprit.subject}`,
          );
        } else if (outcome.output.only_skipped_left) {
          toastStore.info("Only skipped commits remain to test.");
        } else if (outcome.output.current_commit) {
          toastStore.info(`Testing ${outcome.output.current_commit}`);
        }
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
        <p class="mt-0.5 text-meta leading-relaxed text-textMuted">
          {nextStep(operation)}
        </p>

        {#if operation.kind === "Bisect"}
          {#if testingSummary && !bisect?.culprit}
            <p class="mt-1 truncate text-meta text-textMuted" data-testid="bisect-current-commit">
              Testing <span class="font-mono text-textPrimary">{testingSummary}</span>
              {#if bisect && bisect.remaining_commits !== null && !bisectConcluded}
                <span class="ml-1.5 text-micro text-textMuted">
                  · {bisect.remaining_commits} {bisect.remaining_commits === 1 ? "revision" : "revisions"} left after this{#if bisect.estimated_steps_remaining !== null} (~{bisect.estimated_steps_remaining} {bisect.estimated_steps_remaining === 1 ? "step" : "steps"}){/if}
                </span>
              {/if}
            </p>
          {/if}

          {#if bisect?.culprit}
            <div
              class="mt-2 flex items-start gap-2 rounded-lg border border-danger/35 bg-danger/8 px-2.5 py-2"
              data-testid="bisect-culprit"
            >
              <CheckCircle2 size={14} class="mt-0.5 shrink-0 text-danger" />
              <div class="min-w-0 flex-1">
                <p class="text-meta font-semibold text-textPrimary">
                  First bad commit found
                </p>
                <p class="mt-0.5 truncate font-mono text-meta text-textPrimary">
                  {bisect.culprit.oid.slice(0, 8)}
                  <span class="font-sans text-textSecondary">{bisect.culprit.subject}</span>
                </p>
                <p class="mt-0.5 text-micro text-textMuted">
                  Choose End bisect to return to {bisect.start_ref ?? "your original commit"}.
                </p>
              </div>
            </div>
          {:else if bisect?.only_skipped_left || (bisect?.possible_culprits.length ?? 0) > 0}
            <div
              class="mt-2 rounded-lg border border-warn/35 bg-warn/8 px-2.5 py-2"
              data-testid="bisect-possible-culprits"
            >
              <p class="text-meta font-semibold text-textPrimary">
                Only skipped commits left to test
              </p>
              <p class="mt-0.5 text-micro text-textMuted">
                The first bad commit could be any of the following:
              </p>
              {#if bisect && bisect.possible_culprits.length > 0}
                <ul class="mt-1 space-y-0.5">
                  {#each bisect.possible_culprits as candidate (candidate.oid)}
                    <li class="truncate font-mono text-micro text-textPrimary">
                      {candidate.oid.slice(0, 8)}
                      <span class="font-sans text-textSecondary">{candidate.subject}</span>
                    </li>
                  {/each}
                </ul>
              {/if}
            </div>
          {/if}

          {#if bisect && bisect.log.length > 0}
            <details class="mt-2" data-testid="bisect-log">
              <summary class="flex cursor-pointer list-none items-center gap-1 text-micro font-medium text-textMuted hover:text-textPrimary">
                <ChevronDown size={12} />
                <span>Bisect log ({bisect.log.length})</span>
              </summary>
              <ul class="mt-1 max-h-32 space-y-0.5 overflow-auto rounded border border-edge bg-background/70 px-2 py-1.5 font-mono text-micro text-textPrimary">
                {#each keyedList(bisect.log, (entry) => `${entry.action}:${entry.oid ?? ""}:${entry.subject ?? ""}`) as { item: entry, key: renderKey } (renderKey)}
                  <li class="flex items-baseline gap-1.5 truncate">
                    <span
                      class="shrink-0 uppercase font-semibold {entry.action === 'good'
                        ? 'text-ok'
                        : entry.action === 'bad'
                          ? 'text-danger'
                          : 'text-textMuted'}"
                    >{entry.action}</span>
                    {#if entry.oid}
                      <span class="shrink-0 text-textMuted">{entry.oid.slice(0, 7)}</span>
                    {/if}
                    {#if entry.subject}
                      <span class="min-w-0 truncate font-sans text-textSecondary">{entry.subject}</span>
                    {/if}
                  </li>
                {/each}
              </ul>
            </details>
          {/if}
        {:else if operation.incoming_ref}
          <p class="mt-1 truncate text-meta text-textMuted">
            Applying <span class="font-mono text-textPrimary">{operation.incoming_ref}</span>
          </p>
        {/if}

        {#if combinedWarnings.length > 0}
          <!--
            A degraded read is shown, not swallowed: the difference between
            "no conflicts" and "the conflict list could not be read" decides
            whether continuing is safe.
          -->
          <ul class="mt-1.5 space-y-0.5">
            {#each keyedList(combinedWarnings, (warning) => warning) as { item: warning, key: renderKey } (renderKey)}
              <li class="flex items-start gap-1.5 text-meta text-warn">
                <AlertTriangle size={11} class="mt-0.5 shrink-0" />
                <span class="min-w-0 wrap-break-word">{warning}</span>
              </li>
            {/each}
          </ul>
        {/if}

        {#if failure}
          <p class="mt-1.5 text-meta leading-relaxed text-danger">{failure}</p>
        {/if}

        <div class="mt-2.5 flex flex-wrap items-center gap-1.5">
          {#if operation.kind === "Bisect"}
            <button
              type="button"
              onclick={() => void markBisect("good")}
              disabled={busy !== null || bisectBusy !== null || bisectConcluded}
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
              disabled={busy !== null || bisectBusy !== null || bisectConcluded}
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
              disabled={busy !== null || bisectBusy !== null || bisectConcluded}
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
