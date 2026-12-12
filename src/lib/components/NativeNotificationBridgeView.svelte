<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { describeError } from "../ui/copy/describeFailure";
  import { isTauri } from "../platform";
  import { createListenerTracker } from "../dom/listenerTracker";
  import { LAYERS } from "../ui/layers";
  import { fade } from "svelte/transition";
  import { backdropFadeOut } from "../ui/transitions";
  import Dialog from "./Dialog.svelte";
  import Logo from "./Logo.svelte";
  import type { Attention, NotificationDelivery, Repository, Task, WorkspaceCard } from "../workbench/client";
  let {
    initialCurrent = null,
    initialNotice = null,
    initialError = "",
  }: {
    initialCurrent?: NotificationDelivery | null;
    initialNotice?: Attention | null;
    initialError?: string;
  } = $props();
  let current = $state<NotificationDelivery | null>(untrack(() => initialCurrent)), notice = $state<Attention | null>(untrack(() => initialNotice)), task = $state<Task | null>(null);
  let repositories = $state<Repository[]>([]), workspaces = $state<WorkspaceCard[]>([]);
  let Editor = $state<typeof import("./TaskEditor.svelte").default | null>(null);
  let editorRef = $state<{ canLeave: () => Promise<boolean> } | null>(null);
  let error = $state(untrack(() => initialError)), busy = $state(false);
  let dialogOpen = $state(Boolean(untrack(() => initialCurrent)));
  let disposed = false, loading = false, again = false;
  $effect(() => { dialogOpen = Boolean(current); });
  async function receive() {
    if (disposed || current || !isTauri()) return;
    if (loading) { again = true; return; }
    loading = true;
    try {
      const client = await import("../workbench/client");
      const activation = await client.pendingNotificationActivation();
      if (disposed) return;
      // The read worked, so an earlier failure's card no longer describes anything.
      error = "";
      if (!activation) return;
      current = activation; error = "";
      const latest = await client.getAttention(activation.id);
      if (disposed) return;
      if (latest.task_id !== activation.task_id) throw new Error("Notification target does not match its saved delivery.");
      notice = latest;
      if (latest.target_status === "task_deleted" || latest.target_status === "unavailable") return;
      const value = await client.getTask(latest.task_id);
      const [repos, workspace, editor] = await Promise.all([
        Promise.all(value.repository_ids.map((id) => client.getRepository(id))),
        value.home_workspace_id ? client.getWorkspace(value.home_workspace_id) : Promise.resolve(null),
        import("./TaskEditor.svelte"),
      ]);
      if (disposed) return;
      task = value; repositories = repos; workspaces = workspace ? [{ ...workspace, repository_count: workspace.repository_ids.length }] : []; Editor = editor.default;
    } catch (cause) { if (!disposed) error = cause instanceof Error ? describeError(cause, "notification-bridge") : "Couldn't open the saved notification. Open the activity inbox."; }
    finally { loading = false; if (again) { again = false; void receive(); } }
  }
  async function close() {
    if (!current || busy) return; busy = true; error = "";
    try {
      const { acknowledgeNotification } = await import("../workbench/client");
      await acknowledgeNotification(current.id);
      if (disposed) return;
      current = null; task = null; notice = null; Editor = null;
      await receive();
    } catch (cause) {
      if (!disposed) {
        error = cause instanceof Error ? describeError(cause, "notification-bridge") : "Couldn't acknowledge this notification. Try closing again.";
        dialogOpen = true;
      }
    }
    finally { if (!disposed) busy = false; }
  }
  onMount(() => {
    if (!isTauri()) return;
    const listeners = createListenerTracker();
    void receive();
    void listen("workbench-notification-open", () => { void receive(); }).then((unlisten) => {
      listeners.track(unlisten);
      if (!listeners.disposed) void receive();
    }).catch(() => { if (!disposed) error = "Native activation updates are unavailable. Open the activity inbox."; });
    const focus = () => { void receive(); }; window.addEventListener("focus", focus);
    listeners.track(() => window.removeEventListener("focus", focus));
    return () => { disposed = true; listeners.dispose(); };
  });
</script>

{#if current}
  <Dialog bind:open={dialogOpen} size="lg" dismissable={!busy} beforeClose={() => (editorRef ? editorRef.canLeave() : true)} onclose={() => { void close(); }}>
    {#snippet title()}
      <span class="receipt-head flex items-center gap-2"><span class="receipt-logo inline-flex shrink-0" aria-hidden="true"><Logo size={20} variant="badge" /></span><strong class="min-w-0 break-words">{notice?.title || "Waylode activity"}</strong></span>
    {/snippet}
    <div class="native-activation flex flex-col gap-3 text-textPrimary [&_.task-editor]:w-full [&_.task-editor]:box-border [&_.task-editor]:border-l-0 [&_.task-editor]:flex-1 [&_.task-editor]:min-h-0 [&_.task-editor]:overflow-hidden">
      <div class="receipt shrink-0 pb-1 text-xs"><p class="text-textMuted leading-relaxed">{notice?.target_status === "current" ? "Opened from a desktop notification. Review and task acceptance remain your decision." : notice ? `This notification’s target is ${notice.target_status.replaceAll("_", " ")}. Available task details show the current saved version.` : "Resolving the saved notification…"}</p>{#if error}<p role="alert" class="text-danger">{error}</p>{/if}{#if !task}<button type="button" class="gp-btn" onclick={close} disabled={busy}>Close notification</button>{/if}</div>
      {#if Editor && task}<Editor bind:this={editorRef} value={task} {repositories} {workspaces} onSaved={(value) => { task = value; }} onClose={() => { void close(); }} />{/if}
    </div>
  </Dialog>
{:else if error}<div class="activation-error gp-card shadow-float fixed bottom-7.5 right-5 max-w-90 p-3 text-xs flex items-center gap-2" style:z-index={LAYERS.MODAL} role="status" out:fade={backdropFadeOut()}><span class="receipt-logo inline-flex shrink-0" aria-hidden="true"><Logo size={16} variant="badge" /></span><span class="activation-error-body flex-1 min-w-0 break-words">{error}</span> <button type="button" class="gp-btn" onclick={() => { error = ""; }}>Dismiss</button></div>{/if}
