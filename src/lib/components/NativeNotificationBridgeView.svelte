<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { describeError } from "../ui/copy/describeFailure";
  import { isTauri } from "../platform";
  import { createListenerTracker } from "../dom/listenerTracker";
  import { LAYERS } from "../ui/layers";
  import { fade, scale } from "svelte/transition";
  import { backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import Logo from "./Logo.svelte";
  import type {
    Attention,
    NotificationDelivery,
    Repository,
    Task,
    WorkspaceCard,
  } from "../workbench/client";
  let {
    initialCurrent = null,
    initialNotice = null,
    initialError = "",
  }: {
    initialCurrent?: NotificationDelivery | null;
    initialNotice?: Attention | null;
    initialError?: string;
  } = $props();
  let current = $state<NotificationDelivery | null>(untrack(() => initialCurrent)),
    notice = $state<Attention | null>(untrack(() => initialNotice)),
    task = $state<Task | null>(null);
  let repositories = $state<Repository[]>([]),
    workspaces = $state<WorkspaceCard[]>([]);
  let Editor = $state<typeof import("./TaskEditor.svelte").default | null>(null);
  let error = $state(untrack(() => initialError)),
    busy = $state(false);
  let disposed = false,
    loading = false,
    again = false;
  async function receive() {
    if (disposed || current || !isTauri()) return;
    if (loading) {
      again = true;
      return;
    }
    loading = true;
    try {
      const client = await import("../workbench/client");
      const activation = await client.pendingNotificationActivation();
      if (disposed) return;
      // The read worked, so an earlier failure's card no longer describes anything.
      error = "";
      if (!activation) return;
      current = activation;
      error = "";
      const latest = await client.getAttention(activation.id);
      if (disposed) return;
      if (latest.task_id !== activation.task_id)
        throw new Error("Notification target does not match its saved delivery.");
      notice = latest;
      if (latest.target_status === "task_deleted" || latest.target_status === "unavailable") return;
      const value = await client.getTask(latest.task_id);
      const [repos, workspace, editor] = await Promise.all([
        Promise.all(value.repository_ids.map((id) => client.getRepository(id))),
        value.home_workspace_id
          ? client.getWorkspace(value.home_workspace_id)
          : Promise.resolve(null),
        import("./TaskEditor.svelte"),
      ]);
      if (disposed) return;
      task = value;
      repositories = repos;
      workspaces = workspace
        ? [{ ...workspace, repository_count: workspace.repository_ids.length }]
        : [];
      Editor = editor.default;
    } catch (cause) {
      if (!disposed)
        error =
          cause instanceof Error
            ? describeError(cause, "notification-bridge")
            : "Couldn't open the saved notification. Open the activity inbox.";
    } finally {
      loading = false;
      if (again) {
        again = false;
        void receive();
      }
    }
  }
  async function close() {
    if (!current || busy) return;
    busy = true;
    error = "";
    try {
      const { acknowledgeNotification } = await import("../workbench/client");
      await acknowledgeNotification(current.id);
      if (disposed) return;
      current = null;
      task = null;
      notice = null;
      Editor = null;
      await receive();
    } catch (cause) {
      if (!disposed)
        error =
          cause instanceof Error
            ? describeError(cause, "notification-bridge")
            : "Couldn't acknowledge this notification. Try closing again.";
    } finally {
      if (!disposed) busy = false;
    }
  }
  onMount(() => {
    if (!isTauri()) return;
    const listeners = createListenerTracker();
    void receive();
    void listen("workbench-notification-open", () => {
      void receive();
    })
      .then((unlisten) => {
        listeners.track(unlisten);
        if (!listeners.disposed) void receive();
      })
      .catch(() => {
        if (!disposed)
          error = "Native activation updates are unavailable. Open the activity inbox.";
      });
    const focus = () => {
      void receive();
    };
    window.addEventListener("focus", focus);
    listeners.track(() => window.removeEventListener("focus", focus));
    return () => {
      disposed = true;
      listeners.dispose();
    };
  });
</script>

{#if current}
  <div
    class="native-activation gp-card gp-glass shadow-float"
    style:z-index={LAYERS.MODAL}
    role="dialog"
    aria-modal="true"
    aria-label="Notification review"
    tabindex="-1"
    use:trapFocus
    in:scale={cardScale()}
    out:scale={cardScaleOut()}
  >
    <div class="receipt">
      <div class="receipt-head">
        <!-- prettier-ignore -->
        <span class="receipt-logo" aria-hidden="true"><Logo size={20} variant="badge" /></span><strong>
          {notice?.title || "Waylode activity"}
        </strong>
      </div>
      <p>
        {notice?.target_status === "current"
          ? "Opened from a desktop notification. Review and task acceptance remain your decision."
          : notice
            ? `This notification’s target is ${notice.target_status.replaceAll("_", " ")}. Available task details show the current saved version.`
            : "Resolving the saved notification…"}
      </p>
      {#if error}<p role="alert">{error}</p>{/if}{#if !task}<button
          type="button"
          class="gp-btn"
          onclick={close}
          disabled={busy}
        >
          Close notification
        </button>{/if}
    </div>
    {#if Editor && task}<Editor
        value={task}
        {repositories}
        {workspaces}
        onSaved={(value) => {
          task = value;
        }}
        onClose={() => {
          void close();
        }}
      />{/if}
  </div>
{:else if error}<div
    class="activation-error gp-card shadow-float"
    style:z-index={LAYERS.MODAL}
    role="status"
    out:fade={backdropFadeOut()}
  >
    <span class="receipt-logo" aria-hidden="true"><Logo size={16} variant="badge" /></span><span
      class="activation-error-body"
    >
      {error}
    </span>
    <!-- prettier-ignore -->

    <button
      type="button"
      class="gp-btn" onclick={() => { error = ""; }}>Dismiss
    </button>
  </div>{/if}

<style>
  .native-activation {
    position: fixed;
    top: 48px;
    bottom: 24px;
    left: 0;
    right: 0;
    margin-inline: auto;
    width: min(620px, calc(100vw - 48px));
    overflow: hidden;
    display: flex;
    flex-direction: column;
    color: rgb(var(--c-text));
  }
  .native-activation :global(.task-editor) {
    width: 100%;
    box-sizing: border-box;
    border-left: 0;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
  .receipt {
    flex-shrink: 0;
    padding: 16px 20px;
    font-size: var(--text-xs);
    border-bottom: 1px solid rgb(var(--c-border));
  }
  .receipt-head {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-bottom: 4px;
  }
  .receipt-head strong {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .receipt-logo {
    display: inline-flex;
    flex-shrink: 0;
  }
  .receipt p {
    color: rgb(var(--c-text-muted));
    line-height: 1.5;
  }
  .activation-error {
    position: fixed;
    bottom: 30px;
    right: 20px;
    max-width: 360px;
    padding: 12px;
    font-size: var(--text-xs);
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .activation-error-body {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  [role="alert"] {
    color: rgb(var(--c-danger));
  }
</style>
