<script lang="ts">
  /**
   * One Manvi section for the task sheet and Quick Enhance.
   * Model choice lives in Local model servers; this surface only summarizes it.
   */
  import { onMount, untrack, type Snippet } from "svelte";
  import { Sparkles } from "@lucide/svelte";
  import { get } from "svelte/store";
  import {
    automaticUpdates,
    enhancementConfiguration,
    ACTIVE_ENHANCEMENT_STATES,
    getEnhancement,
    latestEnhancement,
    listEnhancements,
    LIVE_ENHANCEMENT_STATES,
    newID,
    type Enhancement,
    type EnhancementConfiguration,
    type EnhancementField,
    type LockableField,
    type EnhancementMutation,
    type EnhancementSummary,
    type Task,
  } from "../workbench/client";
  import {
    acceptEnhancementInput,
    assistEngineName,
    draftingKind,
    draftingVerb,
    enhancementApplyBlock,
    enhancementOptionLabel,
    runAppleEnhancement,
    startQuickEnhance,
    DEFAULT_ASSIST_ENGINE,
    ENHANCEMENT_STATE_LABELS,
    EnhancementAction,
    appendedHistory,
    enhancementMoved,
    liveEnhancement,
    refreshedHistory,
    type AssistEngine,
  } from "../workbench/taskEnhance";
  import { timestampFormat } from "../ui/timestampFormat";
  import {
    appleBadge,
    appleContext,
    appleGate,
    appleIntelligenceStatus,
    appleReady,
    type AppleIntelligenceStatus,
  } from "../ai/appleIntelligence";
  import { bounded } from "../workbench/taskActions";
  import { canAskManvi, suggestionDiffers } from "../workbench/taskCompose";
  import { canQuickEnhance } from "../workbench/taskOrganize";
  import {
    describeSelection,
    effectiveSelection,
    explainEnhancementFailure,
    selectionWire,
  } from "../workbench/taskModel";
  import { harnessStore } from "../stores/harnessStore";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import { bindForegroundChanges, readBackgroundDocument } from "../runtime/foreground";
  import { manviFocusHint } from "../ui/manviFocus";
  import { openManviFocus } from "../ui/openManviFocus";
  import { askConfirm } from "../stores/modalStore";
  import SettingToggle from "./SettingToggle.svelte";
  import Checkbox from "./Checkbox.svelte";
  import { describeFailure } from "../ui/copy/describeFailure";

  let {
    task,
    notes = "",
    onNotes = (_value: string) => {},
    title = $bindable(""),
    description = $bindable(""),
    repositoryIds = [],
    repositoryNames = [],
    lockedFields = $bindable<LockableField[]>([]),
    prepareTask = async (): Promise<Task | null> => task,
    onApplied,
    onBusy,
    disabled = false,
    dirty = false,
    active = true,
    quick = false,
    compose = false,
    startRequest = 0,
    onFlash = (_fields: EnhancementField[]) => {},
    onReview = (_ready: boolean) => {},
    onEngine = (_name: string) => {},
    onStatus = (_status: { state: string | null; uncertain: boolean }) => {},
    onEditing = (_editing: boolean) => {},
    onFillNotes,
    notesExtra,
  }: {
    task: Task | null;
    notes?: string;
    onNotes?: (value: string) => void;
    title?: string;
    description?: string;
    repositoryIds?: readonly string[];
    /**
     * Repository names, for the on-device model's context line.
     *
     * Names, never ids: "GitPulse" tells a model something, and "repo-0" is
     * noise that a model asked to be specific will happily build a sentence
     * around. A caller that has no names passes none and the line is omitted.
     */
    repositoryNames?: readonly string[];
    lockedFields?: LockableField[];
    prepareTask?: () => Promise<Task | null>;
    onApplied: (task: Task) => void;
    onBusy: (busy: boolean) => void;
    disabled?: boolean;
    dirty?: boolean;
    active?: boolean;
    quick?: boolean;
    /**
     * Draft copy: "What do you need?" A saved task passes false so this
     * section reads as improving an existing record, not composing a new one.
     */
    compose?: boolean;
    startRequest?: number;
    /** Fields just accepted, so the sheet can flash the ones that changed. */
    onFlash?: (fields: EnhancementField[]) => void;
    /** A suggestion is ready to review, so the sheet can mark the Task tab. */
    onReview?: (ready: boolean) => void;
    /**
     * Which engine the ask button would actually use, by display name.
     *
     * The picker lives here, but the sheet around this section writes about
     * the same engine — placeholders, and the message that refuses a shortcut
     * mid-generation. It reads the name from here rather than deriving its
     * own, so the two cannot disagree about which one is running.
     */
    onEngine?: (name: string) => void;
    /** Current proposal state and uncertain flag, so the sheet can latch open or show folded status. */
    onStatus?: (status: { state: string | null; uncertain: boolean }) => void;
    /**
     * The reader has unsaved edits to a suggestion.
     *
     * Reported apart from `onBusy`, which also covers editing because the
     * task fields lock while a suggestion is being revised. A host that read
     * only `onBusy` could not tell "wait for the model" from "these edits will
     * be lost", so leaving the task refused silently in both cases; this is
     * what lets it ask instead.
     */
    onEditing?: (editing: boolean) => void;
    /**
     * Cmd+Enter in the notes when no model can draft yet: the host fills its
     * fields from the notes instead, and returns whether it did. Without it the
     * shortcut only reported that the model was not ready, though the notes
     * could already be turned into the task.
     */
    onFillNotes?: () => boolean;
    /** Drawn directly under the notes box: the sheet's live preview of what saving the notes writes. */
    notesExtra?: Snippet;
  } = $props();

  const labels = ENHANCEMENT_STATE_LABELS;
  /** Two of these mount at once (the sheet and Quick Enhance), so ids collide. */
  const uid = $props.id();

  /**
   * The id the picker is displaying.
   *
   * Kept apart from `proposal.id` on purpose. A `<select>` shows whatever the
   * reader just chose the instant they choose it, while loading that proposal
   * is a round trip that can fail or be superseded. Without its own state the
   * control would sit there naming a revision the review below is not
   * rendering — the same shape of lie as a drawer that hid the review
   * entirely. On failure it snaps back to whatever is actually on screen.
   */
  let selectedId = $state("");
  /** True only between a reader's pick and the proposal landing. */
  let selectPending = $state(false);
  let configuration = $state<EnhancementConfiguration | null>(null);
  let configurationError = $state<string | null>(null);
  let proposal = $state<Enhancement | null>(null);
  let requested = $state<EnhancementField[]>(["title", "description"]);
  let selected = $state<EnhancementField[]>([]);
  let entries = $state<EnhancementSummary[]>([]);
  let total = $state(0);
  let cursor = $state<string | null>(null);
  /** Pages read past the first to reach the active attempt: 300 attempts at thirty a page. */
  const MAX_HISTORY_CATCH_UP = 10;
  /** Whether Load more has run, so a refresh keeps the older pages (`refreshedHistory`). */
  let pagedPastFirst = false;
  /** The newest live or ready attempt, from a filtered read across every page. */
  let latestActive = $state<EnhancementSummary | null>(null);
  /** Set once the reader chooses from the picker; until then the review follows `latestActive`. */
  let readerPicked = false;
  let historyLoading = $state(false);
  let busy = $state(false);
  let preparing = $state(false);
  let error = $state("");
  let note = $state("");
  let now = $state(Date.now() / 1000);
  let disposed = false;
  let polling = false;
  let epoch = 0;
  let lastStart = 0;
  let editing = $state(false);
  let chooseFields = $state(false);
  let revisionDraft = $state<Partial<Record<EnhancementField, string>>>({});
  let selecting = 0;
  let needsReconcile = $state(false);
  let configPending = $state(false);
  /** The configuration read currently in flight, shared by every caller. */
  let configLoad: Promise<void> | null = null;
  let flash = $state<EnhancementField[]>([]);
  let flashTimer: ReturnType<typeof setTimeout> | undefined;
  let visible = $state(!readBackgroundDocument());
  /**
   * Which engine writes the text.
   *
   * Not a preference that survives the sheet: the two engines fail in
   * different ways and on different machines, and a remembered choice would
   * mean a reader who once tried Apple Intelligence on a Mac that later turned
   * it off finds a disabled button with no idea why. `engine` falls back to
   * Manvi the moment Apple stops being available.
   */
  let requestedEngine = $state<AssistEngine>(DEFAULT_ASSIST_ENGINE);
  let apple = $state<AppleIntelligenceStatus | null>(null);

  // Re-subscribe so preferred / ai.selected updates re-render.
  let harnessTick = $state(0);
  const liveSelection = $derived.by(() => {
    Array.of(harnessTick);
    return effectiveSelection(get(harnessStore));
  });
  const action = new EnhancementAction(undefined, () => liveSelection);
  const acting = $derived(busy || needsReconcile || preparing);
  const controlsLocked = $derived(acting || editing);
  /**
   * Keep the picker pointing at whatever the review is rendering.
   *
   * `proposal` is replaced by five other paths besides the picker — accepting,
   * undoing, dismissing, editing, polling and the expiry reset. Syncing at
   * each of those is five chances to forget one and leave the control naming a
   * revision that is no longer on screen; this is the one place that answers
   * it. `choose` sets `selectPending` so an in-flight pick is not overwritten
   * by the proposal it is replacing.
   */
  $effect(() => {
    const id = proposal?.id ?? "";
    if (!selectPending) selectedId = id;
  });
  /** Newest first, so the ordinal counts up from the task's first attempt. */
  const historyOptions = $derived(
    entries.map((entry, index) => ({
      id: entry.id,
      label: enhancementOptionLabel(entry, {
        ordinal: Math.max(1, total - index),
        when: $timestampFormat.text(entry.created_at),
      }),
    })),
  );
  /** Why the selected proposal cannot be applied here, or "" when it can. */
  const applyBlock = $derived(enhancementApplyBlock(proposal, task));
  const liveAttempt = $derived(
    liveEnhancement(proposal, now) ||
      liveEnhancement(latestActive, now) ||
      entries.some((entry) => liveEnhancement(entry, now)),
  );
  const stale = $derived(Boolean(proposal && task && proposal.source_revision !== task.revision));
  const ready = $derived(proposal?.state === "ready");
  /**
   * Why accepting is refused right now, or "" when it is allowed.
   *
   * A disabled button with no reason beside it is a refusal the reader cannot
   * act on, so the review prints this instead of only greying out.
   */
  const acceptBlock = $derived(
    dirty
      ? "Save or discard your edits before accepting a suggestion."
      : stale
        ? "This suggestion is for an older task revision. Ask again to apply it."
        : "",
  );
  const gate = $derived(canAskManvi({ title, description, repository_ids: repositoryIds }, notes));
  const manviGate = $derived(
    canQuickEnhance({ locked_fields: lockedFields }, configuration, configurationError),
  );
  const available = $derived(requested.filter((field) => !lockedFields.includes(field)));
  // Offered only where it could ever work: a build with the bridge linked in.
  // A picker whose second option is permanently "not in this build" teaches
  // the reader to ignore the picker.
  const appleOffered = $derived(Boolean(apple?.compiled));
  const engine = $derived<AssistEngine>(
    requestedEngine === "apple" && appleReady(apple) ? "apple" : DEFAULT_ASSIST_ENGINE,
  );
  const engineName = $derived(assistEngineName(engine));
  const appleRequest = $derived({
    fields: available as string[],
    notes,
    title,
    description,
    context: appleContext({
      kind: task?.kind,
      repositories: [...repositoryNames],
      labels: task?.labels ?? [],
    }),
  });
  const appleAsk = $derived(appleGate(apple, appleRequest));
  // One derivation: the verb below and the `kind` the request carries are the
  // same value rendered two ways, so the button cannot promise an operation
  // other than the one that runs.
  const askKind = $derived(draftingKind({ notes, title, description }));
  const askLabel = $derived(
    busy || preparing
      ? quick
        ? "Enhancing…"
        : `Asking ${engineName}…`
      : `${draftingVerb(askKind, quick)} with ${engineName}`,
  );
  const selectionSummary = $derived(liveSelection ? describeSelection(liveSelection) : "");
  const confirmedModel = $derived(
    configuration?.model_source === "env" && configuration.model.trim()
      ? liveSelection
        ? describeSelection({ ...liveSelection, model: configuration.model })
        : `${configuration.provider} / ${configuration.model}`
      : selectionSummary,
  );
  const manviReady = $derived(
    !configPending &&
      Boolean(liveSelection) &&
      Boolean(configuration?.provider.trim() && configuration?.model.trim()) &&
      !configurationError,
  );
  const fieldReason = $derived(
    lockedFields.includes("title") && lockedFields.includes("description")
      ? "Title and description are locked"
      : available.length === 0
        ? "Choose title, description, or both"
        : !liveSelection
          ? "Pick a local model in Local model servers"
          : !manviReady
            ? (configurationError ?? "Manvi has no provider and model selected.")
            : !manviGate.ok
              ? manviGate.reason
              : undefined,
  );
  const askDisabled = $derived(
    engine === "apple"
      ? disabled ||
          acting ||
          liveAttempt ||
          available.length === 0 ||
          Boolean(gate) ||
          !appleAsk.ok ||
          !manviGate.ok
      : disabled ||
          acting ||
          liveAttempt ||
          configPending ||
          available.length === 0 ||
          Boolean(gate) ||
          !manviReady ||
          !manviGate.ok,
  );
  /**
   * No model is there to draft with: Manvi has no provider and model (its
   * configuration read, and empty or failed), or the on-device model reported
   * itself unavailable. Narrower than `askDisabled`, which also covers a
   * reader who unticked every field or an attempt already running — those are
   * choices or waits, not a missing model, and Cmd+Enter keeps refusing them.
   * Not `!appleAsk.ok`: that is also false for the input (no field chosen,
   * notes too long), which is the same choice the Manvi side refuses.
   */
  const noModel = $derived(
    !disabled &&
      !acting &&
      !liveAttempt &&
      (engine === "apple"
        ? apple !== null && apple.state !== "available"
        : !configPending && !manviReady),
  );
  const revisionDirty = $derived(
    proposal?.fields.some((field) => revisionDraft[field] !== proposal?.proposed[field]) ?? false,
  );
  const failureAdvice = $derived(
    proposal?.failure ? explainEnhancementFailure(proposal.failure) : null,
  );
  const expiredLive = $derived(
    Boolean(proposal && liveEnhancement(proposal, now) && now >= proposal.expires_at),
  );

  /** "Couldn't <verb> <object>. <Reason>." for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function toggleField(field: EnhancementField, on: boolean) {
    if (acting || disabled || lockedFields.includes(field)) return;
    requested = on
      ? [...new Set([...requested, field])]
      : requested.filter((value) => value !== field);
  }
  function setLock(field: EnhancementField, on: boolean) {
    if (acting || disabled) return;
    lockedFields = on
      ? [...new Set([...lockedFields, field])]
      : lockedFields.filter((value) => value !== field);
  }
  function toggleSelected(field: EnhancementField, checked: boolean) {
    selected = checked
      ? [...new Set([...selected, field])]
      : selected.filter((value) => value !== field);
  }

  onMount(() => {
    const unsub = harnessStore.subscribe(() => {
      harnessTick += 1;
    });
    const update = () => {
      visible = !readBackgroundDocument();
      now = Date.now() / 1000;
    };
    update();
    const unbindForeground = bindForegroundChanges(
      document,
      typeof window === "undefined" ? null : window,
      update,
    );
    void loadConfig();
    void appleIntelligenceStatus().then((status) => {
      if (!disposed) apple = status;
    });
    if (task) void history();
    const stopClock = createAdaptiveTimer(() => {
      now = Date.now() / 1000;
    }, 1000);
    return () => {
      disposed = true;
      unsub();
      selecting++;
      unbindForeground();
      stopClock();
      if (flashTimer) clearTimeout(flashTimer);
    };
  });

  $effect(() => {
    onBusy(controlsLocked);
  });
  $effect(() => {
    onEditing(editing);
  });
  $effect(() => {
    onEngine(engineName);
  });
  $effect(() => {
    onFlash([...flash]);
  });
  // Whether something is waiting to be reviewed. The sheet draws a dot on the
  // Task tab from this, so a reader sitting on Agent knows to come back.
  $effect(() => {
    onReview(ready);
  });
  $effect(() => {
    onStatus({ state: proposal?.state ?? null, uncertain: needsReconcile });
  });
  $effect(() => {
    // Configuration belongs to the shared model selection. A picker change
    // must recover this editor without closing it or losing the draft.
    // A string, not the object: `liveSelection` is rebuilt on every store
    // tick, and only a change of provider, endpoint or model should reload.
    void (liveSelection ? JSON.stringify(selectionWire(liveSelection)) : "");
    untrack(() => {
      void loadConfig();
    });
  });
  $effect(() => {
    if (quick && active)
      untrack(() => {
        if (!startRequest) {
          void loadConfig();
          void history();
        }
      });
  });
  $effect(() => {
    // `disabled` is part of the condition, not just of `startEnhancement`'s own
    // guard: that guard returns silently, so a run that cannot act would still
    // consume the request and the draft would never start. Reading it here
    // leaves the request pending until the surface can honour it. No caller
    // reaches this disabled today — the one sheet that passes `startRequest`
    // only renders this component once its task has loaded — so this is the
    // seam being closed, not a bug being patched.
    if (active && !disabled && startRequest > lastStart) {
      lastStart = startRequest;
      untrack(() => {
        void startEnhancement();
      });
    }
  });
  $effect(() => {
    const worker = $automaticUpdates.status;
    if (active && visible && !acting && !editing && worker && task)
      untrack(() => {
        void history();
      });
  });
  $effect(() => {
    if (!active || !proposal || !liveEnhancement(proposal)) return;
    const id = proposal.id;
    return createAdaptiveTimer(() => {
      void poll(id);
    }, 1000);
  });
  // A live attempt the review is not on — the reader picked an older one —
  // is still followed, through the history read, so the picker's states and
  // the one-live-attempt guard stay true while it runs.
  $effect(() => {
    if (
      !active ||
      !visible ||
      !latestActive ||
      !liveEnhancement(latestActive) ||
      latestActive.id === proposal?.id
    )
      return;
    const id = latestActive.id;
    return createAdaptiveTimer(() => {
      if (!acting && !editing) void follow(id);
    }, 2000);
  });
  /**
   * Read the model configuration, sharing one request between callers.
   *
   * Two things ask for this at once whenever a surface opens to start work
   * straight away: the selection effect on mount, and `startEnhancement`.
   * The old guard simply *returned* for the second caller, which is the wrong
   * answer to "is it loaded?" — it reported done while the request was still
   * in flight, so an auto-start read `configuration` as null and silently did
   * nothing. Awaiting the same promise keeps the single request and gives
   * every caller the real answer.
   */
  function loadConfig(): Promise<void> {
    // `busy || needsReconcile`, not `acting`. `acting` also covers
    // `preparing`, which `startEnhancement` sets *around its own call to this
    // function* — so the guard refused the one caller that most needs an
    // answer, and the auto-start could never read a configuration. What the
    // guard is actually for is not re-reading while a mutation is in flight or
    // unreconciled, and those are the two flags that say so.
    if (busy || needsReconcile || disabled) return Promise.resolve();
    configLoad ??= (async () => {
      // Coalesce rapid selection changes into one follow-up request rather
      // than one per keystroke, and bound it: a selection that somehow never
      // settles must not spin this forever.
      for (let attempt = 0; attempt < 4; attempt++) {
        const key = await readConfig();
        if (disposed || key === JSON.stringify(liveSelection)) return;
      }
    })().finally(() => {
      configLoad = null;
    });
    return configLoad;
  }
  async function readConfig(): Promise<string> {
    const selectionKey = JSON.stringify(liveSelection);
    configPending = true;
    try {
      const config = await bounded(enhancementConfiguration(liveSelection));
      if (disposed || selectionKey !== JSON.stringify(liveSelection)) return selectionKey;
      configuration = config;
      configurationError = null;
    } catch (cause) {
      if (!disposed && selectionKey === JSON.stringify(liveSelection))
        configurationError = failure("read", "the Manvi configuration", cause);
    } finally {
      if (!disposed) configPending = false;
    }
    return selectionKey;
  }

  async function history(append = false) {
    if (!task || historyLoading || editing) return;
    historyLoading = true;
    try {
      const id = task.id;
      // The page and the newest active attempt are read together: the page
      // is what the picker lists, and the active attempt is what the review
      // should be on when the reader has not picked one, wherever it sits.
      const [result, active] = await Promise.all([
        bounded(listEnhancements(id, append ? (cursor ?? undefined) : undefined)),
        append
          ? Promise.resolve(latestActive)
          : bounded(latestEnhancement(id, ACTIVE_ENHANCEMENT_STATES)),
      ]);
      if (disposed) return;
      const loaded = { entries, cursor, extended: pagedPastFirst };
      let next = append ? appendedHistory(loaded, result) : refreshedHistory(loaded, result);
      // The picker must be able to name the attempt the review is on, so the
      // pages down to an older active attempt are loaded — bounded, and the
      // count line below still says how many of the total are listed.
      for (
        let pages = 0;
        active &&
        next.cursor &&
        pages < MAX_HISTORY_CATCH_UP &&
        !next.entries.some((entry) => entry.id === active.id);
        pages++
      ) {
        next = appendedHistory(next, await bounded(listEnhancements(id, next.cursor)));
        if (disposed) return;
      }
      entries = next.entries;
      cursor = next.cursor;
      pagedPastFirst = next.extended;
      total = result.total;
      latestActive = active;
      const wanted = active?.id ?? result.items[0]?.id;
      // Follow the newest active attempt until the reader picks one: an older
      // review on screen must not hide a run that started since.
      if (
        wanted &&
        (!proposal || (!readerPicked && proposal.id !== wanted && !liveEnhancement(proposal)))
      )
        await choose(wanted);
    } catch (cause) {
      if (!disposed) error = failure("read", "the suggestions", cause);
    } finally {
      if (!disposed) historyLoading = false;
    }
  }

  async function pick(id: string) {
    readerPicked = true;
    await choose(id);
  }

  async function choose(id: string) {
    // The picker is disabled while locked, so this guard is now only reached
    // from `history()`'s auto-select. It stays because a swap mid-mutation
    // would strand the receipt the action is holding.
    if (editing || acting) {
      selectedId = proposal?.id ?? "";
      return;
    }
    const ticket = ++selecting;
    selectedId = id;
    selectPending = true;
    try {
      const next = await bounded(getEnhancement(id));
      if (disposed || ticket !== selecting) return;
      proposal = next;
      selected = next.fields.filter((field) => !lockedFields.includes(field));
      error = "";
    } catch (cause) {
      if (disposed || ticket !== selecting) return;
      error = failure("open", "the suggestion", cause);
    } finally {
      // Snap back to the revision actually on screen. A picker still naming an
      // entry it failed to load is the same lie as a review that never
      // changed: the control would say one thing and the diff below another.
      if (!disposed && ticket === selecting) {
        selectPending = false;
        selectedId = proposal?.id ?? "";
      }
    }
  }

  async function poll(id: string) {
    if (polling || acting || disposed || !active || readBackgroundDocument()) return;
    polling = true;
    const ticket = epoch;
    try {
      const next = await bounded(getEnhancement(id));
      if (
        disposed ||
        ticket !== epoch ||
        acting ||
        proposal?.id !== id ||
        next.revision < (proposal?.revision ?? 0)
      )
        return;
      error = "";
      // Nothing moved: keep the object on screen and skip the history read.
      if (!enhancementMoved(proposal, next)) return;
      proposal = next;
      if (task) void history();
    } catch (cause) {
      if (!disposed && ticket === epoch) error = failure("refresh", "the suggestion status", cause);
    } finally {
      polling = false;
    }
  }

  /**
   * Follows a live attempt the review is not on. One read of that attempt
   * per tick; the history (two reads) only when it moved.
   */
  async function follow(id: string) {
    if (polling || acting || disposed || !active || readBackgroundDocument()) return;
    polling = true;
    try {
      const next = await bounded(getEnhancement(id));
      if (disposed || latestActive?.id !== id || !enhancementMoved(latestActive, next)) return;
      void history();
    } catch {
      // Fall back to the read this tick used to make; it reports its own failure.
      if (!disposed) void history();
    } finally {
      polling = false;
    }
  }

  async function retry() {
    const pending = action.pending;
    if (!pending || busy || disabled) return;
    busy = true;
    epoch++;
    error = "";
    try {
      const result = await action.run(pending.method, pending.input, pending.taskID);
      if (disposed) return;
      proposal = result.proposal;
      if (result.task) onApplied(result.task);
      note = "Enhancement action confirmed.";
      if (task) await history();
    } catch (cause) {
      if (!disposed) error = failure("confirm", "the action", cause);
    } finally {
      if (!disposed) {
        needsReconcile = action.pending !== null;
        busy = false;
      }
    }
  }

  async function startEnhancement() {
    if (preparing || disabled || acting || editing) return;
    preparing = true;
    let readyConfig = false;
    try {
      await loadConfig();
      if (task) await history();
      readyConfig = Boolean(configuration && !configurationError);
    } finally {
      preparing = false;
    }
    if (readyConfig && !disposed && active && !disabled && !liveAttempt) void generate();
  }

  async function generate() {
    if (askDisabled && !quick) {
      error =
        gate ??
        (engine === "apple" ? appleAsk.reason : fieldReason) ??
        (liveAttempt
          ? "A suggestion is already in progress."
          : `${engineName} cannot draft this task yet.`);
      return;
    }
    if (quick && (liveAttempt || disabled || controlsLocked || !available.length || !task)) return;
    if (quick && engine !== "apple" && !manviReady) return;
    busy = true;
    epoch++;
    error = "";
    note = "";
    // Read before the draft is saved: saving consumes the notes into the
    // fields, which would turn an "extract from notes" request into an
    // "improve" with nothing in it — not what the button promised.
    const asked = { kind: askKind, notes };
    try {
      const saved = quick ? task : await prepareTask();
      if (disposed) return;
      if (!saved) {
        if (!error) error = gate ?? `Couldn't save a draft for ${engineName}.`;
        return;
      }
      if (engine !== "apple") {
        if (!configuration) {
          error = configurationError ?? "Couldn't read the Manvi configuration.";
          return;
        }
        if (!liveSelection) {
          error = "Pick a local model in Local model servers.";
          return;
        }
      }
      // Both engines share the store's "one live attempt per task" rule, so
      // this check belongs to neither of them in particular.
      const existing = await bounded(latestEnhancement(saved.id, LIVE_ENHANCEMENT_STATES));
      if (disposed) return;
      // The filter is the store's states, not its clock: a pending proposal past its expiry no longer counts.
      if (existing && liveEnhancement(existing)) {
        const current = await bounded(getEnhancement(existing.id));
        if (!disposed) {
          proposal = current;
          note = "A suggestion is already in progress.";
          await history();
        }
        return;
      }
      const result =
        engine === "apple"
          ? await runAppleEnhancement(saved, available, {
              kind: asked.kind,
              notes: asked.notes,
              title,
              description,
              context: appleContext({
                kind: saved.kind,
                repositories: [...repositoryNames],
                labels: saved.labels,
              }),
            })
          : (await startQuickEnhance(saved, available, configuration!, action)).proposal;
      if (disposed) return;
      proposal = result;
      selected = result.fields.filter((field) => !lockedFields.includes(field));
      const changed =
        result.state === "ready" &&
        (suggestionDiffers(title, result.proposed.title ?? "") ||
          suggestionDiffers(description, result.proposed.description ?? ""));
      note =
        result.state === "ready"
          ? changed
            ? "Ready to review below."
            : `${engineName} kept your wording.`
          : `${engineName} is drafting title and description.`;
      await history();
    } catch (cause) {
      if (!disposed) error = failure("draft", "the suggestion", cause);
    } finally {
      if (!disposed) {
        needsReconcile = action.pending !== null;
        busy = false;
      }
    }
  }

  function editSuggestion() {
    if (!proposal || proposal.state !== "ready" || disabled || acting) return;
    selecting++;
    revisionDraft = { ...proposal.proposed };
    editing = true;
  }

  async function saveSuggestion() {
    if (!proposal || !revisionDirty) return;
    const input: Record<string, unknown> = {
      id: proposal.id,
      request_id: newID(),
      expected_revision: proposal.revision,
    };
    for (const field of proposal.fields) {
      if (revisionDraft[field] !== proposal.proposed[field]) input[field] = revisionDraft[field];
    }
    await mutate("enhancements.revise", input);
  }

  async function mutate(method: EnhancementMutation, input: Record<string, unknown>) {
    if (busy || disabled || !task) return;
    selecting++;
    busy = true;
    error = "";
    note = "";
    try {
      const result = await action.run(method, input, task.id);
      if (disposed) return;
      selecting++;
      proposal = result.proposal;
      selected = proposal.fields.filter((field) => !lockedFields.includes(field));
      if (method === "enhancements.revise") {
        editing = false;
        revisionDraft = {};
      }
      if (result.task) onApplied(result.task);
      needsReconcile = false;
      if (method === "enhancements.accept") {
        // What the store says was accepted, not what was asked for: the flash
        // is a claim about fields that actually changed, so it reads the
        // result rather than the request.
        const changed = proposal.accepted_fields.filter(
          (field) => field === "title" || field === "description",
        );
        note =
          changed.length === 1
            ? `Saved the suggested ${changed[0]}.`
            : changed.length
              ? "Saved the suggested title and description."
              : labels[proposal.state];
        flash = [...changed];
        if (flashTimer) clearTimeout(flashTimer);
        flashTimer = setTimeout(() => {
          flash = [];
        }, 1600);
      } else {
        note =
          method === "enhancements.revise"
            ? "Suggestion saved. The task has not changed."
            : labels[proposal.state];
      }
      await history();
    } catch (cause) {
      if (!disposed) {
        error = failure(
          method === "enhancements.accept"
            ? "apply"
            : method === "enhancements.undo"
              ? "undo"
              : "update",
          "the suggestion",
          cause,
        );
        needsReconcile = action.pending !== null;
      }
    } finally {
      if (!disposed) busy = false;
    }
  }

  async function act(method: EnhancementMutation) {
    if (!proposal || !task) return;
    const input: Record<string, unknown> = {
      id: proposal.id,
      request_id: newID(),
      expected_revision: proposal.revision,
    };
    if (method === "enhancements.accept" || method === "enhancements.undo")
      input.expected_task_revision = task.revision;
    if (method === "enhancements.accept") {
      const accepted = acceptEnhancementInput(proposal, task, selected, String(input.request_id));
      if (!accepted) {
        error = "This suggestion no longer matches the saved task. Request a fresh suggestion.";
        return;
      }
      Object.assign(input, accepted);
    }
    if (method === "enhancements.recover") {
      if (
        !(await askConfirm({
          title: "Release this expired run?",
          message: "Its provider outcome is unknown. Starting again may make another model call.",
          confirmLabel: "Release",
          cancelLabel: "Keep waiting",
          destructive: true,
        }))
      )
        return;
      input.worker_id = proposal.worker_id;
      input.acknowledge_uncertain = true;
    }
    void mutate(method, input);
  }

  function clearExpired() {
    if (!proposal) return;
    epoch++;
    proposal = null;
    note = "Suggestion request expired; start again.";
  }
</script>

<section class="manvi-assist" class:quick aria-label="Manvi task assist">
  {#if !quick}
    <div class="assist-head">
      <Sparkles size={13} class="text-accent shrink-0" />
      <div class="min-w-0">
        <p class="assist-title">{compose ? "What do you need?" : "Improve this task"}</p>
        <p class="assist-hint">
          {compose
            ? `Paste what you know. Saving turns it into the fields below, or ask ${engineName} to draft them.`
            : "Ask for a better title and description, or paste notes to rewrite them."}
        </p>
      </div>
    </div>
    <label class="notes-label">
      <span class="sr-only">{compose ? "What do you need?" : "Improve this task"}</span>
      <textarea
        class="gp-field-multi"
        value={notes}
        maxlength="65536"
        rows="4"
        placeholder="Paste a rough idea, reproduction steps, or what you already know."
        disabled={disabled || acting}
        oninput={(event) => onNotes(event.currentTarget.value)}
        onkeydown={(event) => {
          if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
            event.preventDefault();
            if (noModel && onFillNotes?.()) return;
            void generate();
          }
        }}></textarea>
    </label>
    <!-- What the notes will write, drawn by the sheet, which owns the save.
         It sits under the box it describes, above the model controls. -->
    {@render notesExtra?.()}
  {/if}

  {#if appleOffered}
    <div
      class="gp-segmented engine-picks"
      role="group"
      aria-label="Which model writes this"
      data-testid="task-assist-engine"
    >
      <button
        type="button"
        class="gp-seg-btn"
        data-active={engine === "manvi"}
        aria-pressed={engine === "manvi"}
        disabled={disabled || acting}
        onclick={() => {
          requestedEngine = "manvi";
        }}
      >
        {assistEngineName("manvi")}
      </button>
      <button
        type="button"
        class="gp-seg-btn"
        data-active={engine === "apple"}
        aria-pressed={engine === "apple"}
        disabled={disabled || acting || !appleReady(apple)}
        title={apple?.detail ?? ""}
        onclick={() => {
          requestedEngine = "apple";
        }}
      >
        {assistEngineName("apple")}<span class="engine-badge">{appleBadge(apple)}</span>
      </button>
    </div>
  {/if}

  {#if engine === "apple"}
    <p class="meta">{apple?.detail ?? "Runs on this device; the text never leaves it."}</p>
  {:else}
    <div class="model-row">
      {#if confirmedModel}
        <p class="meta">Using {confirmedModel}</p>
      {:else}
        <p class="warn text-warn">Pick a local model in Local model servers</p>
      {/if}
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        data-testid="manvi-change-model"
        title={manviFocusHint("model")}
        onclick={() => openManviFocus("model")}
      >
        Change
      </button>
    </div>
    {#if configurationError}
      <div class="gp-notice" data-tone="unknown" role="status">
        <span class="min-w-0 flex-1">{configurationError}</span>
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={configPending || acting || disabled}
          onclick={() => void loadConfig()}
        >
          Try again
        </button>
      </div>
    {/if}
  {/if}
  {#if appleOffered && requestedEngine === "apple" && !appleReady(apple)}
    <p class="warn" role="status">{apple?.detail}</p>
  {/if}

  <div class="locks">
    <SettingToggle
      label="Keep title"
      checked={lockedFields.includes("title")}
      disabled={disabled || acting}
      onchange={(next) => setLock("title", next)}
    />
    <SettingToggle
      label="Keep description"
      checked={lockedFields.includes("description")}
      disabled={disabled || acting}
      onchange={(next) => setLock("description", next)}
    />
  </div>

  <div class="gp-segmented field-picks" role="group" aria-label="Fields {engineName} may change">
    <button
      type="button"
      class="gp-seg-btn"
      data-active={available.includes("title")}
      aria-pressed={available.includes("title")}
      disabled={disabled || acting || lockedFields.includes("title")}
      title={lockedFields.includes("title")
        ? "Title is locked against enhancement"
        : "Include title"}
      onclick={() => toggleField("title", !available.includes("title"))}
    >
      Title
    </button>
    <button
      type="button"
      class="gp-seg-btn"
      data-active={available.includes("description")}
      aria-pressed={available.includes("description")}
      disabled={disabled || acting || lockedFields.includes("description")}
      title={lockedFields.includes("description")
        ? "Description is locked against enhancement"
        : "Include description"}
      onclick={() => toggleField("description", !available.includes("description"))}
    >
      Description
    </button>
  </div>

  {#if gate && (notes.trim() || title.trim() || task)}<p class="meta">{gate}</p>{/if}
  {#if !manviGate.ok && (manviReady || engine === "apple") && !gate}<p class="warn">
      {manviGate.reason}
    </p>{/if}
  {#if engine === "apple" && !appleAsk.ok && !gate && appleReady(apple)}<p class="warn">
      {appleAsk.reason}
    </p>{/if}

  <button
    type="button"
    class="gp-btn ask"
    data-variant="primary"
    data-size="md"
    disabled={askDisabled}
    title={gate ?? (engine === "apple" ? appleAsk.reason : fieldReason)}
    onclick={() => void generate()}
  >
    <Sparkles size={12} />
    {askLabel}
  </button>
  {#if askDisabled && !notes.trim() && !title.trim() && !task && !quick}
    <p class="meta">
      Type a few sentences, then draft. Or fill a title to improve an existing one.
    </p>
  {/if}
  {#if needsReconcile}<div class="gp-notice" data-tone="unknown" role="status">
      <span class="min-w-0 flex-1">
        Couldn't confirm the result. Try again with the same action before editing or closing.
      </span><button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        disabled={busy || disabled}
        onclick={() => void retry()}
      >
        Try again
      </button>
    </div>{/if}
  {#if ready && (dirty || stale)}<p class="warn">
      {dirty
        ? "Save or discard your edits before accepting a suggestion."
        : "This suggestion is for an older task revision. Request a fresh suggestion."}
    </p>{/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
  {#if note}<p role="status" class="meta">{note}</p>{/if}
  {#if proposal && liveEnhancement(proposal, now)}
    <p class="meta" role="status">
      {proposal.state === "running"
        ? "Manvi is drafting…"
        : proposal.state === "cancel_requested"
          ? "Waiting for cancellation…"
          : "Waiting to start."}
      {#if expiredLive}
        The deadline passed; termination is unconfirmed.{/if}
    </p>
  {/if}
  {#if proposal?.state === "failed" || proposal?.state === "cancelled" || proposal?.failure}
    <div class="gp-notice" data-tone="danger" role="alert">
      {failureAdvice?.guidance ?? proposal?.failure}
    </div>
    {#if /expired/i.test(proposal?.failure ?? "") || proposal?.state === "failed"}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={acting || disabled}
        onclick={clearExpired}
      >
        Start again
      </button>
    {/if}
  {/if}
  {#if proposal?.rationale && ready}<p class="meta">{proposal.rationale}</p>{/if}

  {#if task}
    <!--
      A dropdown, not a disclosure. The list used to live inside a collapsed
      `<details>`, above a 150px scroller, above a review that was suppressed
      whenever a ready suggestion was already showing beside the fields — so
      the one control that could change which revision was on screen could be
      operated with no visible effect at all.

      Native `<select>` for the same reason `gp-select` keeps one everywhere
      else (app.css): this is a single choice over text, and the platform
      widget already brings type-ahead, Home/End and a popup that scrolls.
    -->
    <div class="history-row">
      <label class="history-label">
        <span class="sr-only">Suggestion</span>
        <select
          class="gp-select"
          data-testid="task-assist-history"
          value={selectedId}
          disabled={controlsLocked || (!entries.length && !selectedId)}
          title={controlsLocked
            ? "Finish the current action before changing suggestions."
            : proposal
              ? $timestampFormat.title(proposal.created_at)
              : ""}
          aria-describedby="assist-history-count-{uid}"
          onchange={(event) => void pick(event.currentTarget.value)}
        >
          {#if historyLoading && !entries.length}
            <option value="">Reading suggestions…</option>
          {:else if !entries.length}
            <option value="">No suggestions yet</option>
          {/if}
          {#each historyOptions as option (option.id)}
            <option value={option.id}>{option.label}</option>
          {/each}
        </select>
      </label>
      <button
        type="button"
        class="gp-btn"
        disabled={historyLoading || controlsLocked}
        onclick={() => history()}
      >
        Refresh
      </button>
      <!-- An `<option>` cannot be a button, so paging is a sibling. The count
           beside it is the store's total, not the page: a picker that looks
           finite must not imply it is complete. -->
      {#if cursor}<button
          type="button"
          class="gp-btn"
          disabled={historyLoading || controlsLocked}
          onclick={() => history(true)}
        >
          Load more
        </button>{/if}
    </div>
    <p id="assist-history-count-{uid}" class="meta">
      {#if selectPending}Reading the suggestion…
      {:else if !entries.length}{historyLoading
          ? "Reading suggestions…"
          : "No suggestions for this task yet."}
      {:else}Showing {entries.length} of {total}{/if}
    </p>

    <!-- Always rendered for whatever the picker selects, in every state.
         Two conditions used to hide it: one suppressed the whole review
         whenever a ready suggestion was showing beside the fields, and one
         moved the accept buttons up to the sheet. Together they meant the one
         control that chooses a revision could be operated with no visible
         effect at all. Acceptance now has exactly one home — this diff — so
         the picker always changes what is on screen. -->
    {#if proposal}
      <article aria-label="Enhancement review">
        <h3>{labels[proposal.state]}</h3>
        <small>
          {proposal.provider} / {proposal.model} · source revision {proposal.source_revision}
        </small>
        {#if applyBlock}<p class="warn" role="status">{applyBlock}</p>{/if}
        <!-- A greyed-out Accept with no reason beside it is a refusal the
               reader cannot act on. -->
        {#if !applyBlock && acceptBlock && proposal.state === "ready"}<p class="warn" role="status">
            {acceptBlock}
          </p>{/if}
        {#if proposal.state === "ready" || proposal.state === "accepted" || proposal.state === "undone"}
          {#each proposal.fields as field, _idx (_idx)}
            <div class="field-review">
              <div
                class="check"
                class:advanced-hidden={quick && !chooseFields}
                oninput={(event) => event.stopPropagation()}
                onchange={(event) => event.stopPropagation()}
              >
                <!-- Both `input` and `change` are stopped, because a checkbox
                       click fires both and the sheet marks the task dirty from
                       either one anywhere inside its form. Which fields a
                       reader intends to accept is not an edit to the task: left
                       to bubble, ticking this box marked the draft unsaved, and
                       the unsaved-edits guard then refused the very acceptance
                       the box was selecting. -->
                <Checkbox
                  label={field === "title" ? "Title" : "Description"}
                  checked={proposal.state === "ready"
                    ? selected.includes(field)
                    : proposal.accepted_fields.includes(field)}
                  disabled={disabled ||
                    controlsLocked ||
                    proposal.state !== "ready" ||
                    lockedFields.includes(field)}
                  onchange={(next) => toggleSelected(field, next)}
                />
              </div>
              {#if quick && !chooseFields}<h4>
                  {field === "title" ? "Title" : "Description"}
                </h4>{/if}
              <details open={!quick}>
                <summary>Original task</summary>
                <pre>{proposal.source[field]}</pre>
              </details>
              {#if proposal.edited_fields.includes(field)}<small>Original suggestion</small>
                <pre>{proposal.original_proposed?.[field]}</pre>{/if}
              <small>
                {proposal.edited_fields.includes(field) ? "Edited suggestion" : "Suggestion"}
              </small>
              <pre class="suggestion">{proposal.proposed[field]}</pre>
              {#if editing}<label
                  oninput={(event) => event.stopPropagation()}
                  onchange={(event) => event.stopPropagation()}
                >
                  Revised {field}<textarea
                    class="gp-field-multi"
                    bind:value={revisionDraft[field]}
                    rows={field === "title" ? 2 : 5}
                    maxlength={field === "title" ? 300 : 65536}
                    disabled={acting || lockedFields.includes(field)}></textarea>
                </label>{/if}
            </div>
          {/each}
        {/if}
        <div class="actions">
          {#if editing}
            <button
              class="gp-btn"
              data-variant="primary"
              data-size="md"
              type="button"
              disabled={acting ||
                !revisionDirty ||
                (proposal.fields.includes("title") && !revisionDraft.title?.trim())}
              onclick={() => void saveSuggestion()}
            >
              Save suggestion edits
            </button>
            <button
              type="button"
              class="gp-btn"
              disabled={acting}
              onclick={() => {
                editing = false;
                revisionDraft = {};
              }}
            >
              Discard suggestion edits
            </button>
          {/if}
          {#if proposal.state === "ready"}
            <!-- Acceptance has exactly one home, and it is here: beside the
                   diff that shows what would change. -->
            <!-- `acceptBlock`, so the refusal and its reason are one
                   expression. The dirty and stale guards used to ride on the
                   sheet's own inline buttons, and moving acceptance here
                   without them would let an accept overwrite unsaved edits —
                   but the sheet also disabled on `acting`, which is transient
                   and has no sentence to show, so that stays with
                   `controlsLocked` where it belongs. -->
            <button
              class="gp-btn"
              data-variant="primary"
              data-size="md"
              type="button"
              disabled={Boolean(acceptBlock) || disabled || controlsLocked || !selected.length}
              onclick={() => act("enhancements.accept")}
            >
              {quick ? "Apply enhancement" : "Accept selected fields"}
            </button>
            {#if quick}<button
                type="button"
                class="gp-btn"
                disabled={disabled || controlsLocked}
                onclick={() => {
                  chooseFields = !chooseFields;
                }}
              >
                {chooseFields ? "Hide field choices" : "Choose fields"}
              </button>{/if}
            <button
              type="button"
              class="gp-btn"
              disabled={disabled || controlsLocked}
              onclick={editSuggestion}
            >
              Edit suggestion
            </button>
          {/if}
          {#if proposal.state === "accepted"}<button
              type="button"
              class="gp-btn"
              disabled={disabled || acting}
              onclick={() => act("enhancements.undo")}
            >
              Undo accepted fields
            </button>{/if}
          {#if proposal.state === "pending" && now < proposal.expires_at}<button
              type="button"
              class="gp-btn"
              disabled={disabled || acting}
              onclick={() => act("enhancements.generate")}
            >
              Start generation
            </button>{/if}
          {#if ["pending", "ready", "failed", "running", "interrupted"].includes(proposal.state)}
            <button
              type="button"
              class="gp-btn"
              disabled={disabled || controlsLocked}
              onclick={() => act("enhancements.dismiss")}
            >
              {proposal.state === "running" ? "Cancel" : "Dismiss"}
            </button>
          {/if}
          {#if ["running", "cancel_requested"].includes(proposal.state) && now >= proposal.expires_at}
            <button
              type="button"
              class="gp-btn"
              disabled={disabled || acting}
              onclick={() => act("enhancements.recover")}
            >
              Resolve uncertain run
            </button>
          {/if}
        </div>
      </article>
    {/if}
  {/if}
</section>

<style>
  .manvi-assist {
    margin: 0 0 16px;
    padding: 12px;
    border: 1px solid var(--gp-edge);
    border-radius: var(--gp-r-lg);
  }
  .manvi-assist.quick {
    margin-top: 8px;
    padding-top: 8px;
    border: 0;
    border-radius: 0;
    padding-left: 0;
    padding-right: 0;
  }
  .assist-head {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    margin-bottom: 8px;
  }
  .assist-title {
    margin: 0;
    font-size: var(--text-xs);
    font-weight: 600;
  }
  .assist-hint,
  .meta {
    margin: 4px 0 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
    line-height: 1.45;
  }
  .notes-label {
    display: block;
    margin: 8px 0;
  }
  pre {
    width: 100%;
    padding: 8px;
    border: 1px solid var(--gp-edge);
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.6);
    color: inherit;
    min-width: 0;
  }
  textarea {
    resize: vertical;
    width: 100%;
    min-width: 0;
  }
  .field-picks {
    margin: 0 0 8px;
  }
  .engine-picks {
    margin: 0 0 8px;
  }
  .engine-badge {
    margin-left: 5px;
    font-size: var(--text-micro);
    opacity: 0.75;
  }
  .ask {
    margin-top: 8px;
  }
  label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin: 12px 0 8px;
    font-size: var(--text-xs);
  }
  .actions,
  .history-row,
  .model-row {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: center;
  }
  .model-row {
    justify-content: space-between;
    margin: 4px 0 8px;
  }
  .locks {
    margin: 4px 0 8px;
  }
  .manvi-assist :global(.gp-notice) {
    margin: 8px 0 0;
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .warn {
    font-size: var(--text-meta);
    margin: 4px 0;
  }
  .history-row {
    margin-top: 12px;
    padding-top: 10px;
  }
  /* The picker takes the row's slack so a long label ellipsises rather than
     pushing Refresh and Load more onto their own line. */
  .history-label {
    flex: 1;
    min-width: 8rem;
    margin: 0;
  }
  .history-label select {
    width: 100%;
  }
  .field-review {
    margin: 12px 0;
  }
  .check {
    margin: 0;
  }
  .advanced-hidden {
    display: none;
  }
  h3 {
    font-size: var(--text-sm);
    font-weight: 600;
    margin: 14px 0 4px;
  }
  h4 {
    font-size: var(--text-xs);
    font-weight: 600;
    margin: 10px 0 6px;
  }
  pre {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    max-height: 170px;
    overflow: auto;
    font: var(--text-xs)/1.5 inherit;
    margin: 4px 0 8px;
  }
  .suggestion {
    border-left: 3px solid rgb(var(--c-accent));
  }
</style>
