<script lang="ts">
  import { onMount } from "svelte";
  import { Sparkles } from "@lucide/svelte";
  import Dialog from "./Dialog.svelte";
  import Skeleton from "./Skeleton.svelte";
  import { getTask, explainError, type LockableField, type Task } from "../workbench/client";
  import { hiddenTaskDetails, visibleHiddenDetails } from "../workbench/taskOrganize";
  import { bounded } from "../workbench/taskActions";
  import { askConfirm } from "../stores/modalStore";
  import TaskManviAssist from "./TaskManviAssist.svelte";
  import SettingToggle from "./SettingToggle.svelte";

  let {
    taskId,
    repoName,
    startRequest = 0,
    onClose,
    onApplied,
    onOpenEditor,
  }: {
    taskId: string;
    repoName: (id: string) => string | undefined;
    /**
     * Bumped by the board to start a draft as soon as this opens.
     *
     * Quick add's drafting mode lands here: the task is already saved and on
     * the board, and this sheet is where its suggestion is reviewed. Zero
     * means the reader opened the sheet themselves and nothing runs until
     * they ask.
     */
    startRequest?: number;
    onClose: () => void;
    onApplied: (task: Task) => void;
    onOpenEditor: (task: Task) => void;
  } = $props();

  let task = $state<Task | null>(null);
  let loading = $state(true);
  let busy = $state(false);
  /** Unsaved edits to the suggestion; `busy` covers them too (see `onEditing`). */
  let editing = $state(false);
  let confirming = false;
  let error = $state("");
  let showEmpty = $state(false);
  /** The draft title the suggestion edits; not `title`, which the Dialog title snippet below claims. */
  let draftTitle = $state("");
  let description = $state("");
  let lockedFields = $state<LockableField[]>([]);
  let disposed = false;
  const details = $derived(task ? hiddenTaskDetails(task, repoName) : []);
  const visibleDetails = $derived(visibleHiddenDetails(details, showEmpty));
  onMount(() => { void load(); return () => { disposed = true; }; });
  async function load() {
    loading = true; error = "";
    try {
      const loaded = await bounded(getTask(taskId));
      if (!disposed) {
        task = loaded;
        draftTitle = loaded.title;
        description = loaded.description;
        lockedFields = [...(loaded.locked_fields ?? [])];
      }
    } catch (cause) { if (!disposed) error = explainError(cause); }
    finally { if (!disposed) loading = false; }
  }

  /**
   * Whether the sheet may close, asking first when that would lose edits to
   * the suggestion. The board asks this before any route that replaces the
   * sheet, and the sheet's own close controls go through it too, so an edit
   * is never dropped by one door and guarded by another.
   */
  export async function canLeave(): Promise<boolean> {
    if (confirming) return false;
    if (busy && !editing) { error = "Wait for the suggestion to finish before leaving."; return false; }
    if (!editing) return true;
    confirming = true;
    try {
      return await askConfirm({ title: "Discard suggestion edits?", message: "Your edits to the suggestion have not been saved and will be lost.", confirmLabel: "Discard edits", cancelLabel: "Keep editing", destructive: true });
    } finally { confirming = false; }
  }
  async function openEditor() {
    const current = task;
    if (current && await canLeave()) onOpenEditor(current);
  }
</script>

<!--
  Portaled like the other two task dialogs so a right-edge drawer cannot be
  clipped by a `contain:paint` ancestor pane.
-->
<Dialog
  open={true}
  portal
  size="sheet"
  dismissable={!busy || editing}
  beforeClose={canLeave}
  onclose={onClose}
  cardClass="max-w-(--gp-task-sheet-w)! text-xs"
  bodyClass="overflow-y-auto px-5 py-4 space-y-4"
  footerClass="justify-between!"
  subtitle={startRequest > 0
    ? "Task saved. A title and description are being drafted for you to accept or reject."
    : "Review hidden fields, then let Manvi rewrite title and description."}
>
  {#snippet title()}
    <span class="inline-flex items-center gap-1.5 text-sm">
      <Sparkles size={14} class="text-accent shrink-0" />
      <span>Quick Enhance</span>
    </span>
  {/snippet}

      {#if loading}<div role="status" aria-label="Loading task"><Skeleton variant="text" count={3} /></div>{/if}
      {#if error}<div role="alert" class="gp-notice" data-tone="danger">{error}</div>{/if}
      {#if task}
        <div>
          <h3 class="gp-label mb-1">Task</h3>
          <p class="font-medium text-textPrimary wrap-break-word">{task.title}</p>
          <p class="text-meta text-textMuted mt-0.5">Primary repository: {repoName(task.primary_repository_id) ?? task.primary_repository_id}</p>
          <p class="text-meta text-textMuted mt-0.5">Revision {task.revision} · {task.status.replace("_", " ")}</p>
        </div>
        <div class="space-y-2">
          <div class="flex items-center justify-between gap-2">
            <h3 class="gp-label">Hidden on the board</h3>
          </div>
          <SettingToggle
            label="Show empty fields"
            description="Owner, due date, labels, locks, and extra repositories stay off until they have a value."
            checked={showEmpty}
            onchange={(next) => { showEmpty = next; }}
          />
          {#each visibleDetails as row (row.key)}
            <div>
              <p class="text-meta text-textMuted">{row.label}</p>
              <pre class="mt-0.5 whitespace-pre-wrap wrap-break-word max-h-32 overflow-auto rounded-lg border border-edge bg-background/50 px-2 py-1.5 {row.empty ? 'text-textMuted' : ''}">{row.value}</pre>
            </div>
          {/each}
          {#if visibleDetails.length === 0}<p class="text-textMuted">No extra fields are filled in. Toggle empty fields to inspect them.</p>{/if}
        </div>
        <TaskManviAssist
          {task}
          {startRequest}
          bind:title={draftTitle}
          bind:description
          bind:lockedFields
          repositoryIds={task.repository_ids}
          disabled={loading}
          quick
          onApplied={(saved) => { task = saved; draftTitle = saved.title; description = saved.description; lockedFields = [...(saved.locked_fields ?? [])]; onApplied(saved); }}
          onBusy={(value) => { busy = value; }}
          onEditing={(value) => { editing = value; }}
        />
      {/if}

  {#snippet footer()}
    <button type="button" class="gp-btn" disabled={!task || (busy && !editing)} onclick={() => void openEditor()}>Open full editor</button>
  {/snippet}
</Dialog>
