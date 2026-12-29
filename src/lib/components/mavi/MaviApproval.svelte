<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * One permission request, answered in place. What the agent wants to run is
   * shown before the answer: the command, or for an edit the change itself
   * (built from the request's own input), and beside it every other field of
   * the request by name and value (`readRequest`). What asks for more access
   * is said in words. The host echoes that same input back when allowed, so
   * what is shown is what runs. Any other tool's input, and one nothing could
   * be drawn from, is shown raw. Whatever stops short says so and offers the
   * rest. A character nobody can see is written out wherever it is drawn, with
   * one warning; what is copied or answered stays as the agent sent it.
   *
   * Answers are buttons only, with no single-key shortcut: a reader who lands
   * on the card and starts typing must never allow a command by accident.
   * The card can take focus (the composer's "Review" moves it here) so a
   * screen reader starts at the request, but focus alone answers nothing.
   *
   * The Allow chord waits until the request has been on screen for a moment,
   * and never allows input the host could not show; the button does both.
   */
  import { onDestroy, tick } from "svelte";
  import ShieldQuestion from "@lucide/svelte/icons/shield-question";
  import Check from "@lucide/svelte/icons/check";
  import X from "@lucide/svelte/icons/x";
  import Copy from "@lucide/svelte/icons/copy";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import type { MaviApprovalDecision, ToolItem } from "../../mavi/types";
  import { describeTool, shortPath } from "../../mavi/rows";
  import { jsonText, readRequest, requestNotice } from "../../workbench/decisionPresentation";
  import { writtenOut } from "../../text/unseenCharacters";
  import { UNANSWERABLE } from "../../mavi/answerHandle";
  import { createApprovalGuard } from "../../mavi/approvalGuard";
  import { reachesReader } from "../../mavi/onScreen";
  import { createCopyFlash } from "../../desktop/clipboard";
  import { hostPlatform } from "../../stores/platformStore";
  import { KEYMAP_ACTION_EVENT } from "../../stores/keymapStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import MaviHunks from "./MaviHunks.svelte";
  import MaviScrollText from "./MaviScrollText.svelte";

  let {
    tool,
    root,
    onAnswer,
    compact = false,
    bypass = false,
    focused = true,
  }: {
    tool: ToolItem;
    root: string | null;
    onAnswer: (decision: MaviApprovalDecision, message?: string) => Promise<void>;
    compact?: boolean;
    /** The thread runs in Bypass, so this request came from a check Bypass does not switch off. */
    bypass?: boolean;
    /** The enclosing pane is focused; only its cards answer the global shortcuts. */
    focused?: boolean;
  } = $props();

  let sectionEl: HTMLElement | undefined = $state();

  let busy = $state(false);
  let pendingDecision = $state<MaviApprovalDecision | null>(null);
  let denying = $state(false);
  let note = $state("");
  let error = $state<string | null>(null);
  let copied = $state(false);
  let denyNoteEl: HTMLTextAreaElement | undefined = $state();
  const commandCopy = createCopyFlash((value) => (copied = value), 1600);

  onDestroy(commandCopy.dispose);

  let request = $derived(readRequest(tool, root));
  let subject = $derived(describeTool(tool, root));
  let command = $derived(request.command);
  let toolName = $derived(writtenOut(tool.name));
  let unseen = $derived(requestNotice(tool));
  let widens = $derived(request.fields.some((field) => field.widens) || request.files.some((file) => file.outside));
  let cardId = $derived(tool.approval?.requestId ?? tool.id);
  /** The warnings a screen reader hears with the card and with its Allow button. */
  let warnings = $derived(
    [widens && `mavi-approval-widens-${cardId}`, unseen && `mavi-approval-unseen-${cardId}`].filter(Boolean).join(" ") || undefined,
  );
  /** How much of a tool's raw input is shown before the reader asks for the rest. */
  const INPUT_PREVIEW_CHARS = 2000;
  /** How many files of one change are drawn; the whole request holds the others. */
  const MAX_FILES = 20;
  /** The drawn parts stop short of the request somewhere, or may. */
  let offersWhole = $derived(
    !request.raw && request.fields.length + request.ids.length + request.hunks.length + request.files.length > 0,
  );
  let inputJson = $derived(request.raw || offersWhole ? jsonText(tool.input) : "");
  let inputCut = $derived(inputJson.length > INPUT_PREVIEW_CHARS);
  let showAllInput = $state(false);

  let inputHidden = $derived(tool.approval?.hiddenBytes !== undefined);
  let rulePreview = $derived(!inputHidden && tool.name !== "AskUserQuestion" ? (tool.approval?.rulePreview ?? null) : null);
  let unanswerable = $derived(tool.approval?.ask === undefined);
  let requestId = $derived(tool.approval?.requestId);
  const guard = createApprovalGuard();
  /** The key going down now is a held key's repeat. The keymap's event does not say. */
  let keyHeld = false;

  // Restarts the wait for a new request, and each time the card is laid out
  // again after its surface was hidden.
  $effect(() => {
    void requestId;
    const card = sectionEl;
    guard.appeared();
    if (!card || typeof ResizeObserver === "undefined") return;
    let laidOut = false;
    const observer = new ResizeObserver(() => {
      const visible = card.getClientRects().length > 0;
      if (visible && !laidOut) guard.appeared();
      laidOut = visible;
    });
    observer.observe(card);
    return () => observer.disconnect();
  });

  async function answer(decision: MaviApprovalDecision) {
    if (busy || unanswerable) return;
    busy = true;
    pendingDecision = decision;
    error = null;
    try {
      await onAnswer(decision, decision === "deny" ? note : undefined);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
      pendingDecision = null;
    }
  }

  async function copyCommand() {
    if (!command) return;
    await commandCopy.copy(command);
  }

  /** What the Allow chord does: denies once the deny note is open, as the buttons then would. */
  function approveByShortcut() {
    if (unanswerable) return;
    if (!denying) {
      if (inputHidden) {
        error = "The shortcut doesn't allow input that isn't shown. Use the Allow button.";
        return;
      }
      if (!guard.admit(keyHeld)) return;
    }
    void answer(denying ? "deny" : "allow");
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.isComposing || busy || unanswerable) return;
    if (!reachesReader(sectionEl)) return;
    if (event.key === "Escape" && denying) {
      event.preventDefault();
      event.stopPropagation();
      denying = false;
      return;
    }
    const mod = event.metaKey || event.ctrlKey;
    if (!mod || event.altKey || event.shiftKey) return;
    if (event.key === "Enter") {
      event.preventDefault();
      event.stopPropagation();
      approveByShortcut();
      return;
    }
    if (event.key === "Backspace" || event.key === "Delete") {
      event.preventDefault();
      event.stopPropagation();
      if (!denying) {
        denying = true;
        void tick().then(() => denyNoteEl?.focus());
      } else {
        void answer("deny");
      }
    }
  }

  /** The keymap's `mavi.approve` / `mavi.deny` actions, answered as the buttons would. */
  function onKeymapAction(rawEvent: Event) {
    // The event is window-wide: a card in another pane, or one that something
    // covers, must not be answered by it.
    if (!focused || busy || unanswerable || rawEvent.defaultPrevented || !reachesReader(sectionEl)) return;
    const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
    if (action === "mavi.approve") {
      rawEvent.preventDefault();
      approveByShortcut();
    } else if (action === "mavi.deny") {
      rawEvent.preventDefault();
      if (!denying) {
        denying = true;
        void tick().then(() => denyNoteEl?.focus());
      } else {
        void answer("deny");
      }
    }
  }

  // Only registers the listener: the handler runs on events, outside this
  // effect, so the state it reads and writes is never tracked here.
  $effect(() => {
    if (typeof window === "undefined") return;
    // Capture, so it is known before the card or the app's keymap acts on the key.
    const noteHeld = (event: KeyboardEvent) => { keyHeld = event.repeat; };
    window.addEventListener("keydown", noteHeld, true);
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => {
      window.removeEventListener("keydown", noteHeld, true);
      window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    };
  });
</script>

{#snippet fieldList()}
  {#if request.fields.length}
    <dl class="mavi-fields text-meta" aria-label="Also in this request">
      {#each request.fields as field, i (i)}
        <div data-field={writtenOut(field.name)}>
          <dt class="text-textMuted break-words">
            {#if field.label}{field.label} {/if}<code class="font-mono text-micro">{writtenOut(field.name)}</code>
          </dt>
          <dd class="m-0">
            <MaviScrollText class="font-mono text-textPrimary" label="Value of {writtenOut(field.name)}" text={writtenOut(field.text)} cut={field.cutFrom !== null} />
            {#if field.cutFrom !== null}
              <span class="block text-warn">The first {field.text.length.toLocaleString()} of {field.cutFrom.toLocaleString()} characters. The whole request has the rest.</span>
            {/if}
            {#if field.caution}<span class="block text-warn">{field.caution}</span>{/if}
          </dd>
        </div>
      {/each}
    </dl>
  {/if}
{/snippet}

<!-- Justified: Cmd/Ctrl+Enter, Cmd/Ctrl+Backspace and Escape on the card are
     shortcuts for its Allow / Deny buttons, which stay the keyboard route; the
     card takes focus only programmatically (tabindex -1, the composer's Review). -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<section
  bind:this={sectionEl}
  class="mavi-approval gp-card overflow-hidden"
  aria-label="Permission request: {toolName}"
  aria-labelledby="mavi-approval-title-{cardId}"
  aria-describedby={warnings}
  data-request={tool.approval?.requestId}
  data-waylode-protected="true"
  tabindex="-1"
  onkeydown={handleKeydown}
>
  <header class="mavi-approval-head flex items-center gap-2 bg-warn/10 text-xs">
    <ShieldQuestion size={14} class="text-warn shrink-0" aria-hidden="true" />
    <h3 id="mavi-approval-title-{cardId}" class="font-medium text-textPrimary min-w-0 break-words m-0 text-xs">
      {writtenOut(request.headline)}
    </h3>
    {#if tool.parentId}
      <span class="gp-chip shrink-0" data-tone="warn" title="Asked by a subagent the agent started">Subagent</span>
    {/if}
    {#if tool.approval?.reason && tool.approval.reason !== subject}
      <span class="text-meta text-textMuted truncate ml-auto">{writtenOut(tool.approval.reason)}</span>
    {/if}
  </header>

  <div class="mavi-approval-body">
    {#if bypass && tool.name !== "AskUserQuestion"}
      <p class="text-meta text-textMuted mb-2" data-bypass-note>
        This thread is in Bypass, and Claude Code still asked: some of its own safety checks stay on in Bypass. Read it before you allow it.
      </p>
    {/if}
    {#if tool.approval?.policy}
      {@const policy = tool.approval.policy}
      <div class="text-meta mb-2 {policy.outcome === 'passed' ? 'text-textMuted' : 'text-warn'}" role="note" data-policy={policy.outcome}>
        {#if policy.outcome === "passed"}
          Waylode's checks did not refuse this.
        {:else}
          <MaviScrollText label="What Waylode's checks say" text={writtenOut(policy.text)} />
        {/if}
      </div>
    {/if}
    {#if unseen}
      <p id="mavi-approval-unseen-{cardId}" class="text-meta text-warn mb-2" role="note" data-unseen-warning>{unseen}</p>
    {/if}
    {#if widens}
      <p id="mavi-approval-widens-{cardId}" class="text-meta text-warn font-medium mb-2" role="note" data-widens>
        This request asks for more access than the thread has. Read what is marked below.
      </p>
    {/if}
    {#if tool.approval?.hiddenBytes !== undefined}
      <p class="text-meta text-warn">
        This request's input ({tool.approval.hiddenBytes.toLocaleString()} bytes) was too large to show safely. Allowing runs it exactly as the agent sent it; deny it if you can't tell what it does.
      </p>
      {@render fieldList()}
    {:else}
      {#if tool.approval?.reason && tool.approval.reason !== request.why && tool.approval.reason !== command}
        <MaviScrollText class="text-meta text-textMuted mb-2" label="Why it asks" text={writtenOut(tool.approval.reason)} />
      {/if}
      {#if request.filesUnknown}
        <p class="text-meta text-warn mb-2" role="note" data-files-unknown>Waylode couldn't read which files this request changes, or how. Read the request below.</p>
      {/if}
      {#if request.why}<MaviScrollText class="text-meta text-textMuted mb-2" label="What the agent says" text={writtenOut(request.why)} />{/if}
      {#if command}
        <div class="mavi-command-copy relative">
          <MaviScrollText kind="command" label="Command" text={writtenOut(command)} />
          <span class="mavi-copy-anchor">
            <button
              type="button"
              class="gp-icon-btn bg-surface/90"
              data-size="sm"
              aria-label={copied ? "Copied command" : "Copy command"}
              title={copied ? "Copied" : "Copy command"}
              onclick={copyCommand}
            >
              {#if copied}
                <Check size={12} class="text-ok" aria-hidden="true" />
              {:else}
                <Copy size={12} aria-hidden="true" />
              {/if}
            </button>
          </span>
        </div>
      {/if}
      {#if request.hunks.length}
        <!-- Justified: a scrollable region must be focusable so the keyboard can scroll it. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="mavi-proposed" class:mavi-proposed-compact={compact} tabindex="0" role="group" aria-label="Proposed change">
          <MaviHunks hunks={request.hunks} numbered={false} maxLines={compact ? 40 : 200} warnUnseen={false} />
        </div>
      {/if}
      {#each request.files.slice(0, MAX_FILES) as file, i (i)}
        <div class="mavi-file" data-file={writtenOut(file.path)}>
          <p class="text-meta text-textPrimary mb-1 break-words">
            {file.action} <code class="font-mono">{writtenOut(shortPath(file.path, root))}</code>
            {#if file.movedTo}Moved to <code class="font-mono">{writtenOut(shortPath(file.movedTo, root))}</code>{/if}
            {#if file.outside}<span class="text-warn">Outside this thread's folder.</span>{/if}
          </p>
          {#if file.hunks.length}
            <!-- Justified: a scrollable region must be focusable so the keyboard can scroll it. -->
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <div class="mavi-proposed" class:mavi-proposed-compact={compact} tabindex="0" role="group" aria-label="Proposed change to {writtenOut(shortPath(file.path, root))}">
              <MaviHunks hunks={file.hunks} numbered={false} maxLines={compact ? 40 : 200} warnUnseen={false} />
            </div>
          {:else}
            <p class="text-meta text-textMuted">The request does not say what changes in this file.</p>
          {/if}
        </div>
      {/each}
      {#if request.files.length > MAX_FILES}
        <p class="text-meta text-warn mt-2" role="note">{request.files.length - MAX_FILES} more files. The whole request lists them.</p>
      {/if}
      {@render fieldList()}
      {#if request.moreFields}
        <p class="text-meta text-warn mt-2" role="note">{request.moreFields} more fields. The whole request lists them.</p>
      {/if}
      {#if request.ids.length}
        <p class="text-micro text-textMuted mt-2">Also in the request: {request.ids.join(", ")}</p>
      {/if}
      {#if offersWhole}
        <button
          type="button"
          class="gp-btn mt-2"
          data-variant="ghost"
          data-size="sm"
          data-whole-request
          aria-expanded={showAllInput}
          onclick={() => (showAllInput = !showAllInput)}
        >
          {showAllInput ? "Hide the whole request" : "Show the whole request"}
        </button>
      {/if}
      {#if request.raw || showAllInput}
        <MaviScrollText
          kind="command"
          class="mt-2"
          label="Request as the agent sent it"
          text={writtenOut(showAllInput ? inputJson : inputJson.slice(0, INPUT_PREVIEW_CHARS))}
          cut={inputCut && !showAllInput}
        />
      {/if}
      {#if request.raw && inputCut}
        <p class="text-meta text-warn mt-2 flex flex-wrap items-center gap-2" role="note" data-input-cut>
          {#if showAllInput}
            Showing all {inputJson.length.toLocaleString()} characters of this request's input.
          {:else}
            Showing the first {INPUT_PREVIEW_CHARS.toLocaleString()} of {inputJson.length.toLocaleString()} characters. Allowing runs the whole input, including the part not shown.
          {/if}
          <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" aria-expanded={showAllInput} onclick={() => (showAllInput = !showAllInput)}>
            {showAllInput ? "Show less" : "Show all"}
          </button>
        </p>
      {/if}
    {/if}

    {#if denying}
      <label class="block mt-3">
        <span class="gp-label">Tell the agent why (optional)</span>
        <textarea
          bind:this={denyNoteEl}
          class="gp-field gp-field-multi w-full mt-1.5"
          rows="2"
          bind:value={note}
          placeholder="Not that file; edit the test instead"
        ></textarea>
      </label>
    {/if}

    {#if rulePreview && !denying}
      <div class="mavi-rule-preview mt-2.5 flex flex-col gap-0.5 text-meta" data-rule-preview>
        <span class="text-micro font-medium text-textMuted">Session rule preview</span>
        <span class="text-textPrimary">{writtenOut(rulePreview.label)}</span>
        <code class="font-mono text-micro text-textMuted">{writtenOut(`${rulePreview.tool}: ${rulePreview.pattern}`)}</code>
      </div>
    {/if}

    <footer class="flex flex-wrap items-center gap-2 mt-3.5">
      {#if unanswerable}
        <p class="text-meta text-warn" role="note" data-unanswerable>{UNANSWERABLE}</p>
      {:else if denying}
        <button type="button" class="gp-btn" data-variant="danger" disabled={busy} aria-label="Confirm deny {toolName}" onclick={() => answer("deny")} title="Confirm deny ({shortcutTextLabel('⌘⌫', $hostPlatform.os)})">
          {#if busy && pendingDecision === "deny"}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
          {:else}
            <X size={12} aria-hidden="true" />
          {/if}
          Deny
          <span class="gp-keycap ml-0.5 text-micro" aria-hidden="true">{shortcutTextLabel("⌘⌫", $hostPlatform.os)}</span>
        </button>
        <button type="button" class="gp-btn" data-variant="ghost" disabled={busy} onclick={() => (denying = false)}>Back</button>
      {:else}
        <button type="button" class="gp-btn" data-variant="primary" disabled={busy} aria-label="Allow {toolName}" aria-describedby={warnings} onclick={() => answer("allow")} title={inputHidden ? "Allow" : `Allow (${shortcutTextLabel("⌘↵", $hostPlatform.os)})`}>
          {#if busy && pendingDecision === "allow"}
            <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
          {:else}
            <Check size={12} aria-hidden="true" />
          {/if}
          Allow
          {#if !inputHidden}
            <span class="gp-keycap ml-0.5 text-micro" aria-hidden="true">{shortcutTextLabel("⌘↵", $hostPlatform.os)}</span>
          {/if}
        </button>
        {#if rulePreview}
          <button
            type="button"
            class="gp-btn"
            disabled={busy}
            data-allow-session
            onclick={() => answer("allow_session")}
            title="Approve this call and auto-approve matching calls for this session"
          >
            {#if busy && pendingDecision === "allow_session"}
              <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
            {:else}
              <Check size={12} aria-hidden="true" />
            {/if}
            Allow matching in session
          </button>
        {/if}
        <button type="button" class="gp-btn" disabled={busy} aria-label="Deny {toolName}" onclick={() => { denying = true; void tick().then(() => denyNoteEl?.focus()); }} title="Deny ({shortcutTextLabel('⌘⌫', $hostPlatform.os)})">
          Deny
          <span class="gp-keycap ml-0.5 text-micro" aria-hidden="true">{shortcutTextLabel("⌘⌫", $hostPlatform.os)}</span>
        </button>
      {/if}
      {#if error}<span class="text-meta text-danger" role="alert">{error}</span>{/if}
    </footer>
  </div>
</section>

<style>
  .mavi-approval {
    border-color: rgb(var(--c-warn) / 0.65);
  }
  .mavi-approval:focus {
    outline: 2px solid rgb(var(--c-accent));
    outline-offset: 2px;
  }
  .mavi-approval-head {
    padding: 10px 16px;
    border-bottom: 1px solid rgb(var(--c-warn) / 0.35);
  }
  .mavi-approval-body {
    padding: 14px 16px;
  }
  .mavi-file {
    margin-top: 8px;
  }
  .mavi-fields {
    margin: 10px 0 0;
    display: grid;
    gap: 8px;
  }
  .mavi-command-copy {
    --mavi-command-end: 36px;
  }
  .mavi-copy-anchor {
    position: absolute;
    top: 4px;
    right: 4px;
  }
  .mavi-proposed {
    max-height: 22rem;
    overflow: auto;
  }
  .mavi-proposed-compact {
    max-height: 9rem;
  }
  .mavi-proposed:focus-visible {
    /* Transparent, so that forced colours still draw an outline. */
    outline: 2px solid transparent;
    box-shadow: var(--ring-focus);
  }
  .mavi-rule-preview {
    padding: 8px 10px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.45);
    border: 1px solid var(--gp-edge);
  }
</style>
