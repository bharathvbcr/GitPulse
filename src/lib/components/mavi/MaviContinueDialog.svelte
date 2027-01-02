<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * "Continue with another agent": ends this thread's agent and starts another
   * in the same worktree, with a recap of the conversation waiting beside the
   * new thread's composer. Says before anything ends what does not carry over.
   */
  import { untrack } from "svelte";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import { MAVI_MODES, type MaviModeId } from "../../mavi/client";
  import { DELEGATIONS_UNKNOWN, undelivered } from "../../mavi/delegation";
  import { canContinueWithAgent, continueWithAgent, isSameAgent } from "../../mavi/handoff";
  import { acpLaunchers } from "../../mavi/launchers.svelte";
  import { canResumeConversation, noResumeNote, providerLabel, sameProvider, type ProviderChoice, type ProviderOption } from "../../mavi/providers";
  import { maviStore } from "../../mavi/store.svelte";
  import { toastStore } from "../../stores/toastStore";
  import Checkbox from "../Checkbox.svelte";
  import Dialog from "../Dialog.svelte";
  import MaviAgentFields from "./MaviAgentFields.svelte";

  let {
    open = $bindable(false),
    threadKey,
    paneId,
    onDone,
    onclose,
  }: {
    open?: boolean;
    threadKey: string | null;
    paneId?: string;
    onDone?: (key: string) => void;
    onclose?: () => void;
  } = $props();

  let choice = $state<ProviderChoice | null>(null);
  let model = $state("");
  let mode = $state<MaviModeId>("ask");
  let acknowledged = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  let record = $derived(threadKey ? maviStore.record(threadKey) : undefined);
  let summary = $derived(record ? maviStore.summaryOf(record) : null);
  let running = $derived(!!summary && summary.phase !== "ended");
  let fromLabel = $derived(record ? providerLabel(record.backend ?? "claude", record.launcherId, acpLaunchers.profiles) : "");
  let toLabel = $derived(choice ? providerLabel(choice.backend, choice.launcherId, acpLaunchers.profiles) : "another agent");
  let allowed = $derived(record ? canContinueWithAgent(record) : { ok: false as const, reason: "That thread is gone." });
  /** Results still on their way to this thread's agent: they do not follow to the next one. */
  let waiting = $derived(threadKey ? undelivered(maviStore.delegationsFor(threadKey)) : []);
  // The host's list says which agents are installed; without it each is offered
  // and a missing one is refused with its reason when it is started.
  let options = $derived<ProviderOption[]>(
    acpLaunchers.options.map((option) => {
      const known = maviStore.delegateAgents.find((a) => sameProvider({ backend: a.backend, launcherId: a.launcher_id }, option));
      return known && !known.available ? { ...option, available: false, reason: known.reason ?? "Not available here." } : option;
    }),
  );
  let ready = $derived(allowed.ok && !!choice && !busy && (mode !== "bypass" || acknowledged));

  // Before the dialog renders: it focuses the checked agent as it mounts, so the choice has to be made by then.
  $effect.pre(() => {
    if (!open || !threadKey) return;
    untrack(() => {
      void acpLaunchers.load();
      model = "";
      error = null;
      acknowledged = false;
      mode = (record?.mode as MaviModeId | undefined) ?? "ask";
      const first = options.find((o) => o.available && record && !isSameAgent(record, o));
      choice = first ? { backend: first.backend, launcherId: first.launcherId } : null;
    });
  });

  async function start() {
    if (!ready || !threadKey || !choice) return;
    busy = true;
    error = null;
    try {
      const result = await continueWithAgent(threadKey, {
        ...choice,
        model: model.trim() || undefined,
        mode,
        acknowledged: mode === "bypass" ? acknowledged : false,
        paneId,
      });
      if (!result.ok) {
        error = result.reason;
        return;
      }
      if (result.note) toastStore.info(result.note);
      open = false;
      if (result.key) onDone?.(result.key);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      busy = false;
    }
  }
</script>

<Dialog bind:open size="lg" title="Continue with another agent" dismissable={!busy} initialFocus={() => document.querySelector<HTMLElement>("#mavi-continue-form input:checked")} {onclose}>
  <form
    id="mavi-continue-form"
    class="flex flex-col gap-3"
    onsubmit={(event) => {
      event.preventDefault();
      void start();
    }}
  >
    {#if record}
      <p class="text-xs font-medium text-textPrimary truncate" title={record.title}>{record.title}</p>
    {/if}
    <p class="text-meta text-textMuted leading-relaxed">
      {running ? `Ends ${fromLabel} here and starts` : "Starts"} {toLabel} in the same worktree. The new agent gets a recap of this conversation with your next message; it does not get the full history or this agent's memory of it.
    </p>
    <MaviAgentFields {options} bind:choice bind:model disabled={busy} />
    {#if acpLaunchers.error}
      <p class="text-meta text-warn" role="status">Couldn't read your custom launchers: {acpLaunchers.error}</p>
    {/if}
    <label class="grid gap-1">
      <span class="gp-label">Permission mode</span>
      <select class="gp-select w-full" bind:value={mode} disabled={busy} onchange={() => (acknowledged = false)}>
        {#each MAVI_MODES as m (m.id)}<option value={m.id}>{m.label}</option>{/each}
      </select>
    </label>
    {#if mode === "bypass"}
      <div class="gp-notice mx-0" data-tone="danger" role="alert">
        <Checkbox
          label="I understand the agent will run any command and edit any file without asking."
          checked={acknowledged}
          onchange={(next) => (acknowledged = next)}
        />
      </div>
    {/if}
    {#if record && !canResumeConversation(record.backend ?? "claude", summary?.capabilities ?? record.capabilities)}
      <p class="gp-notice text-meta mx-0" data-tone="warn" role="status">{noResumeNote(fromLabel)}</p>
    {/if}
    {#if summary && running && summary.background_tasks > 0}
      <p class="gp-notice text-meta mx-0" data-tone="warn" role="status">
        {summary.background_tasks === 1 ? "A background task is" : `${summary.background_tasks} background tasks are`} still running and end with {fromLabel}.
      </p>
    {/if}
    {#if waiting.length > 0}
      <p class="gp-notice text-meta mx-0" data-tone="warn" role="status" data-testid="mavi-continue-undelivered">
        {fromLabel} has not been given {waiting.length === 1 ? "the result" : "the results"} of {waiting.map((d) => `“${d.title}”`).join(", ")}, and {toLabel} will not get {waiting.length === 1 ? "it" : "them"} either. Send {waiting.length === 1 ? "it" : "them"} first, or find {waiting.length === 1 ? "it" : "them"} later in this thread's Delegated list.
      </p>
    {/if}
    {#if threadKey && maviStore.delegationsUnknown(threadKey)}
      <p class="gp-notice text-meta mx-0" data-tone="warn" role="status">{DELEGATIONS_UNKNOWN}</p>
    {/if}
    {#if !allowed.ok}
      <p class="gp-notice text-meta mx-0" data-tone="warn" role="status">{allowed.reason}</p>
    {/if}
    {#if error}<p class="gp-notice gp-notice-error text-meta mx-0" role="alert">{error}</p>{/if}
  </form>
  {#snippet footer()}
    <button type="button" class="gp-btn" data-variant="ghost" disabled={busy} onclick={() => { open = false; onclose?.(); }}>Cancel</button>
    <button type="submit" form="mavi-continue-form" class="gp-btn" data-variant="primary" disabled={!ready} data-testid="mavi-continue-submit">
      {#if busy}<LoaderCircle size={12} class="animate-spin" aria-hidden="true" />{/if}
      <span>{running ? `End ${fromLabel} and continue` : `Continue with ${toLabel}`}</span>
    </button>
  {/snippet}
</Dialog>
