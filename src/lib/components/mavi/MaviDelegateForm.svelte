<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" module>
  /** What the page's delegate form was opened for. */
  export interface DelegateFormRequest {
    parentKey: string;
    /** The start of the task, from the composer. */
    task: string;
    /** Set to review this delegation's result instead of starting new work. */
    reviewOf?: string;
  }
</script>

<script lang="ts">
  /**
   * Gives part of a thread's work to another agent. The host makes the
   * worktree, starts the agent and brings its result back; this only asks.
   * Modes stop at what the thread itself holds now. When the host refuses over
   * scope, its reason is shown with "Delegate anyway", for as long as the request
   * is the one it refused; no other refusal can be overridden from here.
   */
  import { untrack } from "svelte";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import {
    acpRefusal,
    delegateModes,
    inheritedMode,
    isForceable,
    MAX_TASK_BYTES,
    MAX_TITLE_CHARS,
    parseDelegateFiles,
    refusalText,
    ROLE_LABEL,
    type DelegateRequest,
    type DelegationRole,
  } from "../../mavi/delegation";
  import { MAVI_MODES, type MaviModeId } from "../../mavi/client";
  import { maviStore } from "../../mavi/store.svelte";
  import { providerLabel, sameProvider, type ProviderChoice, type ProviderOption } from "../../mavi/providers";
  import Dialog from "../Dialog.svelte";
  import MaviAgentFields from "./MaviAgentFields.svelte";

  let {
    open = $bindable(false),
    request,
    onDone,
    onclose,
  }: {
    open?: boolean;
    request: DelegateFormRequest | null;
    /** The delegation was accepted. */
    onDone?: (request: DelegateFormRequest) => void;
    onclose?: () => void;
  } = $props();

  const ROLES = ["general", "implementation", "research", "test"] as const satisfies readonly DelegationRole[];

  let task = $state("");
  let title = $state("");
  let role = $state<DelegationRole>("general");
  let pickedMode = $state<MaviModeId | "">("");
  let files = $state("");
  let model = $state("");
  /** The agent the person chose; until then `choice` is the one suggested. */
  let pickedAgent = $state<ProviderChoice | null>(null);
  let sending = $state(false);
  let error = $state<string | null>(null);
  /** The request the host refused over scope, as it was sent. */
  let refused = $state<string | null>(null);
  let taskEl: HTMLTextAreaElement | undefined = $state();

  let parent = $derived(request ? maviStore.record(request.parentKey) : undefined);
  let parentMode = $derived((parent && maviStore.summaryOf(parent)?.mode) || parent?.mode || "inspect");
  let modes = $derived(delegateModes(parentMode));
  let inherited = $derived(MAVI_MODES.find((m) => m.id === inheritedMode(parentMode))!);
  let reviewed = $derived(request?.reviewOf ? (maviStore.delegations[request.reviewOf] ?? null) : null);
  let reviewing = $derived(!!request?.reviewOf);
  /** The parent's mode can be lowered while the form is open, and takes the choice with it. */
  let mode = $derived(modes.some((m) => m.id === pickedMode) ? pickedMode : "");
  let options = $derived<ProviderOption[]>(
    maviStore.delegateAgents.map((a) => {
      const reason = a.available
        ? a.backend === "acp"
          ? acpRefusal(mode || inherited.id, reviewing)
          : null
        : (a.reason ?? "Not available here.");
      return {
        backend: a.backend,
        launcherId: a.launcher_id,
        label: a.label || providerLabel(a.backend, a.launcher_id),
        available: reason === null,
        reason,
      };
    }),
  );
  // A second pair of eyes is worth more from another agent than the author's own.
  let suggested = $derived.by<ProviderChoice | null>(() => {
    const usable = options.filter((o) => o.available);
    const author = reviewed ? { backend: reviewed.backend, launcherId: reviewed.launcher_id } : null;
    const own: ProviderChoice = { backend: parent?.backend ?? "claude", launcherId: parent?.launcherId ?? null };
    const first = usable.find((o) => (author ? !sameProvider(o, author) : sameProvider(o, own))) ?? usable[0];
    return first ? { backend: first.backend, launcherId: first.launcherId } : null;
  });
  let choice = $derived(pickedAgent ?? suggested);
  /** An agent picked first and ruled out by the mode after stays picked, with its reason, and cannot be sent. */
  let choiceUsable = $derived(!!choice && options.some((o) => o.available && sameProvider(o, choice)));
  let taskTooLong = $derived(new TextEncoder().encode(task).length > MAX_TASK_BYTES);
  let ready = $derived(!!parent && choiceUsable && task.trim().length > 0 && !taskTooLong && !sending);
  let parsedFiles = $derived(parseDelegateFiles(files));
  /** What the fields ask for now; null while they cannot be sent. */
  let body = $derived.by<Omit<DelegateRequest, "force"> | null>(() => {
    if (!request || !choice || "error" in parsedFiles) return null;
    return {
      parent_key: request.parentKey,
      task: task.trim(),
      ...(title.trim() ? { title: title.trim() } : {}),
      backend: choice.backend,
      ...(choice.launcherId ? { launcher_id: choice.launcherId } : {}),
      ...(model.trim() ? { model: model.trim() } : {}),
      ...(request.reviewOf ? { mode: "inspect" as const, review_of: request.reviewOf } : mode ? { mode } : {}),
      role,
      ...(parsedFiles.files.length > 0 ? { files: parsedFiles.files } : {}),
    };
  });
  // An edited request is one the host has not checked, so it is asked again first.
  let forceable = $derived(refused !== null && !!body && JSON.stringify(body) === refused);

  // Each opening starts from its own request; what was typed for another is not carried over.
  $effect(() => {
    if (!open || !request) return;
    const from = request;
    untrack(() => {
      const author = from.reviewOf ? maviStore.delegations[from.reviewOf] : undefined;
      task = author ? "Check whether this change does what was asked, and look for bugs and missing tests." : from.task;
      title = author ? `Review: ${author.title}`.slice(0, MAX_TITLE_CHARS) : "";
      role = author ? "review" : "general";
      pickedMode = "";
      files = "";
      model = "";
      error = null;
      refused = null;
      pickedAgent = null;
      // Installed agents change while the app runs, so the list is asked for again.
      void maviStore.refreshDelegations();
    });
  });
  async function submit(force: boolean) {
    if (!ready || !request) return;
    if ("error" in parsedFiles) {
      error = parsedFiles.error;
      return;
    }
    if (!body || (force && !forceable)) return;
    const from = request;
    const sent = body;
    sending = true;
    error = null;
    refused = null;
    try {
      await maviStore.delegate({ ...sent, force });
      open = false;
      onDone?.(from);
    } catch (e) {
      error = refusalText(e instanceof Error ? e.message : String(e));
      refused = isForceable(e) ? JSON.stringify(sent) : null;
    } finally {
      sending = false;
    }
  }
</script>

<Dialog
  bind:open
  size="lg"
  title={reviewing ? "Ask another agent to review" : "Delegate to another agent"}
  dismissable={!sending}
  initialFocus={() => taskEl ?? null}
  {onclose}
>
  <form
    id="mavi-delegate-form"
    class="flex flex-col gap-3"
    onsubmit={(event) => {
      event.preventDefault();
      void submit(false);
    }}
  >
    <p class="text-meta text-textMuted leading-relaxed">
      {#if reviewed}
        Reads the last commit of “{reviewed.title}” and reports whether it passes. It cannot change anything.
      {:else}
        It works in its own worktree, starting from this thread's last commit. Uncommitted changes are not included. Its result comes back to this thread when it finishes.
      {/if}
    </p>

    <label class="grid gap-1">
      <span class="gp-label">{reviewing ? "What to check" : "Task"}</span>
      <textarea
        bind:this={taskEl}
        bind:value={task}
        class="gp-field-multi w-full"
        rows="4"
        placeholder="Say what to do and how to tell it is done. The agent does not see this conversation."
        disabled={sending}
        aria-invalid={taskTooLong}
        onkeydown={(event) => {
          if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
            event.preventDefault();
            void submit(false);
          }
        }}
      ></textarea>
      {#if taskTooLong}<span class="text-meta text-danger" role="alert">The task is too long. Put the detail in a file and name it here.</span>{/if}
    </label>

    {#if options.length > 0}
      <MaviAgentFields {options} bind:choice={() => choice, (next) => (pickedAgent = next)} bind:model disabled={sending} />
    {:else if maviStore.delegationsState === "failed"}
      <p class="gp-notice gp-notice-error text-meta mx-0" role="alert">Couldn't read which agents are available: {maviStore.delegationsError}</p>
    {:else}
      <p class="text-meta text-textMuted" role="status">Looking for agents…</p>
    {/if}

    {#if !reviewing}
      <div class="mavi-delegate-pair">
        <label class="grid gap-1 min-w-0">
          <span class="gp-label">Permission mode</span>
          <select class="gp-select w-full" bind:value={() => mode, (next) => (pickedMode = next)} disabled={sending}>
            <option value="">{inherited.id === parentMode ? `Same as this thread (${inherited.label})` : `${inherited.label} (Bypass is never passed on)`}</option>
            {#each modes as m (m.id)}<option value={m.id}>{m.label}</option>{/each}
          </select>
        </label>
        <label class="grid gap-1 min-w-0">
          <span class="gp-label">Role</span>
          <select class="gp-select w-full" bind:value={role} disabled={sending}>
            {#each ROLES as r (r)}<option value={r}>{ROLE_LABEL[r]}</option>{/each}
          </select>
        </label>
      </div>
      <label class="grid gap-1">
        <span class="gp-label">Files it may change (optional)</span>
        <textarea
          bind:value={files}
          class="gp-field-multi font-mono w-full"
          rows="2"
          placeholder={"src/parser/\nsrc/lexer.ts"}
          spellcheck="false"
          disabled={sending}
        ></textarea>
        <span class="text-micro text-textMuted">One path per line, inside the repository. Used to warn when two threads would change the same files.</span>
      </label>
    {/if}
    <label class="grid gap-1">
      <span class="gp-label">Name (optional)</span>
      <input class="gp-field w-full" bind:value={title} maxlength={MAX_TITLE_CHARS} placeholder="Taken from the task" disabled={sending} />
    </label>

    {#if error}
      <div class="gp-notice gp-notice-error text-meta mx-0" role="alert">
        <p class="whitespace-pre-wrap select-text">{error}</p>
        {#if forceable}
          <p class="mt-1 text-textMuted">You can go ahead if you know the work will not collide.</p>
        {/if}
      </div>
    {/if}
  </form>

  {#snippet footer()}
    <button type="button" class="gp-btn" data-variant="ghost" disabled={sending} onclick={() => { open = false; onclose?.(); }}>Cancel</button>
    {#if forceable}
      <button type="button" class="gp-btn" disabled={!ready} data-testid="mavi-delegate-anyway" onclick={() => void submit(true)}>Delegate anyway</button>
    {/if}
    <button type="submit" form="mavi-delegate-form" class="gp-btn" data-variant="primary" disabled={!ready} data-testid="mavi-delegate-submit">
      {#if sending}<LoaderCircle size={12} class="animate-spin" aria-hidden="true" />{/if}
      <span>{reviewing ? "Start review" : "Delegate"}</span>
    </button>
  {/snippet}
</Dialog>

<style>
  .mavi-delegate-pair {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    gap: 12px;
  }
</style>
