<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The threads this one delegated, beside its composer: what each is doing,
   * and what came back. A thread waiting for the person stays in view even
   * when the list is folded, and "Open" leads to its own request: answering
   * for a child from here would hide which agent is being allowed to do what.
   *
   * What is not known is said: a result nobody reviewed is "Not verified",
   * and an impact that could not be worked out is unknown, never "none".
   */
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Columns2 from "@lucide/svelte/icons/columns-2";
  import MessageSquare from "@lucide/svelte/icons/message-square";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import ScanSearch from "@lucide/svelte/icons/scan-search";
  import Send from "@lucide/svelte/icons/send";
  import ShieldQuestion from "@lucide/svelte/icons/shield-question";
  import Square from "@lucide/svelte/icons/square";
  import TriangleAlert from "@lucide/svelte/icons/triangle-alert";
  import { askConfirm } from "../../stores/modalStore";
  import { toastStore } from "../../stores/toastStore";
  import { MAVI_MODES } from "../../mavi/client";
  import { acpLaunchers } from "../../mavi/launchers.svelte";
  import { canResumeConversation, noResumeNote, providerLabel } from "../../mavi/providers";
  import { maviStore } from "../../mavi/store.svelte";
  import { elapsed } from "../../mavi/progress";
  import {
    DELEGATION_STATUS_LABEL,
    ROLE_LABEL,
    delegationsHeadline,
    delegationTone,
    deliveryLine,
    impactLine,
    isUnfinished,
    recordLine,
    reviewBlocked,
    reviewLine,
    type Delegation,
  } from "../../mavi/delegation";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";
  import Checkbox from "../Checkbox.svelte";
  import MarkdownBody from "../MarkdownBody.svelte";
  import MaviProviderIcon from "./MaviProviderIcon.svelte";

  let {
    threadKey,
    running,
    onOpen,
    onReview,
  }: {
    threadKey: string;
    /** This thread's own agent is running, so a result can be sent to it. */
    running: boolean;
    /** Shows a child beside this thread; `toRequest` brings its open request into view. */
    onOpen: (childKey: string, toRequest: boolean) => void;
    onReview: (delegationId: string) => void;
  } = $props();

  const uid = $props.id();
  const FILES_SHOWN = 12;

  let list = $derived(maviStore.delegationsFor(threadKey));
  let untracked = $derived(maviStore.delegationsState === "loading" ? [] : maviStore.untrackedChildren(threadKey));
  /** Unknown is not "none": a list that could not be read is said, with a way to ask again. */
  let unread = $derived(maviStore.delegationsState === "failed" && maviStore.delegationsUnknown(threadKey));
  let retrying = $state(false);
  let headline = $derived(
    [delegationsHeadline(list), untracked.length > 0 ? `${untracked.length} earlier` : ""].filter(Boolean).join(" · "),
  );
  /** Folded until asked for: the conversation matters more. */
  let expanded = $state(false);
  let shown = $derived(expanded ? list : list.filter((d) => d.status === "needs_you" || d.delivery === "held"));

  let openRows = $state<Record<string, boolean>>({});
  let messaging = $state<string | null>(null);
  let messageText = $state("");
  let interrupt = $state(false);
  let busy = $state<string | null>(null);
  let notes = $state<Record<string, string>>({});

  let now = $state(Date.now());
  let ticking = $derived(shown.some(isUnfinished));
  $effect(() => {
    if (!ticking) return;
    now = Date.now();
    return createAdaptiveTimer(() => (now = Date.now()), 1000);
  });

  function agentLabel(d: Delegation): string {
    const listed = maviStore.delegateAgents.find((a) => a.backend === d.backend && a.launcher_id === d.launcher_id)?.label;
    return listed || providerLabel(d.backend, d.launcher_id, acpLaunchers.profiles);
  }

  function modeLabel(id: string): string {
    return MAVI_MODES.find((m) => m.id === id)?.label ?? id;
  }

  function time(d: Delegation): string {
    if (d.status === "queued") return `queued ${elapsed(d.created_at_ms, now)}`;
    return elapsed(d.started_at_ms, d.finished_at_ms ?? now);
  }

  function fileCount(d: Delegation): string {
    const n = d.outcome?.files.length ?? 0;
    return d.outcome ? `${n}${d.outcome.files_truncated ? "+" : ""} ${n === 1 ? "file" : "files"}` : "";
  }

  /** Why a message cannot be sent, or null. */
  function messageBlocked(d: Delegation): string | null {
    if (d.status === "queued" || d.status === "starting") return "It has not started yet.";
    if (isUnfinished(d)) return null;
    const listed = maviStore.delegateAgents.find((a) => a.backend === d.backend && a.launcher_id === d.launcher_id);
    return (listed?.can_resume ?? canResumeConversation(d.backend)) ? null : noResumeNote(agentLabel(d));
  }

  async function act(d: Delegation, run: () => Promise<void>): Promise<boolean> {
    if (busy) return false;
    busy = d.id;
    delete notes[d.id];
    try {
      await run();
      return true;
    } catch (e) {
      notes[d.id] = e instanceof Error ? e.message : String(e);
      return false;
    } finally {
      busy = null;
    }
  }

  async function retry() {
    if (retrying) return;
    retrying = true;
    try {
      await maviStore.refreshDelegations();
    } finally {
      retrying = false;
    }
  }

  async function stop(d: Delegation) {
    const ok = await askConfirm({
      title: "Stop this delegated thread",
      message: `Ends the agent working on “${d.title}”.${d.worktree ? " What it changed stays in its worktree, and its conversation stays in the list." : ""}`,
      confirmLabel: "Stop it",
    });
    if (ok) await act(d, () => maviStore.stopDelegation(d.id));
  }

  async function send(d: Delegation) {
    const text = messageText.trim();
    if (!text) return;
    if (await act(d, () => maviStore.messageDelegation(d.id, text, interrupt && d.status === "working"))) {
      if (messaging === d.id) messaging = null;
      messageText = "";
      interrupt = false;
      toastStore.info(`Sent to “${d.title}”.`);
    }
  }

  function toggleMessage(d: Delegation) {
    messaging = messaging === d.id ? null : d.id;
    messageText = "";
    interrupt = false;
    if (messaging) openRows[d.id] = true;
  }
</script>

{#if list.length > 0 || untracked.length > 0 || unread}
  <div class="mavi-lane w-full">
    <section class="mavi-delegates gp-card text-meta" aria-label="Delegated threads" data-testid="mavi-delegates">
      {#if unread}
        <div class="mavi-delegates-unread flex flex-wrap items-center gap-2" data-testid="mavi-delegates-unread">
          <span class="mavi-delegates-unread-text text-warn min-w-0" role="status">Couldn't read this thread's delegated threads, so some may be running: {maviStore.delegationsError}</span>
          <button type="button" class="gp-btn shrink-0 ml-auto" data-size="sm" disabled={retrying} onclick={() => void retry()}>
            <RefreshCw size={11} class={retrying ? "animate-spin" : ""} aria-hidden="true" /> <span>Try again</span>
          </button>
        </div>
      {/if}
      {#if list.length > 0 || untracked.length > 0}
        <button
          type="button"
          class="mavi-delegates-head flex items-center gap-2 w-full text-left"
          aria-expanded={expanded}
          aria-controls="{uid}-list"
          onclick={() => (expanded = !expanded)}
        >
          <ChevronRight size={12} class="mavi-delegates-chevron shrink-0 text-textMuted {expanded ? 'mavi-delegates-open' : ''}" aria-hidden="true" />
          <span class="font-medium text-textPrimary shrink-0">Delegated</span>
          <span class="truncate text-textMuted" role="status">{headline}</span>
        </button>

        <ul id="{uid}-list" class="mavi-delegates-list" class:hidden={shown.length === 0 && !expanded}>
          {#each shown as d (d.id)}
            {@const rowOpen = !!openRows[d.id]}
            {@const child = maviStore.record(d.child_key)}
            {@const waiting = d.status === "needs_you"}
            {@const blocked = messageBlocked(d)}
            <li class="mavi-delegate rounded-lg" data-status={d.status} data-delegation={d.id}>
              <div class="flex flex-wrap items-start gap-2">
                <button
                  type="button"
                  class="mavi-delegate-main flex items-start gap-2 min-w-0 text-left"
                  aria-expanded={rowOpen}
                  aria-controls="{uid}-{d.id}"
                  onclick={() => (openRows[d.id] = !rowOpen)}
                >
                  <ChevronRight size={12} class="mavi-delegates-chevron shrink-0 mt-0.5 text-textMuted {rowOpen ? 'mavi-delegates-open' : ''}" aria-hidden="true" />
                  <span class="mt-0.5"><MaviProviderIcon backend={d.backend} size={13} label={agentLabel(d)} /></span>
                  <span class="min-w-0 flex-1">
                    <span class="flex flex-wrap items-center gap-x-1.5 gap-y-1 min-w-0">
                      <span class="text-xs text-textPrimary truncate min-w-0" title={d.title}>{d.title}</span>
                      <span class="gp-chip shrink-0" data-tone={delegationTone(d.status)}>
                        {#if waiting}<ShieldQuestion size={11} aria-hidden="true" />{/if}
                        {DELEGATION_STATUS_LABEL[d.status]}
                      </span>
                      {#if d.review}
                        <span class="gp-chip shrink-0" data-tone={d.review.verdict === "passed" ? "ok" : d.review.verdict === "failed" ? "danger" : "neutral"}>
                          {d.review.verdict === "passed" ? "Reviewed" : d.review.verdict === "failed" ? "Review failed" : "Not verified"}
                        </span>
                      {/if}
                    </span>
                    <span class="mavi-delegate-facts text-micro text-textMuted">
                      {#if time(d)}<span class="tabular-nums">{time(d)}</span>{/if}
                      {#if d.branch}<span class="font-mono truncate min-w-0" title={d.branch}>{d.branch}</span>{/if}
                      {#if fileCount(d)}<span>{fileCount(d)}</span>{/if}
                      {#if (d.scope?.overlaps.length ?? 0) > 0}<span class="text-warn">overlaps another thread</span>{/if}
                    </span>
                  </span>
                </button>
                {#if child}
                  <button
                    type="button"
                    class="gp-btn shrink-0 ml-auto"
                    data-size="sm"
                    data-variant={waiting ? "primary" : "ghost"}
                    aria-label={waiting ? `Open the request of ${d.title}` : `Open ${d.title} beside this conversation`}
                    title={waiting ? "Open its request" : "Open beside this conversation"}
                    onclick={() => onOpen(d.child_key, waiting)}
                  >
                    <Columns2 size={11} aria-hidden="true" /> <span>{waiting ? "Open request" : "Open beside"}</span>
                  </button>
                {/if}
              </div>

              {#if d.delivery === "held"}
                <div class="mavi-delegate-held flex flex-wrap items-center gap-2">
                  <span class="mavi-delegate-held-text text-textMuted min-w-0">{deliveryLine(d)}</span>
                  <button
                    type="button"
                    class="gp-btn shrink-0 ml-auto"
                    data-size="sm"
                    disabled={!running || busy !== null}
                    title={running ? "Send this result as a new turn" : "Resume this thread first"}
                    onclick={() => void act(d, () => maviStore.deliverDelegation(d.id))}
                  >
                    <Send size={11} aria-hidden="true" /> <span>Send result to agent</span>
                  </button>
                </div>
              {/if}

              <div id="{uid}-{d.id}" class="mavi-delegate-body flex flex-col gap-2.5" hidden={!rowOpen}>
                {#if rowOpen}
                  <p class="text-textMuted">{agentLabel(d)}{d.model ? ` · ${d.model}` : ""} · {modeLabel(d.mode)} · {ROLE_LABEL[d.role] ?? d.role}</p>
                  {#if d.error}<p class="text-danger whitespace-pre-wrap select-text" role="alert">{d.error}</p>{/if}
                  {#if d.result}
                    <div>
                      <span class="gp-label">What it reported</span>
                      <div class="mavi-delegate-result rounded-lg mt-1"><MarkdownBody source={d.result} class="text-meta text-textPrimary select-text" /></div>
                      {#if d.result_truncated}<p class="text-micro text-textMuted mt-1">Cut to fit. The whole answer is in its thread.</p>{/if}
                    </div>
                  {:else}
                    <div>
                      <span class="gp-label">Task</span>
                      <p class="mavi-delegate-result rounded-lg mt-1 whitespace-pre-wrap select-text text-textPrimary">{d.task}</p>
                    </div>
                  {/if}

                  {#if d.scope && (d.scope.overlaps.length > 0 || d.scope.warnings.length > 0)}
                    <ul class="flex flex-col gap-1">
                      {#each d.scope.overlaps as overlap (overlap.delegation_id)}
                        <li class="flex items-start gap-1.5 text-warn">
                          <TriangleAlert size={12} class="shrink-0 mt-0.5" aria-hidden="true" />
                          <span class="min-w-0">May change the same files as “{overlap.title}”: <span class="font-mono break-all">{overlap.files.join(", ")}</span></span>
                        </li>
                      {/each}
                      {#each d.scope.warnings as warning, i (i)}
                        <li class="flex items-start gap-1.5 text-textMuted">
                          <TriangleAlert size={12} class="shrink-0 mt-0.5" aria-hidden="true" />
                          <span class="min-w-0">{warning}</span>
                        </li>
                      {/each}
                    </ul>
                  {/if}

                  {#if !isUnfinished(d)}
                    <dl class="mavi-delegate-checks">
                      <dt>Changes</dt>
                      <dd>
                        {#if d.outcome}
                          {d.outcome.commits} {d.outcome.commits === 1 ? "commit" : "commits"}{d.outcome.uncommitted > 0 ? `, ${d.outcome.uncommitted} uncommitted` : ""}
                          {#if d.outcome.files.length > 0}
                            <span class="block font-mono text-micro text-textMuted break-all">
                              {d.outcome.files.slice(0, FILES_SHOWN).join(", ")}{d.outcome.files.length > FILES_SHOWN || d.outcome.files_truncated ? ", …" : ""}
                            </span>
                          {/if}
                        {:else}Not read yet.{/if}
                      </dd>
                      <dt>Impact</dt>
                      <dd>
                        {impactLine(d.outcome)}
                        {#if d.outcome?.impact_available && d.outcome.affected_tests.length > 0}
                          <span class="block font-mono text-micro text-textMuted break-all">
                            {d.outcome.affected_tests.slice(0, FILES_SHOWN).join(", ")}{d.outcome.affected_tests.length > FILES_SHOWN ? `, and ${d.outcome.affected_tests.length - FILES_SHOWN} more` : ""}
                          </span>
                        {/if}
                      </dd>
                      <dt>Review</dt>
                      <dd>
                        {reviewLine(d)}{#if d.review?.detail}<span class="block text-textMuted whitespace-pre-wrap">{d.review.detail}</span>{:else if !d.review && reviewBlocked(d)}<span class="block text-textMuted">{reviewBlocked(d)}</span>{/if}
                      </dd>
                      <dt>Board</dt>
                      <dd>{recordLine(d.record)}</dd>
                    </dl>
                    {#if d.delivery !== "held" && deliveryLine(d)}<p class="text-textMuted">{deliveryLine(d)}</p>{/if}
                  {/if}

                  <div class="flex flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={!!blocked || busy !== null}
                      title={blocked ?? "Send this thread's agent a message"}
                      aria-expanded={messaging === d.id}
                      onclick={() => toggleMessage(d)}
                    >
                      <MessageSquare size={11} aria-hidden="true" /> <span>Message</span>
                    </button>
                    {#if !isUnfinished(d) && !d.review_of}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={!!reviewBlocked(d)}
                        title={reviewBlocked(d) ?? "Start another agent that only reads, to check this commit"}
                        onclick={() => onReview(d.id)}
                      >
                        <ScanSearch size={11} aria-hidden="true" /> <span>Ask another agent to review</span>
                      </button>
                    {/if}
                    {#if isUnfinished(d)}
                      <button type="button" class="gp-btn" data-size="sm" disabled={busy !== null} onclick={() => void stop(d)}>
                        <Square size={11} aria-hidden="true" /> <span>Stop</span>
                      </button>
                    {/if}
                  </div>
                  {#if blocked && !isUnfinished(d)}<p class="text-micro text-textMuted">{blocked}</p>{/if}

                  {#if messaging === d.id}
                    <form
                      class="flex flex-col gap-2"
                      onsubmit={(event) => {
                        event.preventDefault();
                        void send(d);
                      }}
                    >
                      <textarea
                        class="gp-field-multi w-full"
                        rows="2"
                        bind:value={messageText}
                        aria-label="Message to {d.title}"
                        placeholder={isUnfinished(d) ? "Sent when its turn ends" : "Continues its conversation in the same worktree"}
                        onkeydown={(event) => {
                          if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
                            event.preventDefault();
                            void send(d);
                          }
                        }}
                      ></textarea>
                      <div class="flex flex-wrap items-center gap-2">
                        {#if d.status === "working"}
                          <Checkbox label="Stop what it is doing and send now" checked={interrupt} onchange={(next) => (interrupt = next)} />
                        {/if}
                        <button type="submit" class="gp-btn ml-auto" data-size="sm" data-variant="primary" disabled={!messageText.trim() || busy !== null}>Send</button>
                      </div>
                    </form>
                  {/if}
                {/if}
              </div>
              {#if notes[d.id]}<p class="mavi-delegate-note text-danger" role="alert">{notes[d.id]}</p>{/if}
            </li>
          {/each}

          {#if expanded && untracked.length > 0}
            {#if !unread}
              <li class="mavi-delegate-note text-textMuted">
                Waylode restarted since these ran, so their results and checks are no longer tracked. Their threads and worktrees were not removed.
              </li>
            {/if}
            {#each untracked as record (record.key)}
              <li class="mavi-delegate rounded-lg flex items-center gap-2" data-status="untracked">
                <MaviProviderIcon backend={record.backend ?? "claude"} size={13} label={providerLabel(record.backend ?? "claude", record.launcherId, acpLaunchers.profiles)} />
                <span class="text-xs text-textPrimary truncate min-w-0 flex-1" title={record.title}>{record.title}</span>
                <span class="text-micro text-textMuted shrink-0">Result unknown</span>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-variant="ghost"
                  aria-label="Open {record.title} beside this conversation"
                  onclick={() => onOpen(record.key, false)}
                >
                  <Columns2 size={11} aria-hidden="true" /> <span>Open beside</span>
                </button>
              </li>
            {/each}
          {/if}
        </ul>
      {/if}
    </section>
  </div>
{/if}

<style>
  .mavi-lane {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 0 20px;
  }
  .mavi-delegates {
    container-type: inline-size;
    margin-top: 6px;
  }
  .mavi-delegates-unread {
    padding: 7px 12px;
  }
  .mavi-delegates-unread-text {
    flex: 1 1 13rem;
  }
  .mavi-delegates-head {
    padding: 7px 12px;
  }
  .mavi-delegates-list {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 4px;
    max-height: min(44vh, 30rem);
    overflow-y: auto;
    padding: 0 6px 6px;
  }
  .mavi-delegates-list.hidden {
    display: none;
  }
  .mavi-delegate {
    padding: 6px;
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-delegate[data-status="needs_you"] {
    border-color: rgb(var(--c-warn) / 0.65);
    background: rgb(var(--c-warn) / 0.06);
  }
  /* Full width before the button beside it squeezes the words: it wraps below. */
  .mavi-delegate-main {
    flex: 1 1 13rem;
  }
  .mavi-delegate-held-text {
    flex: 1 1 13rem;
  }
  .mavi-delegate-facts {
    display: flex;
    flex-wrap: wrap;
    column-gap: 10px;
    margin-top: 2px;
  }
  .mavi-delegate-held {
    padding: 6px 0 0 20px;
  }
  .mavi-delegate-body:not([hidden]) {
    padding: 8px 4px 4px 20px;
  }
  .mavi-delegate-body[hidden] {
    display: none;
  }
  .mavi-delegate-result {
    max-height: 14rem;
    overflow-y: auto;
    padding: 8px 10px;
    background: rgb(var(--c-bg) / 0.5);
    border: 1px solid var(--gp-edge-soft);
  }
  .mavi-delegate-checks {
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr);
    gap: 4px 12px;
  }
  .mavi-delegate-checks dt {
    color: rgb(var(--c-text-muted));
  }
  .mavi-delegate-checks dd {
    margin: 0;
    color: rgb(var(--c-text));
  }
  .mavi-delegate-note {
    padding: 4px 6px;
  }
  .mavi-delegates :global(.mavi-delegates-open) {
    transform: rotate(90deg);
  }
</style>
