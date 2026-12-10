<script lang="ts">
  /**
   * Dedicated modal approval & question review drawer, docked above MaviComposer.
   *
   * Mirrors Manvi's `ApprovalCard` (`manvi/ui/tui/approval.go`) and `CtxApproval`
   * keymap (`manvi/ui/tui/keys.go`), driven by `contracts/approval.safety.schema.json`:
   * - Single FIFO queue across both tool approvals and `AskUserQuestion` requests.
   * - Active ONLY when the owning pane is focused and not under an `[inert]` ancestor.
   * - Enforces the 400 ms quiet gate on appearance and calls `leave()` immediately
   *   when unfocused, inert, or hidden (re-arming and dropping the first input on return).
   * - Defaults to Deny (`Esc` denies/declines), disarms Allow when `hiddenBytes` is set
   *   or long subjects remain unread (`PgUp`/`PgDn`), supports `v` diff expand/collapse,
   *   `1`-`9` direct pick/toggle, `Space` multi-select checkboxes, and requires a
   *   non-empty Allow justification or question write-in.
   */
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import {
    Check,
    ChevronLeft,
    ChevronRight,
    Clock,
    Expand,
    LoaderCircle,
    MessageCircleQuestion,
    Minimize2,
    ShieldAlert,
    ShieldQuestion,
    X,
  } from "@lucide/svelte";
  import type { ToolItem } from "../../mavi/types";
  import {
    APPROVAL_SAFETY,
    ApprovalSafetyGate,
    allowDisarmReason,
    formatWaitElapsed,
    validateAllowReason,
    validateWriteIn,
  } from "../../mavi/approvalSafety";
  import {
    ASK_TOOL,
    MAX_ANSWER_CHARS,
    buildAnswers,
    encodeAnswers,
    parseQuestions,
    type Pick,
  } from "../../mavi/questions";
  import { hunksFromInput } from "../../mavi/changes";
  import { describeTool, isEditTool } from "../../mavi/rows";
  import { KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
  import MaviHunks from "./MaviHunks.svelte";

  const WRITE_IN_LABEL = "Write in a different answer";

  let {
    approvals,
    root,
    active = true,
    bypass = false,
    selectedRequestId = null,
    onSelectRequest,
    onAnswer,
    clock = () => Date.now(),
  }: {
    approvals: readonly ToolItem[];
    root: string | null;
    /** True only when the parent pane is focused and not obscured by an inert overlay. */
    active?: boolean;
    /** True when the thread runs in Bypass mode. */
    bypass?: boolean;
    /** Optional specific requestId focused from an inline timeline status card. */
    selectedRequestId?: string | null;
    onSelectRequest?: (requestId: string | null) => void;
    onAnswer: (requestId: string, decision: "allow" | "deny", message?: string) => Promise<void>;
    /** Injectable clock for deterministic testing of quiet gate and elapsed wait time. */
    clock?: () => number;
  } = $props();

  let drawerEl: HTMLElement | undefined = $state();
  let reasonInputEl: HTMLInputElement | undefined = $state();
  let writeInInputEl: HTMLInputElement | undefined = $state();

  // FIFO index: defaults to oldest open request (0), or selectedRequestId if present.
  let activeIndex = $derived.by(() => {
    if (approvals.length === 0) return -1;
    if (selectedRequestId) {
      const idx = approvals.findIndex((item) => item.approval?.requestId === selectedRequestId);
      if (idx >= 0) return idx;
    }
    return 0;
  });

  let activeTool = $derived<ToolItem | null>(activeIndex >= 0 ? (approvals[activeIndex] ?? null) : null);
  let activeRequestId = $derived(activeTool?.approval?.requestId ?? null);

  let questions = $derived(
    activeTool && activeTool.name === ASK_TOOL ? parseQuestions(activeTool.input) : null,
  );
  let isQuestion = $derived(questions !== null && questions.length > 0);
  let questionIndex = $state(0);
  let currentQuestion = $derived(isQuestion && questions ? (questions[questionIndex] ?? questions[0] ?? null) : null);

  let stage = $state<"choose" | "reason">("choose");
  let option = $state(0);
  let reason = $state("");
  let picks = $state<Pick[]>([]);
  let writeInDraft = $state("");
  let diffExpanded = $state(false);
  let subjectTop = $state(0);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let quietNotice = $state(false);
  let nowMs = $state(untrack(() => clock()));
  let inertAncestor = $state(false);
  let docHidden = $state(typeof document !== "undefined" ? document.visibilityState !== "visible" : false);
  let firstSeenByRequest = new Map<string, number>();

  const gate = new ApprovalSafetyGate(APPROVAL_SAFETY, () => clock());

  // Derived metadata for the active item.
  let grantable = $derived(activeTool?.approval?.grantable !== false);
  let hiddenBytes = $derived(activeTool?.approval?.hiddenBytes);
  let ruleId = $derived(activeTool?.approval?.rule ?? activeTool?.name ?? "policy.approval");
  let severity = $derived(
    activeTool?.approval?.severity ?? (hiddenBytes !== undefined || !grantable ? "high" : "medium"),
  );
  let subjectSummary = $derived(activeTool ? describeTool(activeTool, root) : "");
  let hunks = $derived(activeTool && isEditTool(activeTool.name) ? hunksFromInput(activeTool) : []);
  let totalDiffLines = $derived(hunks.reduce((acc, h) => acc + h.lines.length, 0));
  let hasExpandableDiff = $derived(totalDiffLines > APPROVAL_SAFETY.diff_preview_collapsed_lines);

  let subjectText = $derived.by(() => {
    if (!activeTool || isQuestion || hiddenBytes !== undefined) return "";
    if (activeTool.name === "Bash" && typeof activeTool.input.command === "string") {
      return activeTool.input.command;
    }
    if (isEditTool(activeTool.name)) {
      return "";
    }
    return JSON.stringify(activeTool.input, null, 2);
  });

  let subjectLines = $derived(subjectText ? subjectText.split("\n") : []);
  let subjectOverflow = $derived(subjectLines.length > APPROVAL_SAFETY.subject_row_budget);
  let maxSubjectTop = $derived(Math.max(0, subjectLines.length - APPROVAL_SAFETY.subject_row_budget));
  let clampedSubjectTop = $derived(Math.min(subjectTop, maxSubjectTop));
  let visibleSubjectLines = $derived(
    subjectOverflow
      ? subjectLines.slice(clampedSubjectTop, clampedSubjectTop + APPROVAL_SAFETY.subject_row_budget)
      : subjectLines,
  );
  let subjectEndPainted = $derived(
    !subjectOverflow || clampedSubjectTop + APPROVAL_SAFETY.subject_row_budget >= subjectLines.length,
  );

  let disarmReason = $derived(
    isQuestion
      ? null
      : allowDisarmReason({
          grantable,
          hiddenBytes,
          subjectOverflow,
          subjectEndPainted,
        }),
  );

  let options = $derived.by<readonly string[]>(() => {
    if (!activeTool) return [];
    if (isQuestion && currentQuestion) {
      return [...currentQuestion.options.map((o) => o.label), WRITE_IN_LABEL];
    }
    if (!grantable) {
      return ["Acknowledge — this rule is never grantable [Esc / Enter]"];
    }
    return [
      "Deny — refuse this operation [Esc]",
      "Allow once — record a reasoned grant [Enter]",
    ];
  });

  let arrivedAt = $derived.by<number | null>(() => {
    if (!activeTool || !activeRequestId) return null;
    const known = activeTool.approval?.arrivedAt ?? activeTool.startedAt;
    if (typeof known === "number" && Number.isFinite(known)) return known;
    const seen = firstSeenByRequest.get(activeRequestId);
    if (seen !== undefined) return seen;
    const now = clock();
    firstSeenByRequest.set(activeRequestId, now);
    return now;
  });

  let waitLabel = $derived(formatWaitElapsed(arrivedAt, nowMs));

  function checkInertNow(): boolean {
    if (typeof document === "undefined" || !drawerEl) return false;
    return !!drawerEl.closest("[inert]");
  }

  let effectivelyActive = $derived(active && !inertAncestor && !docHidden && activeTool !== null);

  // Reset per-request state whenever a different request becomes active in FIFO order.
  let trackedRequestId: string | null = null;
  $effect(() => {
    const reqId = activeRequestId;
    if (reqId === trackedRequestId) return;
    trackedRequestId = reqId;
    stage = "choose";
    option = 0;
    reason = "";
    picks = [];
    writeInDraft = "";
    questionIndex = 0;
    diffExpanded = false;
    subjectTop = 0;
    error = null;
    quietNotice = false;
    gate.resetForNewRequest();
    if (reqId && active && !checkInertNow() && !docHidden) {
      gate.markPainted(clock());
    }
  });

  // Track active / inert / visibility transitions to call leave() and markPainted().
  let wasActive = false;
  $effect(() => {
    const nowActive = effectivelyActive;
    if (nowActive && !wasActive) {
      gate.markPainted(clock());
      quietNotice = false;
    } else if (!nowActive && wasActive) {
      gate.leave();
      quietNotice = false;
    }
    wasActive = nowActive;
  });

  onMount(() => {
    const syncEnvironment = () => {
      inertAncestor = checkInertNow();
      docHidden = typeof document !== "undefined" ? document.visibilityState !== "visible" : false;
    };
    syncEnvironment();
    if (active && !inertAncestor && !docHidden && activeTool) {
      gate.markPainted(clock());
    }

    document.addEventListener("visibilitychange", syncEnvironment);
    const observers: MutationObserver[] = [];
    if (typeof MutationObserver !== "undefined" && drawerEl) {
      let cur: HTMLElement | null = drawerEl.parentElement;
      while (cur) {
        const obs = new MutationObserver(syncEnvironment);
        obs.observe(cur, { attributes: true, attributeFilter: ["inert"] });
        observers.push(obs);
        cur = cur.parentElement;
      }
    }

    const waitTimer = window.setInterval(() => {
      nowMs = clock();
    }, 1000);

    return () => {
      document.removeEventListener("visibilitychange", syncEnvironment);
      for (const obs of observers) obs.disconnect();
      window.clearInterval(waitTimer);
      gate.leave();
    };
  });

  onDestroy(() => {
    gate.leave();
  });

  function pickOf(idx: number): Pick {
    return picks[idx] ?? { labels: [], other: "" };
  }

  function toggleMultiOption(idx: number): boolean {
    if (!isQuestion || !currentQuestion || !currentQuestion.multiSelect) return false;
    if (idx < 0 || idx >= currentQuestion.options.length) return false;
    const label = currentQuestion.options[idx]!.label;
    const cur = pickOf(questionIndex);
    const labels = cur.labels.includes(label)
      ? cur.labels.filter((l) => l !== label)
      : [...cur.labels, label];
    const next = [...picks];
    next[questionIndex] = { labels, other: cur.other };
    picks = next;
    error = null;
    return true;
  }

  function scrollSubject(delta: number) {
    if (!subjectOverflow) return;
    subjectTop = Math.max(0, Math.min(maxSubjectTop, clampedSubjectTop + delta));
  }

  function toggleDiff(): boolean {
    if (!hasExpandableDiff) return false;
    diffExpanded = !diffExpanded;
    return true;
  }

  async function submitDecision(decision: "allow" | "deny", message?: string) {
    if (!activeRequestId || busy) return;
    busy = true;
    error = null;
    try {
      await onAnswer(activeRequestId, decision, message);
      if (selectedRequestId === activeRequestId) {
        onSelectRequest?.(null);
      }
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }

  async function handleAccept() {
    if (!activeTool || !activeRequestId || busy) return;
    error = null;

    if (!isQuestion && !grantable) {
      await submitDecision("deny", "this rule is never grantable by any authority");
      return;
    }

    if (stage === "choose") {
      if (isQuestion && currentQuestion && questions) {
        const isWriteIn = option >= currentQuestion.options.length;
        if (isWriteIn) {
          stage = "reason";
          writeInDraft = pickOf(questionIndex).other;
          await tick();
          writeInInputEl?.focus();
          return;
        }
        if (!currentQuestion.multiSelect) {
          const chosenLabel = currentQuestion.options[option]?.label;
          if (!chosenLabel) return;
          const next = [...picks];
          next[questionIndex] = { labels: [chosenLabel], other: "" };
          picks = next;
        } else {
          const cur = pickOf(questionIndex);
          if (cur.labels.length === 0 && !cur.other.trim()) {
            error = "Tick at least one option with Space (or 1–9) before pressing Enter.";
            return;
          }
        }
        if (questionIndex + 1 < questions.length) {
          questionIndex += 1;
          option = 0;
          return;
        }
        const built = buildAnswers(questions, questions.map((_, i) => picks[i]));
        if (!built) {
          error = "Answer every question before submitting.";
          return;
        }
        await submitDecision("allow", encodeAnswers(built));
        return;
      }

      // Tool approval choose stage: option 0 = Deny, option 1 = Allow once.
      if (option === 0) {
        await submitDecision("deny", "declined by the operator");
        return;
      }
      if (disarmReason !== null) {
        error =
          disarmReason === "hidden_bytes"
            ? "Allow is disarmed because the request input was withheld. Deny it and ask for a smaller step."
            : disarmReason === "subject_unread"
              ? "Scroll to the end of the subject (PgDn) before allowing."
              : "This rule cannot be granted.";
        return;
      }
      stage = "reason";
      await tick();
      reasonInputEl?.focus();
      return;
    }

    // stage === "reason"
    if (isQuestion && currentQuestion && questions) {
      const writeInErr = validateWriteIn(writeInDraft);
      if (writeInErr) {
        error = writeInErr;
        return;
      }
      const next = [...picks];
      const cur = pickOf(questionIndex);
      next[questionIndex] = {
        labels: currentQuestion.multiSelect ? cur.labels : [],
        other: writeInDraft.trim().slice(0, MAX_ANSWER_CHARS),
      };
      picks = next;
      stage = "choose";
      if (questionIndex + 1 < questions.length) {
        questionIndex += 1;
        option = 0;
        return;
      }
      const built = buildAnswers(questions, questions.map((_, i) => picks[i]));
      if (!built) {
        error = "Answer every question before submitting.";
        return;
      }
      await submitDecision("allow", encodeAnswers(built));
      return;
    }

    const reasonErr = validateAllowReason(reason);
    if (reasonErr) {
      error = reasonErr;
      return;
    }
    await submitDecision("allow", reason.trim());
  }

  async function handleBack() {
    if (!activeTool || !activeRequestId || busy) return;
    error = null;
    if (stage === "reason") {
      stage = "choose";
      await tick();
      drawerEl?.focus({ preventScroll: true });
      return;
    }
    if (isQuestion) {
      await submitDecision("deny", "dismissed by the operator without answering");
    } else {
      await submitDecision("deny", "dismissed by the operator");
    }
  }

  function isEditableOutsideDrawer(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    if (drawerEl?.contains(target)) return false;
    const tag = target.tagName;
    return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable;
  }

  function isDrawerTextInput(target: EventTarget | null): boolean {
    if (!(target instanceof HTMLElement)) return false;
    if (!drawerEl?.contains(target)) return false;
    return target.tagName === "INPUT" || target.tagName === "TEXTAREA";
  }

  function admitOrNotice(): boolean {
    if (gate.admit(clock())) {
      quietNotice = false;
      return true;
    }
    quietNotice = true;
    return false;
  }

  function onWindowKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || busy) return;
    if (!active || docHidden || !activeTool) return;
    // Defensive synchronous check in case [inert] toggled in the same tick.
    if (checkInertNow()) {
      inertAncestor = true;
      gate.leave();
      return;
    }
    if (isEditableOutsideDrawer(event.target)) return;

    const inDrawerInput = isDrawerTextInput(event.target);
    if (inDrawerInput) {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        if (!admitOrNotice()) return;
        void handleBack();
      } else if (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
        event.preventDefault();
        event.stopPropagation();
        if (!admitOrNotice()) return;
        void handleAccept();
      }
      return;
    }

    // Never hijack modifier chords (Cmd/Ctrl/Alt shortcuts belong to global/pane navigation).
    if (event.metaKey || event.ctrlKey || event.altKey) return;

    const key = event.key;
    const isDirectDigit = key.length === 1 && key >= "1" && key <= "9";
    const isModalKey =
      key === "Escape" ||
      key === "Enter" ||
      key === "ArrowDown" ||
      key === "ArrowUp" ||
      key === "j" ||
      key === "k" ||
      key === " " ||
      key === "v" ||
      key === "V" ||
      key === "PageUp" ||
      key === "PageDown" ||
      isDirectDigit;

    if (!isModalKey) return;

    event.preventDefault();
    event.stopPropagation();

    if (!admitOrNotice()) return;

    if (key === "Escape") {
      void handleBack();
      return;
    }
    if (key === "Enter") {
      void handleAccept();
      return;
    }
    if (key === "PageUp") {
      scrollSubject(-APPROVAL_SAFETY.subject_row_budget);
      return;
    }
    if (key === "PageDown") {
      scrollSubject(APPROVAL_SAFETY.subject_row_budget);
      return;
    }
    if (key === "v" || key === "V") {
      toggleDiff();
      return;
    }
    if (stage !== "choose") return;

    if (key === "ArrowDown" || key === "j") {
      if (options.length > 0) option = (option + 1) % options.length;
      return;
    }
    if (key === "ArrowUp" || key === "k") {
      if (options.length > 0) option = (option - 1 + options.length) % options.length;
      return;
    }
    if (key === " ") {
      toggleMultiOption(option);
      return;
    }
    if (isDirectDigit) {
      const idx = Number(key) - 1;
      if (idx >= 0 && idx < options.length) {
        option = idx;
        if (toggleMultiOption(idx)) return;
        void handleAccept();
      }
    }
  }

  function onKeymapAction(rawEvent: Event) {
    if (busy || rawEvent.defaultPrevented) return;
    if (!active || docHidden || !activeTool) return;
    if (checkInertNow()) {
      inertAncestor = true;
      gate.leave();
      return;
    }
    const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
    if (action !== "mavi.approve" && action !== "mavi.deny") return;
    rawEvent.preventDefault();
    if (!admitOrNotice()) return;
    if (action === "mavi.deny") {
      void handleBack();
      return;
    }
    // mavi.approve: still respects disarm rules and mandatory allow reason.
    if (!isQuestion && stage === "choose") {
      option = grantable ? 1 : 0;
    }
    void handleAccept();
  }

  $effect(() => {
    if (typeof window === "undefined") return;
    if (!effectivelyActive) return;
    window.addEventListener("keydown", onWindowKeydown);
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => {
      window.removeEventListener("keydown", onWindowKeydown);
      window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    };
  });

  function stepQueue(delta: number) {
    if (approvals.length <= 1 || activeIndex < 0) return;
    const nextIdx = (activeIndex + delta + approvals.length) % approvals.length;
    const nextId = approvals[nextIdx]?.approval?.requestId ?? null;
    onSelectRequest?.(nextId);
  }

  export function focus() {
    drawerEl?.focus({ preventScroll: true });
  }
</script>

{#if activeTool && activeRequestId}
  <div class="mavi-review-wrap">
    <div class="mavi-lane">
      <section
        bind:this={drawerEl}
        class="mavi-review-drawer gp-card overflow-hidden"
        class:mavi-review-question={isQuestion}
        class:mavi-review-danger={!isQuestion && (!grantable || hiddenBytes !== undefined)}
        aria-label={isQuestion ? "Pending question queue" : "Pending approval queue"}
        data-testid="mavi-review-drawer"
        data-request={activeRequestId}
        data-active={effectivelyActive ? "true" : "false"}
        data-stage={stage}
        tabindex="-1"
      >
        <header class="mavi-review-head flex flex-wrap items-center gap-2 text-xs">
          {#if isQuestion}
            <MessageCircleQuestion size={14} class="text-info shrink-0" aria-hidden="true" />
            <span class="font-medium text-textPrimary">Agent question</span>
          {:else if !grantable || hiddenBytes !== undefined}
            <ShieldAlert size={14} class="text-danger shrink-0" aria-hidden="true" />
            <span class="font-medium text-textPrimary truncate">
              {activeTool.name === "Bash" ? "Run a command?" : isEditTool(activeTool.name) ? `${activeTool.name} ${subjectSummary}?` : `Use ${activeTool.name}?`}
            </span>
          {:else}
            <ShieldQuestion size={14} class="text-warn shrink-0" aria-hidden="true" />
            <span class="font-medium text-textPrimary truncate">
              {activeTool.name === "Bash" ? "Run a command?" : isEditTool(activeTool.name) ? `${activeTool.name} ${subjectSummary}?` : `Use ${activeTool.name}?`}
            </span>
          {/if}

          {#if !isQuestion}
            <span class="gp-chip font-mono shrink-0" data-tone="neutral" data-testid="mavi-review-rule">{ruleId}</span>
            <span
              class="gp-chip shrink-0"
              data-tone={severity === "high" || severity === "critical" ? "danger" : severity === "low" ? "info" : "warn"}
              data-testid="mavi-review-severity"
            >
              {severity}
            </span>
          {/if}

          {#if activeTool.parentId}
            <span class="gp-chip shrink-0" data-tone="warn">Subagent</span>
          {/if}

          <div class="ml-auto flex items-center gap-1.5 shrink-0 text-micro text-textMuted">
            <span class="inline-flex items-center gap-1 font-mono" data-testid="mavi-review-wait" title="Elapsed wait time">
              <Clock size={11} aria-hidden="true" />
              {waitLabel}
            </span>
            <span class="gp-chip font-mono" data-kind="count" data-tone="accent" data-testid="mavi-review-position">
              {activeIndex + 1} of {approvals.length}
            </span>
            {#if approvals.length > 1}
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                aria-label="Previous pending request"
                onclick={() => stepQueue(-1)}
              >
                <ChevronLeft size={12} aria-hidden="true" />
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                aria-label="Next pending request"
                onclick={() => stepQueue(1)}
              >
                <ChevronRight size={12} aria-hidden="true" />
              </button>
            {/if}
          </div>
        </header>

        <div class="mavi-review-body space-y-2.5">
          {#if bypass && !isQuestion}
            <p class="text-meta text-textMuted" data-bypass-note>
              This thread is in Bypass, and a safety check still asked for confirmation. Read carefully before allowing.
            </p>
          {/if}

          {#if !isQuestion && activeTool.approval?.reason}
            <p class="text-xs text-textSecondary">{activeTool.approval.reason}</p>
          {/if}

          {#if !isQuestion}
            {#if hiddenBytes !== undefined}
              <div class="gp-notice text-meta" data-tone="danger" data-testid="mavi-review-hidden-warning">
                Input withheld ({hiddenBytes.toLocaleString()} bytes) — too large to inspect safely. Allow is disarmed; deny and ask for a smaller step.
              </div>
            {:else if hunks.length > 0}
              <div class="space-y-1">
                <div class="flex items-center justify-between text-micro text-textMuted">
                  <span class="font-mono truncate">{subjectSummary}</span>
                  {#if hasExpandableDiff}
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="ghost"
                      data-size="sm"
                      data-testid="mavi-review-diff-toggle"
                      onclick={toggleDiff}
                    >
                      {#if diffExpanded}
                        <Minimize2 size={11} aria-hidden="true" /> Collapse diff <span class="gp-keycap text-micro">v</span>
                      {:else}
                        <Expand size={11} aria-hidden="true" /> Expand diff ({totalDiffLines} lines) <span class="gp-keycap text-micro">v</span>
                      {/if}
                    </button>
                  {/if}
                </div>
                <div class="mavi-review-diff" data-expanded={diffExpanded ? "true" : "false"}>
                  <MaviHunks
                    {hunks}
                    numbered={false}
                    maxLines={diffExpanded ? APPROVAL_SAFETY.diff_preview_expanded_lines : APPROVAL_SAFETY.diff_preview_collapsed_lines}
                  />
                </div>
              </div>
            {:else if subjectLines.length > 0}
              <div class="space-y-1">
                <pre
                  class="mavi-review-subject font-mono text-meta select-text"
                  data-testid="mavi-review-subject"
                  data-unread={subjectOverflow && !subjectEndPainted ? "true" : "false"}
                >{visibleSubjectLines.join("\n")}</pre>
                {#if subjectOverflow}
                  <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
                    <span data-testid="mavi-review-scroll-status">
                      Rows {clampedSubjectTop + 1}–{Math.min(clampedSubjectTop + APPROVAL_SAFETY.subject_row_budget, subjectLines.length)} of {subjectLines.length}
                      {#if !subjectEndPainted} · PgDn to read the end and unlock Allow{/if}
                    </span>
                    <div class="flex items-center gap-1">
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="ghost"
                        data-size="sm"
                        disabled={clampedSubjectTop === 0}
                        onclick={() => scrollSubject(-APPROVAL_SAFETY.subject_row_budget)}
                      >
                        PgUp
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="ghost"
                        data-size="sm"
                        disabled={subjectEndPainted}
                        onclick={() => scrollSubject(APPROVAL_SAFETY.subject_row_budget)}
                      >
                        PgDn
                      </button>
                    </div>
                  </div>
                {/if}
              </div>
            {/if}
          {:else if currentQuestion && questions}
            <div class="space-y-1">
              {#if questions.length > 1}
                <div class="text-micro text-textMuted">
                  Question {questionIndex + 1} of {questions.length}
                </div>
              {/if}
              <p class="text-sm text-textPrimary font-medium">
                {#if currentQuestion.header}
                  <span class="text-meta text-textMuted mr-1.5">{currentQuestion.header}</span>
                {/if}
                {currentQuestion.question}
              </p>
            </div>
          {/if}

          {#if stage === "choose"}
            <div class="mavi-review-options flex flex-col gap-1" role="listbox" aria-label="Review options">
              {#each options as label, idx (idx)}
                {@const isAllowOption = !isQuestion && grantable && idx === 1}
                {@const disabledOption = isAllowOption && disarmReason !== null}
                {@const isMultiChoice = isQuestion && !!currentQuestion?.multiSelect && idx < (currentQuestion?.options.length ?? 0)}
                {@const isChecked = isMultiChoice && pickOf(questionIndex).labels.includes(label)}
                {@const desc = isQuestion && currentQuestion && idx < currentQuestion.options.length ? currentQuestion.options[idx]?.description : ""}
                <button
                  type="button"
                  role="option"
                  aria-selected={option === idx}
                  aria-disabled={disabledOption}
                  class="mavi-review-option flex items-center gap-2 text-left text-xs"
                  class:mavi-review-option-active={option === idx}
                  class:mavi-review-option-disabled={disabledOption}
                  data-testid="mavi-review-option-{idx}"
                  disabled={busy}
                  onclick={() => {
                    option = idx;
                    if (isMultiChoice) {
                      toggleMultiOption(idx);
                    } else {
                      void handleAccept();
                    }
                  }}
                >
                  <span class="gp-keycap text-micro shrink-0">{idx + 1}</span>
                  {#if isMultiChoice}
                    <span
                      class="mavi-review-check shrink-0 font-mono text-micro"
                      data-checked={isChecked ? "true" : "false"}
                      aria-hidden="true"
                    >
                      {isChecked ? "[x]" : "[ ]"}
                    </span>
                  {/if}
                  <span class="min-w-0 flex-1">
                    <span class="text-textPrimary">{label}</span>
                    {#if desc}
                      <span class="block text-micro text-textMuted">{desc}</span>
                    {/if}
                  </span>
                </button>
              {/each}
            </div>

            <footer class="flex flex-wrap items-center gap-2 pt-1">
              <button
                type="button"
                class="gp-btn"
                data-variant={option === 0 && !isQuestion ? "danger" : "primary"}
                data-size="sm"
                data-testid="mavi-review-confirm"
                disabled={busy || (!isQuestion && grantable && option === 1 && disarmReason !== null)}
                onclick={() => void handleAccept()}
              >
                {#if busy}
                  <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
                {:else}
                  <Check size={12} aria-hidden="true" />
                {/if}
                {isQuestion ? "Confirm" : !grantable ? "Acknowledge" : option === 0 ? "Deny" : "Allow once"}
                <span class="gp-keycap text-micro">Enter</span>
              </button>
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                data-testid="mavi-review-deny"
                disabled={busy}
                onclick={() => void handleBack()}
              >
                <X size={12} aria-hidden="true" />
                {isQuestion ? "Decline" : "Deny"}
                <span class="gp-keycap text-micro">Esc</span>
              </button>
              {#if isQuestion && currentQuestion?.multiSelect}
                <span class="text-micro text-textMuted">Space / 1–9 toggle · Enter submit</span>
              {:else}
                <span class="text-micro text-textMuted">1–{options.length} pick · j/k move · Esc deny</span>
              {/if}
            </footer>
          {:else}
            <div class="space-y-2" data-testid="mavi-review-reason-stage">
              {#if isQuestion}
                <label class="flex flex-col gap-1 text-micro text-textMuted">
                  <span>Write-in answer (required)</span>
                  <input
                    bind:this={writeInInputEl}
                    type="text"
                    class="gp-field text-xs"
                    aria-required="true"
                    maxlength={MAX_ANSWER_CHARS}
                    placeholder="Type your answer"
                    data-testid="mavi-review-writein-input"
                    bind:value={writeInDraft}
                  />
                </label>
              {:else}
                <label class="flex flex-col gap-1 text-micro text-textMuted">
                  <span>Why this is safe — recorded on the grant (required)</span>
                  <input
                    bind:this={reasonInputEl}
                    type="text"
                    class="gp-field text-xs"
                    aria-required="true"
                    placeholder="Reason for allowing this request"
                    data-testid="mavi-review-reason-input"
                    bind:value={reason}
                  />
                </label>
              {/if}
              <footer class="flex items-center gap-2">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  data-testid="mavi-review-submit-reason"
                  disabled={busy}
                  onclick={() => void handleAccept()}
                >
                  {#if busy}
                    <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
                  {:else}
                    <Check size={12} aria-hidden="true" />
                  {/if}
                  {isQuestion ? "Send answer" : "Allow with reason"}
                  <span class="gp-keycap text-micro">Enter</span>
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="ghost"
                  data-size="sm"
                  data-testid="mavi-review-back"
                  disabled={busy}
                  onclick={() => void handleBack()}
                >
                  Back
                  <span class="gp-keycap text-micro">Esc</span>
                </button>
              </footer>
            </div>
          {/if}

          {#if quietNotice}
            <p class="text-micro text-textMuted" data-testid="mavi-review-quiet-notice" role="status">
              Safety quiet gate active ({APPROVAL_SAFETY.quiet_gate_ms} ms) — pause briefly before answering.
            </p>
          {/if}

          {#if error}
            <p class="gp-notice text-meta" data-tone="danger" data-testid="mavi-review-error" role="alert">
              {error}
            </p>
          {/if}
        </div>
      </section>
    </div>
  </div>
{/if}

<style>
  .mavi-review-wrap {
    padding: 6px 0 4px;
    flex-shrink: 0;
  }
  .mavi-lane {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 0 20px;
  }
  .mavi-review-drawer {
    border-color: rgb(var(--c-warn) / 0.65);
    max-height: 48vh;
    display: flex;
    flex-direction: column;
  }
  .mavi-review-drawer:focus {
    outline: 2px solid rgb(var(--c-accent));
    outline-offset: 2px;
  }
  .mavi-review-question {
    border-color: rgb(var(--c-info) / 0.65);
  }
  .mavi-review-danger {
    border-color: rgb(var(--c-danger) / 0.65);
  }
  .mavi-review-head {
    padding: 8px 14px;
    background: rgb(var(--c-warn) / 0.1);
    border-bottom: 1px solid rgb(var(--c-warn) / 0.35);
    flex-shrink: 0;
  }
  .mavi-review-question .mavi-review-head {
    background: rgb(var(--c-info) / 0.1);
    border-bottom-color: rgb(var(--c-info) / 0.35);
  }
  .mavi-review-danger .mavi-review-head {
    background: rgb(var(--c-danger) / 0.12);
    border-bottom-color: rgb(var(--c-danger) / 0.35);
  }
  .mavi-review-body {
    padding: 10px 14px 12px;
    overflow-y: auto;
    min-height: 0;
  }
  .mavi-review-subject {
    padding: 8px 10px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
    border: 1px solid var(--gp-edge);
    white-space: pre-wrap;
    word-break: break-all;
    margin: 0;
  }
  .mavi-review-diff {
    max-height: 14rem;
    overflow: auto;
  }
  .mavi-review-option {
    padding: 6px 8px;
    border-radius: var(--gp-r-sm);
    border: 1px solid transparent;
    background: transparent;
    cursor: pointer;
    transition: background-color var(--gp-dur-fast) ease, border-color var(--gp-dur-fast) ease;
  }
  .mavi-review-option:hover {
    background: rgb(var(--c-accent) / 0.08);
  }
  .mavi-review-option-active {
    background: rgb(var(--c-accent) / 0.14);
    border-color: rgb(var(--c-accent) / 0.35);
  }
  .mavi-review-option-disabled {
    opacity: 0.55;
  }
  .mavi-review-check {
    color: rgb(var(--c-accent));
  }
</style>
