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
  import { onDestroy, onMount, untrack } from "svelte";
  import { invoke } from "../ipc/invoke";
  import { FolderOpen } from "@lucide/svelte";
  import Checkbox from "./Checkbox.svelte";
  import TaskHandoffQueuedCard from "./TaskHandoffQueuedCard.svelte";
  import { isCaseInsensitiveFs } from "../repos/paths";
  import { createDispatchController, type DispatchMode } from "../mavi/dispatchController.svelte";
  import { toastStore } from "../stores/toastStore";
  import { checkRunnerTarget, listRunners, type RunnerView } from "../runners/client";
  import { PERMISSION_LABELS } from "../terminal/agentDefaults";
  import {
    admitAnyway,
    cancelQueuedLaunch,
    hostLoadPulse,
    HOST_PRESSURE_REFUSAL,
    LAUNCH_QUEUE_CANCELLED,
    type QueuedLaunch,
  } from "../stores/hostLoadStore";
  import {
    cancelLaunchWait,
    enqueueLaunchWait,
    formatElapsed,
    formatWaitCause,
    getLaunchWait,
    verifyRevisionForReplay,
    type LaunchWaitEntry,
  } from "../stores/launchWaitStore";
  import { startPreparedAttempt } from "../workbench/taskTerminal";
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
    onWaiting,
    onPreparing,
    onQueued,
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
    /** True while waiting for `host-load-pulse` to clear a pressure refusal. */
    onWaiting?: (waiting: boolean) => void;
    /**
     * A preparation is being asked for (its id is the run's id), then null
     * once it is accepted or refused — so a host can show the attempt from
     * the moment Launch is pressed, keyed as the run it becomes.
     */
    onPreparing?: (draft: { id: string; provider: AgentProvider; kind: RunKind; worktree: boolean } | null) => void;
    /** True while this launch is waiting in the Host-Load Governor's admission queue. */
    onQueued?: (queued: boolean) => void;
  } = $props();

  /** How long the checkout field must stay unchanged before its Git identity is read. */
  const CHECKOUT_IDENTITY_SETTLE_MS = 250;
  let repositoryId = $state(untrack(() => primaryRepositoryId));
  let checkout = $state("");
  let acknowledged = $state(false);
  let provisionWorktree = $state(false);
  let busy = $state(false);
  let admitting = $state(false);
  let error = $state("");
  /** The last launch was refused by the load governor and queued for pulse-driven retry. */
  let refusedByPressure = $state(false);
  let cancellingQueue = $state(false);
  let admittingQueue = $state(false);
  let queueClockNow = $state(Date.now());
  let waitEntry = $state<LaunchWaitEntry | null>(null);
  let waitStartedAt = $state<number | null>(null);
  let waitElapsedMs = $state(0);
  let queuedReplay: RunPreparation | null = null;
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
  /** Registered remote SSH runners available for terminal handoffs. */
  let runners = $state<RunnerView[]>([]);
  /** Empty string targets the local machine; otherwise a registered runner ID. */
  let selectedRunnerId = $state("");
  let remoteChecking = $state(false);
  let remoteError = $state<string | null>(null);
  let remoteTargetLabel = $state<string | null>(null);
  let remoteCheckTicket = 0;
  let disposed = false;

  onMount(() => {
    void listRunners()
      .then((list) => {
        if (!disposed) runners = list;
      })
      .catch(() => {
        if (!disposed) runners = [];
      });
  });

  // Managed runs execute locally via Manvi, so clear any remote runner choice.
  $effect(() => {
    if (settings.kind === "managed" && selectedRunnerId) {
      untrack(() => {
        selectedRunnerId = "";
        remoteChecking = false;
        remoteError = null;
        remoteTargetLabel = null;
      });
    }
  });

  // Validate the selected remote runner against the current launcher and permission mode.
  $effect(() => {
    const runnerId = settings.kind === "external_terminal" ? selectedRunnerId : "";
    const provider = settings.provider;
    const permission = settings.permission;
    const ticket = ++remoteCheckTicket;
    if (!runnerId) {
      remoteChecking = false;
      remoteError = null;
      remoteTargetLabel = null;
      return;
    }
    remoteChecking = true;
    remoteError = null;
    remoteTargetLabel = null;
    void bounded(checkRunnerTarget(runnerId, provider, permission)).then(
      (label) => {
        if (disposed || ticket !== remoteCheckTicket) return;
        remoteChecking = false;
        remoteError = null;
        remoteTargetLabel = label;
      },
      (cause) => {
        if (disposed || ticket !== remoteCheckTicket) return;
        remoteChecking = false;
        remoteTargetLabel = null;
        remoteError = explainError(cause);
      },
    );
  });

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
  const queuedTicket = $derived.by<QueuedLaunch | null>(() => {
    const queue = $hostLoadPulse?.launch_queue;
    if (!queue || queue.length === 0) return null;
    if (pending) {
      const byRun = queue.find((entry) => entry.ticket_id === pending!.id || entry.run_id === pending!.id);
      if (byRun) return byRun;
    }
    return queue.find((entry) => entry.task_id === taskId) ?? null;
  });
  const queuedElapsedSeconds = $derived.by(() => {
    if (!queuedTicket) return 0;
    if (queuedTicket.enqueued_wall_ms > 0) {
      return Math.max(queuedTicket.waited_s, Math.floor((queueClockNow - queuedTicket.enqueued_wall_ms) / 1000));
    }
    return queuedTicket.waited_s;
  });
  $effect(() => {
    if (!queuedTicket) return;
    queueClockNow = Date.now();
    const timer = setInterval(() => {
      queueClockNow = Date.now();
    }, 1000);
    return () => clearInterval(timer);
  });

  const waiting = $derived(waitEntry !== null);
  const waitCause = $derived(formatWaitCause($hostLoadPulse));
  const locked = $derived(busy || disabled || pending !== null || waiting);
  const dispatch = createDispatchController({
    initialRepoPath: untrack(() => checkout || null),
  });
  const baseGate = $derived(handoffGate({
    checkout,
    settings,
    acknowledgedBypass: acknowledged,
    dirty,
    busy: busy || disabled || waiting,
    model: modelOverride,
    remoteChecking,
    remoteError,
  }));
  const gate = $derived.by<HandoffGate>(() => {
    if (!baseGate.ok) return baseGate;
    if (settings.kind === "mavi" && dispatch.blockReason) {
      return { ok: false, reason: dispatch.blockReason };
    }
    return baseGate;
  });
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
  export function currentCheckout(): string { return normalizeCheckout(checkout); }

  onDestroy(() => {
    disposed = true;
    if (waitEntry) {
      cancelLaunchWait(waitEntry.id);
      waitEntry = null;
    }
    dispatch.destroy();
  });

  $effect(() => {
    if (!waiting || waitStartedAt === null) {
      waitElapsedMs = 0;
      return;
    }
    const started = waitStartedAt;
    waitElapsedMs = Math.max(0, Date.now() - started);
    const interval = setInterval(() => {
      waitElapsedMs = Math.max(0, Date.now() - started);
    }, 1000);
    return () => clearInterval(interval);
  });

  // Cancel any waiting auto-retry cleanly if the task changes or becomes dirty.
  $effect(() => {
    const currentTaskId = taskId;
    const currentRevision = revision;
    const isDirty = dirty;
    untrack(() => {
      if (!waitEntry) return;
      if (isDirty || currentTaskId !== waitEntry.taskId || currentRevision !== waitEntry.expectedRevision) {
        cancelWait();
      }
    });
  });

  // Sync the chosen checkout into the shared dispatch controller when Mavi is selected.
  $effect(() => {
    const path = normalizeCheckout(checkout);
    const isMavi = settings.kind === "mavi";
    untrack(() => {
      if (path && dispatch.selectedRepoPath !== path) {
        dispatch.selectRepo(path);
      } else if (isMavi && path) {
        void dispatch.refresh(path);
      }
    });
  });
  $effect(() => {
    if (settings.kind === "mavi" && dispatch.currentOccupancy.busy && dispatch.mode === "current") {
      dispatch.setMode("new");
    }
  });

  // A model typed for one agent names nothing for another, and a managed
  // attempt takes none, so a change of either clears it — however `settings`
  // changed: through this form or rewritten by the host that binds it.
  let overrideFor = untrack(() => `${settings.provider}:${settings.kind}`);
  $effect(() => {
    const key = `${settings.provider}:${settings.kind}`;
    if (key !== overrideFor) { overrideFor = key; untrack(() => { modelOverride = { ...NO_MODEL_OVERRIDE }; }); }
  });

  $effect(() => { onGate?.(gate); });
  $effect(() => { onBusy?.(busy && !queuedTicket); });
  $effect(() => { onPending?.(pending !== null); });
  $effect(() => { onQueued?.(queuedTicket !== null); });
  $effect(() => { onWaiting?.(waiting); });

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
    if (waitEntry) cancelWait();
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

  /** Stops pulse-driven auto-retry and unlocks the form with no orphaned preparation. */
  function cancelWait() {
    if (busy) return;
    if (waitEntry) {
      cancelLaunchWait(waitEntry.id);
      waitEntry = null;
    }
    waitStartedAt = null;
    refusedByPressure = false;
    error = "";
    note = "";
  }

  async function replayWaitingLaunch(preparation: RunPreparation) {
    if (disposed || busy) return;
    waitEntry = null;
    queuedReplay = preparation;
    try {
      await launch();
    } finally {
      queuedReplay = null;
    }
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
    if (busy || admitting) return;
    const savedPrep = waitEntry?.preparation ?? null;
    const savedId = waitEntry?.id ?? null;
    admitting = true;
    try {
      await admitAnyway();
    } catch (cause) {
      error = explainError(cause);
      return;
    } finally {
      if (!disposed) admitting = false;
    }
    if (disposed) return;
    if (savedId !== null) {
      const stillQueued = getLaunchWait(savedId) !== null;
      cancelLaunchWait(savedId);
      waitEntry = null;
      // If a pulse already dequeued and started this preparation while the
      // dialog was open, do not launch a second time.
      if (!stillQueued) return;
    }
    if (savedPrep) {
      await replayWaitingLaunch(savedPrep);
    } else {
      await launch();
    }
  }

  /**
   * "Admit anyway" while this launch is queued: opens the native confirmation
   * dialog; on approval the backend wakes the waiting ticket automatically.
   */
  async function admitQueued() {
    if (!queuedTicket || admittingQueue) return;
    admittingQueue = true;
    error = "";
    try {
      await admitAnyway();
    } catch (cause) {
      if (!disposed) error = explainError(cause);
    } finally {
      if (!disposed) admittingQueue = false;
    }
  }

  /** Cancels the active queued ticket before any worktree or PTY is created. */
  async function cancelQueued() {
    if (!queuedTicket || cancellingQueue) return;
    cancellingQueue = true;
    error = "";
    try {
      await cancelQueuedLaunch(queuedTicket.ticket_id);
    } catch (cause) {
      if (!disposed) error = explainError(cause);
    } finally {
      if (!disposed) cancellingQueue = false;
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
    const replay = queuedReplay;
    queuedReplay = null;
    if (busy || disabled || (!replay && !gate.ok)) return;
    // Read once, before anything is handed back. `onLaunched` lets the host
    // drop this form — the board's sheet nulls the state its props come from —
    // and the component outlives that call until the next flush, so a prop
    // read after it (the `finally` below) dereferences a host that is gone.
    // `disposed` cannot guard that window: it is set on destroy, not on hand-back.
    const repository = selected;
    // The settings this launch is made with, for the owner to remember after
    // acceptance — never a read of the bound prop after an await.
    const chosen: HandoffSettings = { ...settings };
    const chosenRunnerId = settings.kind === "external_terminal" ? selectedRunnerId : "";
    let chosenRunnerLabel = remoteTargetLabel ?? runners.find((r) => r.id === chosenRunnerId)?.label ?? chosenRunnerId;
    const preparing = onPreparing;
    /** The request actually sent, once it is: what a settled answer releases. */
    let sent: RunPreparation | null = null;
    busy = true; error = ""; note = ""; refusedByPressure = false;
    try {
      if (chosenRunnerId) {
        chosenRunnerLabel = await bounded(checkRunnerTarget(chosenRunnerId, chosen.provider, chosen.permission));
        if (disposed) return;
      }
      if (replay) {
        await verifyRevisionForReplay({
          taskId,
          expectedRevision: revision,
          sourceRevision: replay.source_revision,
          dirty,
          readTask: (id) => bounded(getTask(id)),
        });
        if (disposed) return;
        holdPendingPreparation(replay);
        pending = replay;
      } else if (!pending) {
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

        let targetPath = path;
        let runWorktree = useWorktree;
        let maviStartPoint: string | undefined;
        let maviBranchName: string | undefined;
        let maviWorktreePath: string | undefined;

        if (settings.kind === "mavi") {
          runWorktree = false;
          if (dispatch.mode === "new") {
            note = "Creating worktree for Mavi run…";
            const created = await dispatch.provisionNewWorktree(latest.title);
            if (disposed) return;
            if (!created.ok) throw new Error(created.error);
            for (const notice of created.notices) toastStore.warning(notice);
            targetPath = created.path;
            maviWorktreePath = created.path;
            maviBranchName = created.branch;
            if (created.startPoint) maviStartPoint = created.startPoint;
          } else if (dispatch.mode === "existing") {
            if (!dispatch.selectedWorktreePath) {
              throw new Error("Select an idle worktree before launching.");
            }
            targetPath = dispatch.selectedWorktreePath;
            maviWorktreePath = dispatch.selectedWorktreePath;
          }
        } else if (useWorktree) {
          // The host makes the worktree, inside the same step that prepares the
          // attempt, and removes it again if the attempt is refused.
          note = "Creating a worktree and running this repository's setup. A dependency install can take several minutes; the run appears here when it is ready.";
        }
        const prepared: RunPreparation = {
          kind: settings.kind,
          id: newID(),
          request_id: newID(),
          task_id: latest.id,
          source_revision: latest.revision,
          repository_id: repo.id,
          repository_revision: repo.revision,
          repo_path: targetPath,
          ...(runWorktree ? { worktree: true } : {}),
          provider: settings.provider,
          permission_mode: settings.permission,
          acknowledge_bypass: acknowledged,
          ...(model.choice ? { model_choice: model.choice } : {}),
          ...(maviStartPoint ? { start_point: maviStartPoint } : {}),
          ...(maviBranchName ? { branch_name: maviBranchName } : {}),
          ...(maviWorktreePath ? { worktree_path: maviWorktreePath } : {}),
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
      waitStartedAt = null;
      // Accepted: from here on the attempt exists, and its start belongs to
      // the module owner — begun before any check of whether this form still
      // exists, so a closed sheet cannot abandon it.
      const starting = startPreparedAttempt(run, {
        remember: chosen,
        ...(chosenRunnerId ? { remoteRunner: { runnerId: chosenRunnerId, label: chosenRunnerLabel } } : {}),
      });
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
      if (cause instanceof WorkbenchError && cause.code === LAUNCH_QUEUE_CANCELLED) {
        pending = null;
        refusedByPressure = false;
        waitStartedAt = null;
        error = "";
        note = "Queued launch cancelled before creating a worktree or terminal.";
        return;
      }
      refusedByPressure = cause instanceof WorkbenchError && cause.code === HOST_PRESSURE_REFUSAL;
      if (settled) pending = null;
      if (refusedByPressure && sent) {
        error = "";
        const startedAt = waitStartedAt ?? Date.now();
        waitStartedAt = startedAt;
        waitEntry = enqueueLaunchWait({
          preparation: $state.snapshot(sent),
          expectedRevision: revision,
          refusalMessage: explainError(cause),
          startedAt,
          onReplay: (prep) => replayWaitingLaunch(prep),
        });
      } else {
        waitStartedAt = null;
        error = explainError(cause);
      }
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
  <div class="controls" class:is-waiting={waiting}>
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
      <button
        type="button"
        class="gp-seg-btn"
        data-active={settings.kind === "mavi"}
        aria-pressed={settings.kind === "mavi"}
        disabled={locked}
        title="Launch a tracked local Mavi thread with base branch, custom branch, and idle worktree selection."
        onclick={() => choose({ kind: "mavi" })}
      >Mavi</button>
    </div>
  </div>

  {#if settings.kind === "external_terminal" && runners.length > 0}
    <label>Host
      <select class="gp-select" bind:value={selectedRunnerId} disabled={locked} data-testid="handoff-runner-select">
        <option value="">Local machine</option>
        {#each runners as runner (runner.id)}
          <option value={runner.id}>{runner.label} ({runner.alias})</option>
        {/each}
      </select>
    </label>
    {#if selectedRunnerId}
      {#if remoteChecking}
        <p class="meta" role="status" data-testid="handoff-runner-status">Checking remote runner readiness…</p>
      {:else if remoteError}
        <p class="error" role="alert" data-testid="handoff-runner-error">{remoteError}</p>
      {:else if remoteTargetLabel}
        <p class="meta" data-testid="handoff-runner-status">Ready to run on {remoteTargetLabel}. Waylode checks host pins and transfers a clean snapshot before claiming the run.</p>
      {/if}
    {/if}
  {/if}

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

  {#if settings.kind === "mavi"}
    <fieldset class="model" data-testid="handoff-mavi-dispatch">
      <legend>Worktree &amp; branch</legend>
      <div class="gp-segmented" role="group" aria-label="Worktree mode">
        {#each [
          { id: "current" as DispatchMode, label: "Current checkout" },
          { id: "existing" as DispatchMode, label: "Existing worktree" },
          { id: "new" as DispatchMode, label: "New worktree" },
        ] as opt (opt.id)}
          <button
            type="button"
            class="gp-seg-btn"
            data-active={dispatch.mode === opt.id}
            aria-pressed={dispatch.mode === opt.id}
            disabled={locked || (opt.id === "current" && dispatch.currentOccupancy.busy)}
            title={opt.id === "current" && dispatch.currentOccupancy.busy ? dispatch.currentOccupancy.reason ?? "Checkout is occupied" : undefined}
            onclick={() => dispatch.setMode(opt.id)}
          >{opt.label}</button>
        {/each}
      </div>
      {#if dispatch.mode === "existing"}
        {#if dispatch.existingWorktrees.length > 0}
          <label>Idle worktree
            <select
              class="gp-select"
              aria-label="Idle worktree"
              disabled={locked}
              value={dispatch.selectedWorktreePath}
              onchange={(e) => dispatch.setWorktreePath(e.currentTarget.value)}
            >
              {#if dispatch.idleWorktrees.length === 0}
                <option value="">No idle worktrees available</option>
              {/if}
              {#each dispatch.existingWorktrees as wt (wt.info.path)}
                <option value={wt.info.path} disabled={locked || !wt.idle}>
                  {wt.info.branch ?? wt.info.name}{wt.idle ? "" : " (busy)"}
                </option>
              {/each}
            </select>
          </label>
        {:else}
          <p class="meta">No linked worktrees found for this repository.</p>
        {/if}
      {:else if dispatch.mode === "new"}
        <div class="pair">
          <label style="flex: 1 1 10rem">Base branch
            <select
              class="gp-select"
              aria-label="Base branch"
              disabled={locked}
              value={dispatch.startPoint ?? ""}
              onchange={(e) => dispatch.setStartPoint(e.currentTarget.value || null)}
            >
              <option value="">Current HEAD</option>
              {#each dispatch.localBranches as branch (branch.name)}
                <option value={branch.name}>{branch.name}{branch.is_default ? " (default)" : ""}</option>
              {/each}
            </select>
          </label>
          <label style="flex: 1 1 12rem">Custom branch name
            <input
              type="text"
              class="gp-field"
              aria-label="Custom branch name"
              disabled={locked}
              placeholder={dispatch.worktreePlan?.branch ?? "mavi/<slug>"}
              value={dispatch.customBranch}
              oninput={(e) => dispatch.setCustomBranch(e.currentTarget.value)}
            />
          </label>
        </div>
        {#if dispatch.worktreePlan}
          <p class="meta">Creates <code>{dispatch.worktreePlan.branch}</code> at <code>{dispatch.worktreePlan.path}</code> via Waylode's worktree manager.</p>
        {/if}
      {:else if dispatch.currentOccupancy.busy}
        <p class="meta" data-testid="checkout-occupied">{dispatch.currentOccupancy.reason}</p>
      {/if}
    </fieldset>
  {:else}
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
  </div>

  {#if queuedTicket}
    <TaskHandoffQueuedCard
      ticket={queuedTicket}
      elapsedSeconds={queuedElapsedSeconds}
      busy={cancellingQueue || admittingQueue}
      onCancel={() => void cancelQueued()}
      onAdmitAnyway={() => void admitQueued()}
    />
  {:else if pending}
    <p role="status" class="warn">
      The preparation result is uncertain. Try this exact run again before creating another.
      <button type="button" class="gp-btn discard" data-size="sm" disabled={busy} onclick={discard}>Discard it</button>
    </p>
  {/if}
  {#if note && !queuedTicket}<p role="status" class="meta">{note}</p>{/if}
  {#if error}<p role="alert" class="error">{error}</p>{/if}
  {#if waiting && !queuedTicket}
    <!-- The load governor refused the launch (docs/LOAD_GOVERNOR.md). The form
         subscribes to host-load-pulse and replays automatically when admission
         opens; Cancel unlocks the form, Admit anyway asks in a native dialog. -->
    <div class="wait-banner" role="status" aria-live="polite" data-testid="handoff-pressure-waiting">
      <p class="wait-copy">
        {waitCause ? `Waiting for host load to clear (${waitCause})` : "Waiting for host load to clear"} · Checking every 2&nbsp;s · <span class="wait-timer" data-testid="handoff-wait-timer">{formatElapsed(waitElapsedMs)}</span>
      </p>
      <div class="wait-actions" data-testid="handoff-pressure-actions">
        <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={cancelWait}>Cancel</button>
        <button type="button" class="gp-btn wait-admit" data-size="sm" disabled={busy || admitting} onclick={() => void admitAndRetry()}>Admit anyway</button>
      </div>
    </div>
  {/if}
</div>

<style>
  .handoff-form{display:flex;flex-direction:column;gap:12px;font-size:var(--text-xs);min-width:0}
  .controls{display:flex;flex-direction:column;gap:12px;min-width:0}
  .controls.is-waiting{opacity:.6}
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
  .discard{margin-left:6px}
  .wait-banner{display:flex;flex-direction:column;gap:8px;padding:8px 10px 8px 12px;border-left:2px solid rgb(var(--c-warn));border-radius:0 var(--gp-r-sm) var(--gp-r-sm) 0;background:rgb(var(--c-warn) / .1)}
  .wait-copy{margin:0;font-size:var(--text-xs);color:rgb(var(--c-text));line-height:1.45;font-variant-numeric:tabular-nums}
  .wait-timer{font-variant-numeric:tabular-nums}
  .wait-actions{display:flex;align-items:center;gap:8px;flex-wrap:wrap}
  .wait-admit{border-color:rgb(var(--c-warn) / .35);background:rgb(var(--c-warn) / .15);color:rgb(var(--c-warn))}
  .wait-admit:hover:not(:disabled){border-color:rgb(var(--c-warn) / .65);background:rgb(var(--c-warn) / .24)}
</style>
