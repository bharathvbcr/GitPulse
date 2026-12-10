<script lang="ts">
  /**
   * An `AskUserQuestion` from the agent, answered in place.
   *
   * Open: each question shows its options (one choice, or several for a
   * multi-select) and a free-text field. Submit is enabled only once every
   * question has an answer. Decline answers nothing and says so to the agent;
   * it is never read as a choice.
   *
   * Keyboard triage (scoped to card focus, gated by the 400 ms quiet window):
   * `1`–`9` picks/toggles choices, `Space` toggles the highlighted multi-select
   * option, `CmdOrCtrl+Enter` submits, and `Esc` declines. Single-key shortcuts
   * stay disabled while focus is inside a text input.
   *
   * Answered or declined, the same card stays in the timeline with what was
   * chosen, so the conversation shows what the agent was told.
   */
  import { MessageCircleQuestionMark, Check, X } from "@lucide/svelte";
  import type { ToolItem } from "../../mavi/types";
  import { answersFromResult, buildAnswers, parseQuestions, type Pick } from "../../mavi/questions";
  import { describeError } from "../../ui/copy/describeFailure";
  import {
    createApprovalGuard,
    formatWaitDuration,
    isTextEntryTarget,
    resolveQuestionKeyAction,
    severityTone,
  } from "../../mavi/approvalGuard";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import { hostPlatform } from "../../stores/platformStore";
  import { KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";

  let {
    tool,
    onSubmit,
    onDecline,
    paneFocused = true,
    queuePosition = 1,
    queueTotal = 1,
  }: {
    tool: ToolItem;
    /** Present while the request is open. */
    onSubmit?: (answers: Record<string, string>) => Promise<void>;
    onDecline?: () => Promise<void>;
    /** Whether the owning pane is currently focused (resets the 400 ms quiet gate on re-entry). */
    paneFocused?: boolean;
    /** 1-based position in the thread's open request queue. */
    queuePosition?: number;
    /** Total open requests in the thread's queue. */
    queueTotal?: number;
  } = $props();

  const guard = createApprovalGuard();
  const mountedAt = Date.now();

  let questions = $derived(parseQuestions(tool.input) ?? []);
  let open = $derived(tool.approval?.state === "open" && onSubmit !== undefined);
  let picks = $state<Pick[]>([]);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let now = $state(mountedAt);
  let cardEl: HTMLElement | undefined = $state();
  let activeQuestionIndex = $state(0);
  let highlightedOptions = $state<Record<number, number>>({});

  let requestedAt = $derived(tool.approval?.requestedAtMs ?? tool.startedAt ?? mountedAt);
  let waitLabel = $derived(formatWaitDuration(requestedAt, now));

  $effect(() => {
    if (!open) return;
    now = Date.now();
    return createAdaptiveTimer(() => {
      now = Date.now();
    }, 1000);
  });

  $effect(() => {
    if (open && paneFocused) {
      guard.markPainted();
    } else {
      guard.leave();
    }
  });

  function pickOf(index: number): Pick {
    return picks[index] ?? { labels: [], other: "" };
  }
  function highlightedOf(index: number): number {
    return highlightedOptions[index] ?? 0;
  }
  function choose(index: number, label: string, multi: boolean) {
    const current = pickOf(index);
    let labels: string[];
    if (multi) {
      labels = current.labels.includes(label) ? current.labels.filter((l) => l !== label) : [...current.labels, label];
    } else {
      labels = [label];
    }
    // Choosing a listed option of a single-choice question drops free text.
    picks[index] = { labels, other: multi ? current.other : "" };
  }
  function typeOther(index: number, value: string, multi: boolean) {
    const current = pickOf(index);
    picks[index] = { labels: multi ? current.labels : value.trim() ? [] : current.labels, other: value };
  }

  let answers = $derived(buildAnswers(questions, questions.map((_, i) => picks[i])));

  async function run(action: () => Promise<void>) {
    if (busy) return;
    busy = true;
    error = null;
    try {
      await action();
    } catch (e) {
      error = describeError(e, "mavi");
    } finally {
      busy = false;
    }
  }

  function handleKeydown(event: KeyboardEvent) {
    if (!open || busy || event.defaultPrevented || event.isComposing) return;
    const qIndex = Math.min(activeQuestionIndex, Math.max(0, questions.length - 1));
    const q = questions[qIndex];
    const targetEl = event.target as HTMLElement | null;
    const tag = targetEl?.tagName?.toUpperCase() ?? "";
    const inputType = tag === "INPUT" ? ((targetEl as HTMLInputElement).type ?? "").toLowerCase() : "";
    const isButtonOrCheckbox = tag === "BUTTON" || inputType === "checkbox" || inputType === "radio";

    const action = resolveQuestionKeyAction(
      {
        key: event.key,
        metaKey: event.metaKey,
        ctrlKey: event.ctrlKey,
        altKey: event.altKey,
        shiftKey: event.shiftKey,
        inTextInput: isTextEntryTarget(event.target),
        isButtonOrCheckbox,
        optionCount: q?.options.length ?? 0,
        multiSelect: q?.multiSelect ?? false,
      },
      guard,
    );

    if (action.kind === "none") return;
    event.preventDefault();
    event.stopPropagation();

    switch (action.kind) {
      case "blocked":
        return;
      case "submit":
        if (answers && onSubmit) void run(() => onSubmit(answers));
        return;
      case "decline":
        if (onDecline) void run(() => onDecline());
        return;
      case "pick": {
        const opt = q?.options[action.optionIndex];
        if (!q || !opt) return;
        highlightedOptions[qIndex] = action.optionIndex;
        choose(qIndex, opt.label, q.multiSelect);
        return;
      }
      case "toggle_highlighted": {
        if (!q || !q.multiSelect || q.options.length === 0) return;
        const idx = Math.min(highlightedOf(qIndex), q.options.length - 1);
        const opt = q.options[idx];
        if (opt) choose(qIndex, opt.label, true);
        return;
      }
      case "move_highlight": {
        if (!q || q.options.length === 0) return;
        const count = q.options.length;
        highlightedOptions[qIndex] = (highlightedOf(qIndex) + action.delta + count) % count;
        return;
      }
    }
  }

  function onKeymapAction(rawEvent: Event) {
    if (!open || busy || rawEvent.defaultPrevented) return;
    const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
    if (action === "mavi.approve") {
      rawEvent.preventDefault();
      if (!guard.admit()) return;
      if (answers && onSubmit) void run(() => onSubmit(answers));
    } else if (action === "mavi.deny") {
      rawEvent.preventDefault();
      if (!guard.admit()) return;
      if (onDecline) void run(() => onDecline());
    }
  }

  $effect(() => {
    const el = cardEl;
    if (!el || !open) return;
    el.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => el.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
  });

  let given = $derived(answersFromResult(tool.result));
  let declined = $derived(tool.status === "denied" || tool.approval?.state === "denied");
</script>

<!-- Justified: 1-9, Space, Cmd/Ctrl+Enter, and Escape on an open question card
     are keyboard triage shortcuts for its options and Send / Decline buttons;
     the card takes focus programmatically via the composer's Review banner. -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<section
  bind:this={cardEl}
  class="mavi-question gp-card"
  data-waylode-protected="true"
  aria-label="Question from the agent"
  data-mavi-request-card={open ? "question" : undefined}
  data-request={tool.approval?.requestId}
  data-state={open ? "open" : declined ? "declined" : "answered"}
  tabindex="-1"
  onkeydown={handleKeydown}
>
  <header class="flex flex-wrap items-center gap-2 text-xs">
    <MessageCircleQuestionMark size={14} class="{open ? 'text-warn' : 'text-textMuted'} shrink-0" aria-hidden="true" />
    <span class="font-medium text-textPrimary">
      {open ? "The agent is asking you" : declined ? "You declined to answer" : "You answered"}
    </span>
    {#if open}
      {#if tool.approval?.severity}
        <span class="gp-chip shrink-0" data-tone={severityTone(tool.approval.severity)} data-severity={tool.approval.severity}>
          {tool.approval.severity}
        </span>
      {/if}
      {#if tool.approval?.ruleId}
        <span class="gp-chip font-mono shrink-0" data-tone="neutral" data-rule-id={tool.approval.ruleId}>
          {tool.approval.ruleId}
        </span>
      {/if}
      <span class="ml-auto flex items-center gap-1.5 shrink-0">
        {#if queueTotal > 0}
          <span class="gp-chip shrink-0 tabular-nums" data-tone="neutral" data-queue-position>
            {queuePosition} of {queueTotal}
          </span>
        {/if}
        {#if waitLabel}
          <span class="text-micro text-textMuted shrink-0 tabular-nums" data-wait-duration>{waitLabel}</span>
        {/if}
      </span>
    {/if}
  </header>

  {#each questions as q, i (q.question)}
    <fieldset class="mt-2 mavi-q" disabled={!open || busy} onfocusin={() => (activeQuestionIndex = i)}>
      <legend class="text-sm text-textPrimary select-text">
        {#if q.header}<span class="mavi-q-head text-meta text-textMuted">{q.header}</span>{/if}
        {q.question}
      </legend>
      {#if open}
        <div class="mt-1 flex flex-col gap-1">
          {#each q.options as option, optIdx (option.label)}
            <label
              class="mavi-option flex items-start gap-2 text-xs"
              class:mavi-option-highlighted={i === activeQuestionIndex && optIdx === highlightedOf(i)}
            >
              <input
                type={q.multiSelect ? "checkbox" : "radio"}
                name="q{i}-{tool.id}"
                checked={pickOf(i).labels.includes(option.label)}
                onchange={() => {
                  activeQuestionIndex = i;
                  highlightedOptions[i] = optIdx;
                  choose(i, option.label, q.multiSelect);
                }}
              />
              {#if optIdx < 9}
                <span class="gp-keycap text-micro shrink-0">{optIdx + 1}</span>
              {/if}
              <span>
                <span class="text-textPrimary">{option.label}</span>
                {#if option.description}<span class="block text-meta text-textMuted">{option.description}</span>{/if}
              </span>
            </label>
          {/each}
          <input
            class="gp-field w-full text-xs"
            type="text"
            aria-label="Other answer for: {q.question}"
            placeholder="Other (type your own answer)"
            maxlength="2000"
            value={pickOf(i).other}
            oninput={(e) => typeOther(i, e.currentTarget.value, q.multiSelect)}
          />
        </div>
      {:else if given}
        <p class="mt-1 text-xs text-textSecondary select-text">{given.find((g) => g.question === q.question)?.answer ?? "No answer recorded"}</p>
      {/if}
    </fieldset>
  {/each}

  {#if !open}
    {#if declined}
      <p class="mt-1 text-meta text-textMuted">Nothing was chosen. The agent was told this is not consent.</p>
    {:else if !given && tool.result}
      <p class="mt-1 text-xs text-textSecondary whitespace-pre-wrap select-text">{tool.result}</p>
    {/if}
  {:else}
    <footer class="flex items-center gap-2 mt-2">
      <button
        class="gp-btn"
        data-variant="primary"
        disabled={busy || answers === null}
        onclick={() => answers && run(() => onSubmit!(answers))}
        title="Send answers ({shortcutTextLabel('⌘↵', $hostPlatform.os)})"
      >
        <Check size={12} aria-hidden="true" /> Send answers
        <span class="gp-keycap ml-0.5 text-micro">{shortcutTextLabel("⌘↵", $hostPlatform.os)}</span>
      </button>
      <button
        class="gp-btn"
        disabled={busy}
        onclick={() => run(() => onDecline!())}
        title="Decline (Esc)"
      >
        <X size={12} aria-hidden="true" /> Decline
        <span class="gp-keycap ml-0.5 text-micro">Esc</span>
      </button>
      {#if error}<span class="text-meta text-danger" role="alert">{error}</span>{/if}
    </footer>
  {/if}
</section>

<style>
  .mavi-question {
    padding: 10px 12px;
  }
  .mavi-question[data-state="open"] {
    border-color: rgb(var(--c-warn) / 0.65);
  }
  .mavi-question:focus {
    outline: 2px solid rgb(var(--c-accent));
    outline-offset: 2px;
  }
  .mavi-q {
    border: 0;
    padding: 0;
    margin: 0;
    min-width: 0;
  }
  .mavi-q-head {
    margin-right: 6px;
  }
  .mavi-option {
    cursor: pointer;
    padding: 2px 4px;
    border-radius: var(--gp-r-sm);
  }
  .mavi-option-highlighted {
    background: rgb(var(--c-surface-hover) / 0.55);
  }
</style>
