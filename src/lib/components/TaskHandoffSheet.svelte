<script lang="ts">
  /**
   * Hand one saved task to a coding agent, from the board.
   *
   * The panel inside the editor could only be reached by opening a task and
   * scrolling past every other field; this is the same launch, two clicks from
   * a card. "The same" is literal: the form is `TaskHandoffForm`, shared with
   * the editor's Agent pane, so the checkout it resolves, the gate it applies,
   * the revision it re-reads and the settings it remembers cannot drift
   * between the two places a run can start.
   *
   * Nothing launches on open. The sheet shows exactly what it will run, in
   * which directory, under which permission mode, and waits.
   */
  import { untrack } from "svelte";
  import { Bot } from "@lucide/svelte";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import Dialog from "./Dialog.svelte";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { hostPlatform } from "../stores/platformStore";
  import TaskHandoffForm from "./TaskHandoffForm.svelte";
  import type { Repository, TaskCard, TaskRun } from "../workbench/client";
  import {
    PROVIDER_LABELS,
    describeHandoff,
    reconcileHandoff,
    type HandoffGate,
    type HandoffSettings,
  } from "../workbench/taskHandoff";
  import type { OpenTabRef } from "../workbench/openMembership";

  let {
    card: openedCard,
    settings: initialSettings,
    repositories,
    openTabs = [],
    onClose,
    onLaunched,
  }: {
    card: TaskCard;
    settings: HandoffSettings;
    repositories: Repository[];
    openTabs?: OpenTabRef[];
    onClose: () => void;
    onLaunched: (run: TaskRun) => void;
  } = $props();

  // One snapshot per opening: the sheet owns its own working copy, so a board
  // refresh underneath it cannot re-point a launch that is being configured.
  // The card is held the same way. The host closes the sheet by nulling the
  // state `card` is read from, and this component outlives that until the
  // next flush; a getter left pointing at it would hand the form a null task.
  const card = untrack(() => openedCard);
  const opened = untrack(() => reconcileHandoff(initialSettings));
  let settings = $state<HandoffSettings>(opened);
  let gate = $state<HandoffGate>({ ok: false, reason: "" });
  let busy = $state(false);
  let pending = $state(false);
  /**
   * Set once the store has accepted a preparation.
   *
   * Everything after that point — starting a managed session, opening a terminal —
   * can fail without the attempt ceasing to exist. Pressing launch again here
   * would build a new preparation identity and leave two runs for one
   * intention, so the sheet stops offering it and says where the attempt is.
   */
  let prepared = $state(false);
  let form = $state<{ launch: () => Promise<void> }>();
  /**
   * Closing is refused only while a preparation is in flight. Once the store
   * accepted it, its start belongs to `startPreparedAttempt`, which finishes
   * whether or not this sheet is open, so there is nothing left to wait for.
   */
  const closable = $derived(!busy || prepared);

  /**
   * The one way this sheet launches, for the button and the shortcut alike.
   * After a preparation the footer offers Done, not Launch, and the shortcut
   * must agree: the form's own gate passes again once the attempt is accepted.
   */
  function launch() {
    if (prepared || busy || !gate.ok) return;
    void form?.launch();
  }

  function onKey(event: KeyboardEvent) {
    event.stopPropagation();
    if ((event.metaKey || event.ctrlKey) && event.key === "Enter") { event.preventDefault(); launch(); }
  }
</script>

<Dialog
  open={true}
  size="md"
  layer="prompt"
  portal
  dismissable={closable}
  scrimDismiss={false}
  ariaLabel="Send task to an agent"
  closeLabel="Close agent handoff"
  testId="task-handoff"
  cardStyle="width: min(520px, 100%); max-width: none;"
  onkeydown={onKey}
  onclose={onClose}
>
  {#snippet title()}
    <span class="title-row"><Bot size={14} class="text-accent shrink-0" /> Send to agent</span>
  {/snippet}

  {#snippet subtitle()}
    <span class="title block" title={card.title}>{card.title}</span>
    <span class="meta block">Saved revision {card.revision} · {describeHandoff(settings)}</span>
  {/snippet}

  <div class="body" use:scrollEdgeFade>
    <TaskHandoffForm
      bind:this={form}
      bind:settings
      taskId={card.id}
      revision={card.revision}
      repositoryIds={card.repository_ids}
      primaryRepositoryId={card.primary_repository_id}
      {repositories}
      {openTabs}
      {onLaunched}
      onGate={(next) => { gate = next; }}
      onBusy={(next) => { busy = next; }}
      onPending={(next) => { pending = next; }}
      onPrepared={() => { prepared = true; }}
    />
  </div>

  {#snippet footer()}
    <div class="footer-row">
      {#if prepared}
        <span class="meta gate">{busy ? "Run prepared and starting. Closing this sheet does not stop it." : "Run prepared. Resume or cancel it from this task's Agents tab."}</span>
        <button type="button" class="gp-btn" data-variant="primary" onclick={onClose}>Done</button>
      {:else}
        <span class="meta gate">{gate.ok ? `${shortcutTextLabel("⌘↩", $hostPlatform.os)} to run` : gate.reason}</span>
        <button type="button" class="gp-btn" data-variant="secondary" disabled={busy} onclick={onClose}>Cancel</button>
        <button type="button" class="gp-btn" data-variant="primary" disabled={!gate.ok} onclick={launch}>
          {busy ? "Preparing…" : pending ? "Try preparing again" : settings.kind === "managed" ? `Start managed ${PROVIDER_LABELS[settings.provider]}` : `Run in ${PROVIDER_LABELS[settings.provider]}`}
        </button>
      {/if}
    </div>
  {/snippet}
</Dialog>

<style>
  .title-row{display:flex;align-items:center;gap:6px;font-size:var(--text-sm);font-weight:600}
  .title{margin:6px 0 2px;font-size:var(--text-xs);font-weight:500;color:rgb(var(--c-text));overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
  .meta{margin:0;font-size:var(--text-meta);color:rgb(var(--c-text-muted));line-height:1.5}
  .body{overflow:auto;scroll-padding-block:2rem}
  .footer-row{display:flex;width:100%;align-items:center;gap:10px}
  .gate{flex:1;min-width:0}
</style>
