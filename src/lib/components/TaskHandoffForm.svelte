<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The agent-handoff form: which agent, which connection, which checkout,
   * which permission mode — and the launch itself.
   *
   * It exists because there are two places to start a run and they must not be
   * two ideas of what a run is. The board's `TaskHandoffSheet` wraps this in a
   * modal; the editor's `TaskAgentPanel` puts it above the task's run history.
   * Both get the same checkout resolution, the same gate, the same
   * revision re-read, and the same remembered settings, because all of that
   * lives here once.
   *
   * What this component deliberately does *not* own: chrome. No header, no
   * footer, no launch button. The host draws those, calls `launch()`, and
   * reads the gate through `onGate` — so a modal can put the button in a
   * footer and a panel can put it inline without this file knowing.
   */
  import { onDestroy, untrack } from "svelte";
  import { invoke } from "../ipc/invoke";
  import FolderOpen from "@lucide/svelte/icons/folder-open";
  import Checkbox from "./Checkbox.svelte";
  import { getLaunchPreflight } from "../insights/client";
  import type { LaunchPreflightVerdict } from "../insights/preflightTypes";
  import { isCaseInsensitiveFs } from "../repos/paths";
  import { loadTaskScopes, setTaskPlannedSymbols } from "../tasks/scopes";
  import { PERMISSION_LABELS } from "../terminal/agentDefaults";
  import { admitAnyway, HOST_PRESSURE_REFUSAL } from "../stores/hostLoadStore";
  import { startPreparedAttempt } from "../workbench/taskTerminal";
  import { sendTaskToMavi } from "../workbench/maviTaskHandoff";
  import { bounded, WORKTREE_PREPARE_TIMEOUT_MS } from "../workbench/taskActions";
  import {
    PERMISSION_MODES,
    explainError,
    getRepository,
    getTask,
    checkoutIdentity,
    listHoldingRuns,
    newID,
    prepareTaskRun,
    WorkbenchError,
    type Repository,
    type RunPreparation,
    type TaskRun,
  } from "../workbench/client";
  import {
    MAX_CHECKOUT_LENGTH,
    PROVIDER_CHOICES,
    PROVIDER_LABELS,
    checkoutCandidates,
    defaultHandoff,
    checkoutHolder,
    handoffGate,
    holdPendingPreparation,
    launchModelOverride,
    modelOverrideChoices,
    modelOverrideFields,
    NO_MODEL_OVERRIDE,
    normalizeCheckout,
    pendingPreparationFor,
    pendingPreparationsChanged,
    preferredCheckout,
    reconcileHandoff,
    releasePendingPreparation,
    supportsManaged,
    type HandoffGate,
    type HandoffSettings,
    type ModelOverride,
  } from "../workbench/taskHandoff";
  import { EFFORT_LEVELS, MAX_MODEL_ID_LEN } from "../terminal/agentDefaults";
  import type { OpenTabRef } from "../workbench/openMembership";
  import type { AgentProvider, RunKind } from "../workbench/vocabulary";

  let {
    taskId,
    revision,
    repositoryIds,
    primaryRepositoryId,
    repositories,
    openTabs = [],
    settings = $bindable(),
    dirty = false,
    disabled = false,
    onPrepared,
    onLaunched,
    onGate,
    onBusy,
    onPending,
    onPreparing,
  }: {
    taskId: string;
    revision: number;
    repositoryIds: string[];
    primaryRepositoryId: string;
    repositories: Repository[];
    openTabs?: OpenTabRef[];
    settings: HandoffSettings;
    /** Unsaved editor changes; the gate refuses a launch while they exist. */
    dirty?: boolean;
    disabled?: boolean;
    /**
     * A run now exists in the store, prepared but not yet started.
     *
     * Separate from `onLaunched` because the two answer different questions.
     * A managed attempt whose start reply is lost is still a real prepared
     * run with a resume and a cancel control — a host that only learned about
     * runs on success would leave it invisible and unrecoverable.
     */
    onPrepared?: (run: TaskRun) => void;
    onLaunched: (run: TaskRun) => void;
    onGate?: (gate: HandoffGate) => void;
    onBusy?: (busy: boolean) => void;
    /** True while a preparation outcome is unknown and must be retried as-is. */
    onPending?: (pending: boolean) => void;
    /**
     * A preparation is being asked for (its id is the run's id), then null
     * once it is accepted or refused — so a host can show the attempt from
     * the moment Launch is pressed, keyed as the run it becomes.
     */
    onPreparing?: (draft: { id: string; provider: AgentProvider; kind: RunKind; worktree: boolean } | null) => void;
  } = $props();

  /** How long the checkout field must stay unchanged before its Git identity is read. */
  const CHECKOUT_IDENTITY_SETTLE_MS = 250;
  let repositoryId = $state(untrack(() => primaryRepositoryId));
  let checkout = $state("");
  let acknowledged = $state(false);
  let provisionWorktree = $state(false);
  let busy = $state(false);
  let error = $state("");
  /** The last launch was refused by the load governor: offer Retry and Admit anyway. */
  let refusedByPressure = $state(false);
  let note = $state("");
  /** Restored for this task when an earlier form's preparation is still unanswered: closing a sheet must not forget it. */
  let pending = $state<RunPreparation | null>(untrack(() => pendingPreparationFor(taskId)));
  // A restored preparation can be settled by the form that sent it — the one
  // a remount destroyed while the store was answering. Once the hold no longer
  // names it, it is not this form's to retry: the attempt is listed (or was
  // refused) and the checkout's occupancy has changed.
  $effect(() => {
    $pendingPreparationsChanged;
    untrack(() => {
      if (!pending || busy || pendingPreparationFor(pending.task_id)?.id === pending.id) return;
      pending = null;
      void loadHolding(selected);
    });
  });
  /** This launch's model, over the saved default. Not remembered: the next launch starts from the default again. */
  let modelOverride = $state<ModelOverride>({ ...NO_MODEL_OVERRIDE });
  let disposed = false;

  const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };
  const selected = $derived(repositoryIds.includes(repositoryId) ? repositoryId : primaryRepositoryId);
  const candidates = $derived(checkoutCandidates(selected, repositories, openTabs, pathOpts));
  /**
   * Every control is locked while a preparation outcome is unknown.
   *
   * `pending` replays one exact request, so a reader who could edit the
   * provider or the checkout underneath it would press "Retry preparation"
   * believing it retries what the form now shows. It does not, and cannot —
   * changing the request would risk a second run for the same attempt.
   */
  const locked = $derived(busy || disabled || pending !== null);
  let preflightStatus = $state<"idle" | "checking" | "ready" | "error">("idle");
  let preflightVerdict = $state<LaunchPreflightVerdict | null>(null);
  let preflightError = $state("");
  let overrideConflicts = $state(false);
  let preflightTicket = 0;
  let loadedPlannedSymbols = $state<string[]>([]);
  let loadedAppendedSymbols = $state<string[]>([]);
  let symbolScopeInput = $state("");
  let symbolScopeTouched = $state(false);
  let symbolScopeTaskKey = "";
  let checkedSymbols = $state<string[]>([]);

  function parseSymbolList(raw: string): string[] {
    const out: string[] = [];
    for (const part of raw.split(/[\n,]+/)) {
      const trimmed = part.trim();
      if (trimmed && !out.includes(trimmed)) out.push(trimmed);
    }
    return out;
  }

  const conflictingSymbols = $derived.by(() => {
    const out: string[] = [];
    for (const hit of preflightVerdict?.claim_hits ?? []) {
      for (const sym of hit.overlapping_symbols) {
        if (!out.includes(sym)) out.push(sym);
      }
    }
    return out;
  });
  const gate = $derived(handoffGate({
    checkout,
    settings,
    acknowledgedBypass: acknowledged,
    dirty,
    busy: busy || disabled,
    model: modelOverride,
    preflight: { status: preflightStatus, verdict: preflightVerdict, error: preflightError },
    overrideConflicts,
  }));
  const overrideFields = $derived(settings.kind === "managed" ? [] : modelOverrideFields(settings.provider));
  const repositoryName = $derived(repositories.find((repo) => repo.id === selected)?.name ?? selected);
  /**
   * Attempts already holding a checkout in this repository, from any task.
   * Null while unread or after a failed read: then nothing is forced, and a
   * busy checkout is still caught by the store's own refusal below.
   */
  let holding = $state<TaskRun[] | null>(null);
  /** Why the holding list is null, when its read failed. */
  let holdingError = $state<string | null>(null);
  let holdingTicket = 0;
  /**
   * The chosen checkout's Git directory — the key the store refuses a busy
   * checkout by — once the host has said. Null while unknown or after a
   * failed read, when "is it taken" falls back to comparing directories and
   * the store's own refusal remains the backstop. Launch never waits on it.
   */
  let targetGitDir = $state<string | null>(null);
  let identityTicket = 0;
  $effect(() => {
    const path = normalizeCheckout(checkout);
    const ticket = ++identityTicket;
    targetGitDir = null;
    if (!path) return;
    // Settled typing only: each read runs Git in the checkout.
    const timer = setTimeout(() => {
      bounded(checkoutIdentity(path)).then(
        (identity) => { if (!disposed && ticket === identityTicket) targetGitDir = identity.git_dir; },
        () => { if (!disposed && ticket === identityTicket) targetGitDir = null; },
      );
    }, CHECKOUT_IDENTITY_SETTLE_MS);
    return () => clearTimeout(timer);
  });
  const holder = $derived(checkoutHolder(holding, holdingError, { path: checkout, git_dir: targetGitDir }, pathOpts));
  const occupant = $derived(holder.kind === "held" ? holder.run : null);
  /**
   * A checkout that already has an agent can only take this one in a
   * worktree, and so can one whose holders could not be read: unknown is
   * treated as held, never as free.
   */
  const useWorktree = $derived(provisionWorktree || holder.kind !== "free");

  $effect(() => {
    const path = normalizeCheckout(checkout);
    const currentTaskId = taskId;
    const isolate = useWorktree;
    const isTouched = symbolScopeTouched;
    const editedSymbols = isTouched ? symbolScopeInput : "";
    const ticket = ++preflightTicket;
    const key = `${path}::${currentTaskId}`;
    if (key !== symbolScopeTaskKey) {
      symbolScopeTaskKey = key;
      untrack(() => {
        symbolScopeTouched = false;
        loadedPlannedSymbols = [];
        loadedAppendedSymbols = [];
        symbolScopeInput = "";
      });
    }
    overrideConflicts = false;
    preflightError = "";
    if (!path) {
      preflightStatus = "idle";
      preflightVerdict = null;
      checkedSymbols = [];
      return;
    }
    preflightStatus = "checking";
    const timer = setTimeout(() => {
      void (async () => {
        try {
          let candidateFiles: string[] = [];
          let scopeSymbols: string[] = [];
          try {
            const scopes = await loadTaskScopes(invoke, path, [currentTaskId]);
            const found = scopes[currentTaskId];
            if (found) {
              candidateFiles = [...found.planned_files, ...found.agent_appended_files];
              const planned = found.planned_symbols ?? [];
              const appended = found.agent_appended_symbols ?? [];
              scopeSymbols = [...new Set([...planned, ...appended])];
              if (!disposed && ticket === preflightTicket) {
                loadedPlannedSymbols = planned;
                loadedAppendedSymbols = appended;
                // Not a dependency: this runs after an await, and the effect
                // reads symbolScopeInput only once the user has edited it.
                untrack(() => {
                  if (!isTouched && !symbolScopeTouched) {
                    symbolScopeInput = scopeSymbols.join(", ");
                  }
                });
              }
            }
          } catch {
            // Task scope metadata is optional; preflight still checks checkout and branch state.
          }
          const candidateSymbols = isTouched ? parseSymbolList(editedSymbols) : scopeSymbols;
          const verdict = await bounded(getLaunchPreflight({
            repoPath: path,
            checkoutPath: path,
            candidateFiles,
            candidateSymbols,
            isolateWorktree: isolate,
          }));
          if (!disposed && ticket === preflightTicket) {
            checkedSymbols = candidateSymbols;
            preflightVerdict = verdict;
            preflightStatus = "ready";
            preflightError = "";
          }
        } catch (cause) {
          if (!disposed && ticket === preflightTicket) {
            preflightVerdict = null;
            preflightStatus = "error";
            preflightError = explainError(cause);
          }
        }
      })();
    }, CHECKOUT_IDENTITY_SETTLE_MS);
    return () => clearTimeout(timer);
  });

  async function loadHolding(repository: string) {
    const ticket = ++holdingTicket;
    holding = null;
    holdingError = null;
    try {
      const runs = await listHoldingRuns(repository);
      if (!disposed && ticket === holdingTicket) holding = runs;
    } catch (error) {
      if (!disposed && ticket === holdingTicket) { holding = null; holdingError = explainError(error); }
    }
  }
  $effect(() => { const repository = selected; untrack(() => { void loadHolding(repository); }); });

  export function launchState(): HandoffGate { return gate; }

  onDestroy(() => { disposed = true; });

  // A model typed for one agent names nothing for another, and a managed
  // attempt takes none, so a change of either clears it — however `settings`
  // changed: through this form or rewritten by the host that binds it.
  let overrideFor = untrack(() => `${settings.provider}:${settings.kind}`);
  $effect(() => {
    const key = `${settings.provider}:${settings.kind}`;
    if (key !== overrideFor) { overrideFor = key; untrack(() => { modelOverride = { ...NO_MODEL_OVERRIDE }; }); }
  });

  $effect(() => { onGate?.(gate); });
  $effect(() => { onBusy?.(busy); });
  $effect(() => { onPending?.(pending !== null); });

  // The checkout follows the repository. A reader who typed one keeps it; an
  // untouched field takes the best candidate for whatever is now selected.
  let touchedCheckout = false;
  // A restored preparation is shown as what it will replay — its checkout,
  // agent, connection and mode — since every control is locked while it is.
  untrack(() => {
    if (!pending) return;
    repositoryId = pending.repository_id;
    checkout = pending.repo_path;
    touchedCheckout = true;
    provisionWorktree = pending.worktree === true;
    acknowledged = pending.acknowledge_bypass;
    settings = reconcileHandoff({ provider: pending.provider, kind: pending.kind ?? "external_terminal", permission: pending.permission_mode, keepWarm: settings.keepWarm });
    note = "This run's earlier preparation was never answered. Try it again, or discard it to start over.";
  });
  $effect(() => {
    const best = preferredCheckout(candidates);
    if (!touchedCheckout) checkout = best;
  });

  function choose(next: Partial<HandoffSettings>) {
    settings = reconcileHandoff({ ...settings, ...next });
    if (settings.permission !== "bypass") acknowledged = false;
    // The message described a launch with the *previous* settings, so once
    // they change it describes nothing the reader can act on. Leaving it up is
    // how a managed refusal came to sit under a Terminal handoff, naming Codex
    // at someone who had selected Claude Code — three ways wrong at once.
    // Safe unconditionally: every control here is disabled while `pending`, so
    // this cannot discard the warning for an in-flight retry.
    error = "";
    note = "";
  }

  /**
   * Gives up replaying an unanswered preparation, deliberately.
   *
   * The only way out of the retry, so it says what it cannot know: if the
   * store did commit it, that attempt is real. A prepared attempt expires on
   * its own, and while it lives it is shown as holding its checkout.
   */
  function discard() {
    if (!pending || busy) return;
    releasePendingPreparation(pending.task_id, pending.id);
    pending = null;
    error = "";
    note = "Discarded. If the store did create that run it is listed under this task's Agents, holds its checkout until it expires, and can be canceled there.";
    void loadHolding(selected);
  }

  async function browse() {
    try {
      const path = await invoke<string | null>("cmd_pick_folder");
      if (path && !disposed) { checkout = path; touchedCheckout = true; }
    } catch (cause) { error = explainError(cause); }
  }

  /**
   * "Admit anyway" after the load governor refused: a system dialog the page
   * cannot answer, then the launch again. A No leaves the refusal standing.
   */
  async function admitAndRetry() {
    try {
      await admitAnyway();
    } catch (cause) {
      error = explainError(cause);
      return;
    }
    await launch();
  }

  /**
   * Opens Mavi's new-thread form with this saved task as its first message, in
   * the checkout this form shows. Nothing is prepared, sent or recorded as a
   * run: the person reads the message there and sends it. True once Mavi is
   * open; a failure is said in this form.
   */
  export async function sendToMavi(): Promise<boolean> {
    const path = normalizeCheckout(checkout);
    error = ""; note = ""; refusedByPressure = false;
    if (!path) { error = "Choose the working checkout this agent should run in."; return false; }
    try {
      return await sendTaskToMavi({ id: taskId, revision }, path, { newWorktree: useWorktree, wanted: () => !disposed });
    } catch (cause) {
      if (!disposed) error = explainError(cause);
      return false;
    }
  }

  /**
   * Prepare, then hand the accepted attempt to its owner.
   *
   * The task is re-read first: the caller carries the revision it last loaded,
   * and launching an agent against a revision that has since changed elsewhere
   * would hand it a brief nobody wrote. `pending` keeps one preparation
   * identity across a retry so a lost reply cannot create two runs.
   *
   * Once the store accepts the preparation, starting it is not this form's
   * business: `startPreparedAttempt` runs to the end whether or not this form
   * is still mounted (closing the sheet or switching task tabs destroys it),
   * and reports on the attempt's row. `disposed` guards only this form's own
   * writes.
   */
  export async function launch() {
    if (!gate.ok || busy) return;
    // Read once, before anything is handed back. `onLaunched` lets the host
    // drop this form — the board's sheet nulls the state its props come from —
    // and the component outlives that call until the next flush, so a prop
    // read after it (the `finally` below) dereferences a host that is gone.
    // `disposed` cannot guard that window: it is set on destroy, not on hand-back.
    const repository = selected;
    // The settings this launch is made with, for the owner to remember after
    // acceptance — never a read of the bound prop after an await.
    const chosen: HandoffSettings = { ...settings };
    const preparing = onPreparing;
    /** The request actually sent, once it is: what a settled answer releases. */
    let sent: RunPreparation | null = null;
    busy = true; error = ""; note = ""; refusedByPressure = false;
    try {
      if (!pending) {
        const path = normalizeCheckout(checkout);
        if (!path) throw new Error("Choose the working checkout this agent should run in.");
        const latest = await bounded(getTask(taskId));
        if (disposed) return;
        if (latest.revision !== revision) {
          throw new Error("This task changed since it was loaded. Refresh the saved task and run its latest revision.");
        }
        const repo = await bounded(getRepository(repository));
        if (disposed) return;
        const model = launchModelOverride(settings, modelOverride);
        if (!model.ok) throw new Error(model.reason);
        let symbolPersistNotice = "";
        if (symbolScopeTouched) {
          const editedPlanned = parseSymbolList(symbolScopeInput);
          const savedSymbols = await bounded(
            setTaskPlannedSymbols(invoke, path, latest.id, editedPlanned),
          );
          if (disposed) return;
          if (savedSymbols.persisted) {
            loadedPlannedSymbols = savedSymbols.planned_symbols;
            loadedAppendedSymbols = savedSymbols.agent_appended_symbols;
            symbolScopeTouched = false;
          } else if (savedSymbols.message) {
            symbolPersistNotice = savedSymbols.message;
          }
        }
        // The host makes the worktree, inside the same step that prepares the
        // attempt, and removes it again if the attempt is refused.
        if (useWorktree) {
          const wtNote = "Creating a worktree and running this repository's setup. A dependency install can take several minutes; the run appears here when it is ready.";
          note = symbolPersistNotice ? `${symbolPersistNotice} ${wtNote}` : wtNote;
        } else if (symbolPersistNotice) {
          note = symbolPersistNotice;
        }
        const prepared: RunPreparation = {
          kind: settings.kind,
          id: newID(),
          request_id: newID(),
          task_id: latest.id,
          source_revision: latest.revision,
          repository_id: repo.id,
          repository_revision: repo.revision,
          repo_path: path,
          ...(useWorktree ? { worktree: true } : {}),
          provider: settings.provider,
          permission_mode: settings.permission,
          acknowledge_bypass: acknowledged,
          ...(model.choice ? { model_choice: model.choice } : {}),
          ...(overrideConflicts ? { override_conflicts: true } : {}),
        };
        // Held before it becomes state: `$state` deep-proxies the object, and
        // a proxy cannot be structuredClone'd into the hold.
        holdPendingPreparation(prepared);
        pending = prepared;
      }
      const preparation = pending;
      preparing?.({ id: preparation.id, provider: preparation.provider, kind: preparation.kind ?? "external_terminal", worktree: preparation.worktree === true });
      // A worktree attempt runs the repository's setup inside this call: give
      // it the setup's own bound, not the 30 s a store read gets.
      sent = preparation;
      const run = await bounded(prepareTaskRun(preparation), preparation.worktree ? WORKTREE_PREPARE_TIMEOUT_MS : undefined);
      releasePendingPreparation(preparation.task_id, preparation.id);
      pending = null;
      // Accepted: from here on the attempt exists, and its start belongs to
      // the module owner — begun before any check of whether this form still
      // exists, so a closed sheet cannot abandon it.
      const starting = startPreparedAttempt(run, { remember: chosen });
      if (!disposed) {
        // Mirrors what the owner remembers: `bypass` is never carried over.
        if (settings.permission === "bypass") settings = { ...settings, permission: defaultHandoff().permission };
        acknowledged = false;
        // A model for one launch is for that launch: the next one, from a
        // form that stays mounted (the Agent pane), starts from the default.
        modelOverride = { ...NO_MODEL_OVERRIDE };
        // The attempt is real the moment the store accepts it, so the host
        // learns of it before its start can fail.
        onPrepared?.(run);
      }
      const result = await starting;
      // Success or not, the outcome is on the attempt's row and in a toast;
      // the form has nothing left to say about an accepted attempt.
      if (!disposed && result.ok) onLaunched(result.run);
    } catch (cause) {
      // Settled before the disposal check: a refusal that lands after the
      // sheet closed must not be replayed by the next one as if unanswered.
      const settled = cause instanceof WorkbenchError && !["transport_error", "worker_error", "store_error"].includes(cause.code);
      if (settled && sent) releasePendingPreparation(sent.task_id, sent.id);
      if (disposed) return;
      error = explainError(cause);
      refusedByPressure = cause instanceof WorkbenchError && cause.code === HOST_PRESSURE_REFUSAL;
      if (settled) pending = null;
      // The store answered and the reply could not be read: it committed or
      // refused, and replaying gets the same unreadable answer, so the retry
      // is dropped — but the attempt may well exist.
      if (sent && cause instanceof WorkbenchError && cause.code === "protocol_error") {
        error = `${error} The store did answer, so this run may exist: check this task's Agents before running it again.`;
      }
      // The store saw an agent this form did not (a read that failed, or one
      // that started since). Select the worktree so the next press runs.
      if (cause instanceof WorkbenchError && cause.code === "checkout_busy" && pending === null) {
        provisionWorktree = true;
        error = `${error} A new worktree is now selected for this run; run it again to place it beside that one.`;
      }
    } finally {
      // The optimistic row is replaced by the run itself, or withdrawn.
      preparing?.(null);
      if (!disposed) busy = false;
      // Whatever happened, this repository's occupancy may have changed.
      if (!disposed) void loadHolding(repository);
    }
  }
</script>

<div class="handoff-form" data-testid="task-handoff-form">
  <div class="pair">
    <div class="gp-segmented" role="group" aria-label="Coding agent">
      {#each PROVIDER_CHOICES as provider (provider)}
        <button type="button" class="gp-seg-btn" data-active={settings.provider === provider} aria-pressed={settings.provider === provider} disabled={locked} onclick={() => choose({ provider })}>{PROVIDER_LABELS[provider]}</button>
      {/each}
    </div>
    <div class="gp-segmented" role="group" aria-label="Connection">
      <button type="button" class="gp-seg-btn" data-active={settings.kind === "external_terminal"} aria-pressed={settings.kind === "external_terminal"} disabled={locked} onclick={() => choose({ kind: "external_terminal" })}>Terminal</button>
      <button
        type="button"
        class="gp-seg-btn"
        data-active={settings.kind === "managed"}
        aria-pressed={settings.kind === "managed"}
        disabled={locked || !supportsManaged(settings.provider)}
        title={supportsManaged(settings.provider) ? "Waylode supervises the run and shows its requests here." : `${PROVIDER_LABELS[settings.provider]} supports terminal handoffs only.`}
        onclick={() => choose({ kind: "managed" })}
      >Managed</button>
    </div>
  </div>

  {#if repositoryIds.length > 1}
    <label>Repository
      <select class="gp-select" bind:value={repositoryId} disabled={locked} onchange={() => { touchedCheckout = false; }}>
        {#each repositoryIds as id (id)}
          <option value={id}>{repositories.find((repo) => repo.id === id)?.name ?? id}</option>
        {/each}
      </select>
    </label>
  {/if}

  <label>Working checkout
    <span class="checkout">
      {#if candidates.length}
        <select
          class="gp-select"
          value={candidates.some((entry) => entry.path === checkout) ? checkout : "__custom__"}
          disabled={locked}
          aria-label="Known checkouts"
          onchange={(e) => {
            const next = e.currentTarget.value;
            if (next !== "__custom__") { checkout = next; touchedCheckout = true; }
          }}
        >
          {#each candidates as candidate (candidate.path)}
            <option value={candidate.path}>{candidate.label}{candidate.source === "derived" ? " — repository folder" : ""}</option>
          {/each}
          <option value="__custom__">Another folder…</option>
        </select>
      {/if}
      <input
        class="gp-field"
        value={checkout}
        disabled={locked}
        placeholder={`Path to the ${repositoryName} checkout`}
        aria-label="Checkout path"
        maxlength={MAX_CHECKOUT_LENGTH}
        oninput={(e) => { checkout = e.currentTarget.value; touchedCheckout = true; }}
      />
      <button type="button" class="gp-btn" disabled={locked} onclick={browse}><FolderOpen size={12} /> Browse</button>
    </span>
  </label>
  {#if !candidates.length}
    <p class="meta">Waylode has no open checkout for {repositoryName}. Choose the folder this agent should work in.</p>
  {:else if candidates[0].source === "derived"}
    <p class="meta">Suggested from this repository's git directory. Open the repository in Waylode to confirm it.</p>
  {/if}

  <label class="ack">
    <Checkbox
      ariaLabel="Run in a new worktree"
      checked={useWorktree}
      disabled={locked || holder.kind !== "free"}
      onchange={(next) => { provisionWorktree = next; }}
    />
    Run in a new worktree, so other tasks can run at the same time
  </label>
  {#if occupant}
    <p class="meta" data-testid="checkout-occupied">An agent is already working in this checkout ({occupant.task_title || "another task"}, {occupant.state}). This run gets its own worktree and branch beside it.</p>
  {:else if holder.kind === "unknown"}
    <p class="meta" role="status" data-testid="checkout-holder-unknown">Couldn't tell whether an agent already works in this checkout ({holder.reason}), so this run uses its own worktree. Running in the checkout itself is disabled until that is known.</p>
  {:else if useWorktree}
    <p class="meta">Waylode creates <code>.gitpulse/worktrees/…</code> on a new <code>gitpulse/…</code> branch from this checkout, keeps it out of <code>git status</code>, and removes it again if the run is refused.</p>
  {/if}

  <label>Permission mode
    <select class="gp-select" bind:value={settings.permission} disabled={locked} onchange={() => { acknowledged = false; }}>
      {#each PERMISSION_MODES as mode (mode)}<option value={mode}>{PERMISSION_LABELS[mode].label}</option>{/each}
    </select>
  </label>
  <p class="meta" data-testid="permission-detail">{PERMISSION_LABELS[settings.permission]?.detail ?? ""}</p>
  {#if overrideFields.length}
    <fieldset class="model" data-testid="handoff-model-override">
      <legend>Model for this run</legend>
      <div class="pair">
        {#if overrideFields.includes("model")}
          {@const choices = modelOverrideChoices(settings.provider, "model")}
          {#if choices}
            <select class="gp-select" aria-label="Model" value={modelOverride.model} disabled={locked} onchange={(e) => { modelOverride = { ...modelOverride, model: e.currentTarget.value }; }}>
              <option value="">Saved model</option>
              {#each choices as id (id)}<option value={id}>{id}</option>{/each}
            </select>
          {:else}
            <input class="gp-field" aria-label="Model" placeholder="Saved default" maxlength={MAX_MODEL_ID_LEN} value={modelOverride.model} disabled={locked} oninput={(e) => { modelOverride = { ...modelOverride, model: e.currentTarget.value }; }} />
          {/if}
        {/if}
        {#if overrideFields.includes("effort")}
          <select class="gp-select" aria-label="Effort" value={modelOverride.effort} disabled={locked} onchange={(e) => { modelOverride = { ...modelOverride, effort: e.currentTarget.value }; }}>
            <option value="">Saved effort</option>
            {#each EFFORT_LEVELS as level (level)}<option value={level}>{level}</option>{/each}
          </select>
        {/if}
        {#if overrideFields.includes("advisor")}
          {@const choices = modelOverrideChoices(settings.provider, "advisor")}
          {#if choices}
            <select class="gp-select" aria-label="Advisor model" value={modelOverride.advisor} disabled={locked} onchange={(e) => { modelOverride = { ...modelOverride, advisor: e.currentTarget.value }; }}>
              <option value="">Saved advisor</option>
              {#each choices as id (id)}<option value={id}>{id}</option>{/each}
            </select>
          {:else}
            <input class="gp-field" aria-label="Advisor model" placeholder="Saved advisor" maxlength={MAX_MODEL_ID_LEN} value={modelOverride.advisor} disabled={locked} oninput={(e) => { modelOverride = { ...modelOverride, advisor: e.currentTarget.value }; }} />
          {/if}
        {/if}
      </div>
      <p class="meta">Blank fields keep the default from Settings. What this run uses is recorded on it.</p>
    </fieldset>
  {/if}
  <p class="meta">These are requested settings. {settings.kind === "managed" ? `Manvi verifies the effective ${PROVIDER_LABELS[settings.provider]} settings before sending the task.` : "The provider handles requests in its own terminal."}</p>
  {#if settings.kind === "managed"}
    <label class="ack" data-testid="handoff-keep-warm">
      <Checkbox
        ariaLabel="Keep session warm for follow-ups"
        checked={settings.keepWarm === true}
        disabled={locked}
        onchange={(next) => choose({ keepWarm: next })}
      />
      Keep session warm for follow-ups (park managed session between turns for multi-turn collaboration)
    </label>
  {/if}
  {#if settings.permission === "bypass"}
    <label class="ack">
      <Checkbox ariaLabel="I authorize bypass for this run" checked={acknowledged} disabled={locked} onchange={(next) => { acknowledged = next; }} />
      I authorize bypass for this run. Worktrees do not isolate host access.
    </label>
  {/if}

  <label>Target symbols (optional)
    <input
      class="gp-field"
      value={symbolScopeInput}
      disabled={locked}
      placeholder="e.g. auth::verify, session::refresh"
      aria-label="Target symbols"
      data-testid="handoff-symbol-scope"
      oninput={(e) => {
        symbolScopeInput = e.currentTarget.value;
        symbolScopeTouched = true;
      }}
    />
  </label>
  {#if loadedPlannedSymbols.length || loadedAppendedSymbols.length}
    <p class="meta" data-testid="handoff-loaded-symbols">
      Loaded from task scope: {loadedPlannedSymbols.length} planned{loadedAppendedSymbols.length ? `, ${loadedAppendedSymbols.length} agent-appended` : ""}.
    </p>
  {/if}
  {#if checkedSymbols.length}
    <p class="meta" data-testid="handoff-checked-symbols">
      Symbols checked by preflight: {checkedSymbols.slice(0, 6).join(", ")}{checkedSymbols.length > 6 ? ` (+${checkedSymbols.length - 6} more)` : ""}
    </p>
  {/if}

  {#if preflightVerdict?.blocked}
    <div class="preflight-box" role="status" data-testid="handoff-preflight-conflicts">
      <p class="warn">{preflightVerdict.summary}</p>
      {#if preflightVerdict.scope_source === "inferred"}
        <p class="meta">Scope inferred automatically from task context.</p>
      {:else if preflightVerdict.scope_source === "empty"}
        <p class="meta">No file or symbol scope was declared or inferred for this launch.</p>
      {/if}
      {#if preflightVerdict.offending_paths.length}
        <p class="meta">Affected files: {preflightVerdict.offending_paths.slice(0, 6).join(", ")}{preflightVerdict.offending_paths.length > 6 ? ` (+${preflightVerdict.offending_paths.length - 6} more)` : ""}</p>
      {/if}
      {#if conflictingSymbols.length}
        <p class="meta" data-testid="handoff-preflight-symbol-conflicts">Conflicting symbols: {conflictingSymbols.slice(0, 6).join(", ")}{conflictingSymbols.length > 6 ? ` (+${conflictingSymbols.length - 6} more)` : ""}</p>
      {/if}
      {#if preflightVerdict.holding_lanes.length}
        <p class="meta">Held by: {preflightVerdict.holding_lanes.slice(0, 4).join(", ")}</p>
      {/if}
      {#if preflightVerdict.semantic_hits.length}
        <p class="meta">Semantic dependency hits: {preflightVerdict.semantic_hits.length}</p>
      {/if}
      {#if preflightVerdict.odb_hits.length}
        <p class="meta">Merge conflicts detected: {preflightVerdict.odb_hits.length}</p>
      {/if}
      <label class="ack">
        <Checkbox
          ariaLabel="Override preflight conflicts for this run"
          checked={overrideConflicts}
          disabled={locked}
          onchange={(next) => { overrideConflicts = next; }}
        />
        Override conflict check and run anyway
      </label>
    </div>
  {:else if preflightStatus === "checking"}
    <p role="status" class="meta" data-testid="handoff-preflight-checking">Checking for preflight conflicts…</p>
  {:else if preflightVerdict?.degraded}
    <p role="status" class="meta" data-testid="handoff-preflight-degraded">{preflightVerdict.summary}</p>
  {:else if preflightStatus === "error" && preflightError}
    <div class="preflight-box" role="alert" data-testid="handoff-preflight-error">
      <p class="warn">Preflight conflict check failed ({preflightError}).</p>
      <label class="ack">
        <Checkbox
          ariaLabel="Override failed preflight check for this run"
          checked={overrideConflicts}
          disabled={locked}
          onchange={(next) => { overrideConflicts = next; }}
        />
        Override failed preflight check and run anyway
      </label>
    </div>
  {/if}

  {#if preflightVerdict?.semantic_unchecked}
    <p role="status" class="meta" data-testid="handoff-preflight-unchecked">{preflightVerdict.semantic_unchecked}</p>
  {/if}

  {#if pending}
    <p role="status" class="warn">
      The preparation result is uncertain. Try this exact run again before creating another.
      <button type="button" class="gp-btn discard" data-size="sm" disabled={busy} onclick={discard}>Discard it</button>
    </p>
  {/if}
  {#if note}<p role="status" class="meta">{note}</p>{/if}
  {#if error}<p role="alert" class="error">{error}</p>{/if}
  {#if refusedByPressure}
    <!-- The load governor refused the launch (docs/LOAD_GOVERNOR.md). Retry
         asks again; Admit anyway asks in a system dialog, then asks again. -->
    <p class="meta" data-testid="handoff-pressure-actions">
      <button type="button" class="gp-btn" disabled={locked} onclick={() => void launch()}>Try again</button>
      <button type="button" class="gp-btn" disabled={locked} onclick={() => void admitAndRetry()}>Admit anyway</button>
    </p>
  {/if}
</div>

<style>
  .handoff-form{display:flex;flex-direction:column;gap:12px;font-size:var(--text-xs);min-width:0}
  .pair{display:flex;gap:8px;flex-wrap:wrap}
  .model{border:0;padding:0;margin:0;display:flex;flex-direction:column;gap:6px;min-width:0}
  .model .pair > *{flex:1 1 8rem;width:auto}
  .meta{margin:0;font-size:var(--text-meta);color:rgb(var(--c-text-muted));line-height:1.5}
  label{display:flex;flex-direction:column;gap:6px;margin:0}
  .checkout{display:flex;gap:6px;flex-wrap:wrap;align-items:center}
  .checkout select{flex:1 1 12rem;min-width:0}
  .checkout input{flex:2 1 14rem;min-width:0}
  select.gp-select,input.gp-field{width:100%;min-width:0}
  .ack{flex-direction:row;align-items:flex-start;gap:7px;font-size:var(--text-meta);color:rgb(var(--c-text-muted))}
  .error{margin:0;font-size:var(--text-meta);color:rgb(var(--c-danger))}
  .warn{margin:0;font-size:var(--text-meta);color:rgb(var(--c-warn))}
  .preflight-box{display:flex;flex-direction:column;gap:6px}
  .discard{margin-left:6px}
</style>
