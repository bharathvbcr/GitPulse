<script lang="ts">
  import {
    AlertTriangle,
    ArrowDownToLine,
    ArrowUpFromLine,
    Check,
    ExternalLink,
    RefreshCw,
    RotateCw,
    X,
  } from "@lucide/svelte";
  import Checkbox from "./Checkbox.svelte";
  import { openExternal as openExternalUrl } from "../desktop/openExternal";
  import { askConfirm } from "../stores/modalStore";
  import { toastStore } from "../stores/toastStore";
  import { explainError, newID } from "../workbench/client";
  import type { IssueSyncLink, OutboxEntry, OutboxPreview } from "../workbench/githubSync";
  import {
    activeOutboxEntries,
    githubSyncStore,
    startupSweptOutboxCount,
    type GitHubSyncStore,
  } from "../workbench/githubSyncStore";

  let {
    store = githubSyncStore,
    resolveRepoPath,
    taskTitle,
    onOpenTask,
    onChanged,
    onClose,
  }: {
    store?: GitHubSyncStore;
    resolveRepoPath: (link: Pick<IssueSyncLink, "task_id" | "repo_slug">) => string | null;
    taskTitle?: (taskId: string) => string | null;
    onOpenTask?: (taskId: string) => void | Promise<void>;
    onChanged?: () => void;
    onClose?: () => void;
  } = $props();

  let actionError = $state("");
  let bulkBusy = $state(false);
  let activePreview = $state<{
    link: IssueSyncLink;
    preview: OutboxPreview;
    repoPath: string;
  } | null>(null);
  let previewLoadingId = $state<string | null>(null);

  const syncState = $derived($store);
  const pendingLinks = $derived(syncState.pendingLinks);
  const activeOutbox = $derived(activeOutboxEntries(syncState.outbox));
  const sweptCount = $derived(startupSweptOutboxCount(syncState.outbox));
  const allLinks = $derived(syncState.links);

  function labelForTask(taskId: string): string {
    return taskTitle?.(taskId) || taskId;
  }

  function outboxTone(state: OutboxEntry["state"]): "danger" | "warn" | "accent" | undefined {
    if (state === "conflict" || state === "failed") return "danger";
    if (state === "outcome_unknown") return "warn";
    if (state === "delivering" || state === "pending") return "accent";
    return undefined;
  }

  function outboxStateLabel(state: OutboxEntry["state"]): string {
    switch (state) {
      case "outcome_unknown":
        return "Outcome unknown";
      case "conflict":
        return "Conflict";
      case "failed":
        return "Failed";
      case "delivering":
        return "Delivering";
      case "pending":
        return "Pending";
      case "delivered":
        return "Delivered";
      case "cancelled":
        return "Cancelled";
    }
  }

  async function acceptOne(link: IssueSyncLink) {
    actionError = "";
    try {
      await store.acceptProposal(link);
      toastStore.success(`Accepted GitHub changes for #${link.issue_number}`);
      onChanged?.();
    } catch (cause) {
      actionError = explainError(cause);
    }
  }

  async function dismissOne(link: IssueSyncLink) {
    actionError = "";
    try {
      await store.dismissProposal(link);
      toastStore.success(`Dismissed proposal for #${link.issue_number}`);
      onChanged?.();
    } catch (cause) {
      actionError = explainError(cause);
    }
  }

  async function acceptAllProposals() {
    if (bulkBusy || pendingLinks.length === 0) return;
    bulkBusy = true;
    actionError = "";
    let accepted = 0;
    try {
      for (const link of [...pendingLinks]) {
        try {
          await store.acceptProposal(link);
          accepted += 1;
        } catch (cause) {
          actionError = explainError(cause);
        }
      }
      if (accepted > 0) {
        toastStore.success(`Accepted ${accepted} inbound proposal${accepted === 1 ? "" : "s"}`);
        onChanged?.();
      }
    } finally {
      bulkBusy = false;
    }
  }

  async function dismissAllProposals() {
    if (bulkBusy || pendingLinks.length === 0) return;
    bulkBusy = true;
    actionError = "";
    let dismissed = 0;
    try {
      for (const link of [...pendingLinks]) {
        try {
          await store.dismissProposal(link);
          dismissed += 1;
        } catch (cause) {
          actionError = explainError(cause);
        }
      }
      if (dismissed > 0) {
        toastStore.success(`Dismissed ${dismissed} inbound proposal${dismissed === 1 ? "" : "s"}`);
        onChanged?.();
      }
    } finally {
      bulkBusy = false;
    }
  }

  async function deliverOrReconcile(entry: OutboxEntry) {
    actionError = "";
    const repoPath = resolveRepoPath({ task_id: entry.task_id, repo_slug: entry.repo_slug });
    if (!repoPath) {
      actionError = `No local checkout found for ${entry.repo_slug}. Open the repository first.`;
      return;
    }
    try {
      const updated = await store.deliverEntry(entry.id, repoPath);
      if (updated.state === "delivered") {
        toastStore.success(
          updated.issue_number
            ? `Delivered outbox write to #${updated.issue_number}`
            : "Delivered outbox write",
        );
        onChanged?.();
      } else if (updated.state === "conflict") {
        actionError = "3-way conflict detected while preflighting against GitHub.";
      } else if (updated.state === "outcome_unknown") {
        actionError = updated.last_error || "Outcome is still unknown; reconcile again once GitHub is reachable.";
      }
    } catch (cause) {
      actionError = explainError(cause);
    }
  }

  async function retryWithFreshPreview(entry: OutboxEntry) {
    actionError = "";
    const repoPath = resolveRepoPath({ task_id: entry.task_id, repo_slug: entry.repo_slug });
    if (!repoPath) {
      actionError = `No local checkout found for ${entry.repo_slug}. Open the repository first.`;
      return;
    }
    try {
      const preview = await store.previewOutbound({
        task_id: entry.task_id,
        op: entry.op,
        repo_slug: entry.repo_slug,
        fields: entry.payload.fields,
      });
      if (!preview.outbound_opt_in && entry.op === "update_issue") {
        actionError = "Outbound sync is disabled on this link. Enable opt-in before retrying.";
        return;
      }
      const conflictCount = Object.keys(preview.conflicts ?? {}).length;
      if (conflictCount > 0) {
        actionError = `Cannot re-enqueue while ${conflictCount} conflict(s) remain unresolved.`;
        return;
      }
      const confirmed = await askConfirm({
        title: entry.op === "create_issue" ? "Retry creating GitHub issue?" : "Retry updating GitHub issue?",
        message:
          `Enqueue and deliver ${entry.op === "create_issue" ? "a new issue" : `update to #${entry.issue_number}`} on ${preview.repo_slug}?\n\n` +
          `Title: ${preview.payload.title}\n` +
          `Payload digest: ${preview.payload_digest.slice(0, 12)}`,
        confirmLabel: "Confirm & deliver",
      });
      if (!confirmed) return;

      const next = await store.enqueueAndDeliver({
        task_id: entry.task_id,
        op: entry.op,
        repo_slug: preview.repo_slug,
        repo_path: repoPath,
        fields: entry.payload.fields,
        outbound_opt_in: true,
        confirmed: true,
        confirm_payload_digest: preview.payload_digest,
        idempotency_key: `retry-${entry.id.slice(0, 24)}-${newID().slice(0, 12)}`,
      });
      if (next.state === "delivered") {
        toastStore.success("Outbox write delivered.");
        onChanged?.();
      }
    } catch (cause) {
      actionError = explainError(cause);
    }
  }

  async function cancelOutbox(entry: OutboxEntry) {
    actionError = "";
    const confirmed = await askConfirm({
      title: "Cancel outbox entry?",
      message: `Cancel the pending ${entry.op} write for ${entry.repo_slug}${entry.issue_number ? `#${entry.issue_number}` : ""}?`,
      confirmLabel: "Cancel entry",
      destructive: true,
    });
    if (!confirmed) return;
    try {
      await store.cancelEntry(entry, "Cancelled by user from Sync & Outbox drawer");
      toastStore.success("Outbox entry cancelled");
      onChanged?.();
    } catch (cause) {
      actionError = explainError(cause);
    }
  }

  async function toggleOptIn(link: IssueSyncLink, enabled: boolean) {
    actionError = "";
    try {
      await store.setOutboundOptIn(link, enabled);
      toastStore.success(
        enabled
          ? `Outbound sync enabled for #${link.issue_number}`
          : `Outbound sync disabled for #${link.issue_number}`,
      );
      if (!enabled && activePreview?.link.id === link.id) {
        activePreview = null;
      }
    } catch (cause) {
      actionError = explainError(cause);
    }
  }

  async function openUpdatePreview(link: IssueSyncLink) {
    actionError = "";
    const repoPath = resolveRepoPath(link);
    if (!repoPath) {
      actionError = `No local checkout found for ${link.repo_slug}. Open the repository first.`;
      return;
    }
    previewLoadingId = link.id;
    try {
      const preview = await store.previewOutbound({
        task_id: link.task_id,
        op: "update_issue",
        repo_slug: link.repo_slug,
      });
      activePreview = { link, preview, repoPath };
    } catch (cause) {
      actionError = explainError(cause);
    } finally {
      previewLoadingId = null;
    }
  }

  async function confirmUpdatePush() {
    if (!activePreview) return;
    const { link, preview, repoPath } = activePreview;
    if (!preview.outbound_opt_in) {
      actionError = "Enable outbound sync opt-in on this link before pushing updates.";
      return;
    }
    if (!preview.can_enqueue) {
      actionError = "Cannot enqueue outbound update while conflicts are present.";
      return;
    }
    const confirmed = await askConfirm({
      title: `Push update to #${link.issue_number}?`,
      message:
        `Update ${link.repo_slug}#${link.issue_number} on GitHub?\n\n` +
        `Fields: ${preview.payload.fields.join(", ")}\n` +
        `Payload digest: ${preview.payload_digest.slice(0, 12)}`,
      confirmLabel: "Push update",
    });
    if (!confirmed) return;

    actionError = "";
    try {
      const delivered = await store.enqueueAndDeliver({
        task_id: link.task_id,
        op: "update_issue",
        repo_slug: preview.repo_slug,
        repo_path: repoPath,
        fields: preview.payload.fields,
        outbound_opt_in: true,
        confirmed: true,
        confirm_payload_digest: preview.payload_digest,
        idempotency_key: `upd-${link.id.slice(0, 24)}-${newID().slice(0, 12)}`,
      });
      activePreview = null;
      if (delivered.state === "delivered") {
        toastStore.success(`Updated GitHub issue #${link.issue_number}`);
        onChanged?.();
      } else {
        actionError = delivered.last_error || `Outbox write ended in state: ${delivered.state}`;
      }
    } catch (cause) {
      actionError = explainError(cause);
    }
  }
</script>

<section
  id="github-sync-drawer"
  class="sync-drawer gp-glass bg-surface"
  aria-label="GitHub Sync and Outbox"
  data-testid="github-sync-drawer"
>
  <header class="drawer-head">
    <div class="drawer-title">
      <strong>GitHub Sync &amp; Outbox</strong>
      <span class="meta">
        {pendingLinks.length} inbound · {activeOutbox.length} outbox · {allLinks.length} linked
      </span>
    </div>
    <div class="drawer-controls">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="sync-drawer-poll"
        disabled={syncState.polling || syncState.loading}
        onclick={() => void store.pollAll()}
      >
        <RotateCw size={12} class={syncState.polling ? "animate-spin" : ""} />
        {syncState.polling ? "Polling…" : "Poll now"}
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="sync-drawer-refresh"
        disabled={syncState.loading}
        onclick={() => void store.refresh()}
      >
        <RefreshCw size={12} /> Refresh
      </button>
      {#if onClose}
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Close GitHub Sync and Outbox"
          onclick={onClose}
        >
          <X size={13} />
        </button>
      {/if}
    </div>
  </header>

  {#if sweptCount > 0}
    <div class="gp-notice" role="status" data-testid="sync-startup-swept-notice">
      <AlertTriangle size={13} />
      <span>
        {sweptCount} interrupted outbound {sweptCount === 1 ? "write needs" : "writes need"} reconciliation after restart. Use Reconcile &amp; deliver to check GitHub before retrying.
      </span>
    </div>
  {/if}

  {#if actionError || syncState.error}
    <div class="gp-notice gp-notice-error" role="alert" data-testid="sync-drawer-error">
      {actionError || syncState.error}
    </div>
  {/if}

  <div class="drawer-section" data-testid="sync-inbound-section">
    <div class="section-head">
      <h3><ArrowDownToLine size={12} /> Inbound Proposals ({pendingLinks.length})</h3>
      {#if pendingLinks.length > 1}
        <div class="bulk-actions">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="sync-accept-all"
            disabled={bulkBusy}
            onclick={() => void acceptAllProposals()}
          >Accept all</button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="sync-dismiss-all"
            disabled={bulkBusy}
            onclick={() => void dismissAllProposals()}
          >Dismiss all</button>
        </div>
      {/if}
    </div>

    {#if pendingLinks.length === 0}
      <p class="empty">No pending inbound GitHub changes.</p>
    {:else}
      <div class="items">
        {#each pendingLinks as link (link.id)}
          {@const proposal = link.pending_proposal}
          {@const itemBusy = Boolean(syncState.busyIds[link.id]) || bulkBusy}
          {#if proposal}
            <article class="gp-card item-row" data-testid="sync-proposal-item">
              <div class="item-body">
                <div class="item-top">
                  <button
                    type="button"
                    class="drawer-task-title"
                    onclick={() => onOpenTask?.(link.task_id)}
                  >
                    {labelForTask(link.task_id)}
                  </button>
                  <span class="gp-chip" data-kind="label">{link.repo_slug}#{link.issue_number}</span>
                  {#if proposal.conflicting_fields.length > 0}
                    <span class="gp-chip" data-kind="label" data-tone="danger">
                      Conflicts: {proposal.conflicting_fields.join(", ")}
                    </span>
                  {/if}
                </div>
                <p class="meta">
                  Changed: {proposal.changed_fields.join(", ")}
                  {#if proposal.locked_skipped.length > 0}
                    · Locked (skipped): {proposal.locked_skipped.join(", ")}
                  {/if}
                </p>
                <p class="snippet">{proposal.remote.title} ({proposal.remote.state})</p>
              </div>
              <div class="item-actions">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="primary"
                  data-testid="sync-accept-proposal"
                  disabled={itemBusy || proposal.applicable_fields.length === 0}
                  onclick={() => void acceptOne(link)}
                >
                  <Check size={11} /> Accept
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="sync-dismiss-proposal"
                  disabled={itemBusy}
                  onclick={() => void dismissOne(link)}
                >Dismiss</button>
              </div>
            </article>
          {/if}
        {/each}
      </div>
    {/if}
  </div>

  <div class="drawer-section" data-testid="sync-outbox-section">
    <div class="section-head">
      <h3><ArrowUpFromLine size={12} /> Outbox Queue ({activeOutbox.length})</h3>
    </div>

    {#if activeOutbox.length === 0}
      <p class="empty">No active outbox entries.</p>
    {:else}
      <div class="items">
        {#each activeOutbox as entry (entry.id)}
          {@const itemBusy = Boolean(syncState.busyIds[entry.id])}
          <article class="gp-card item-row" data-testid="sync-outbox-item" data-outbox-state={entry.state}>
            <div class="item-body">
              <div class="item-top">
                <button
                  type="button"
                  class="drawer-task-title"
                  onclick={() => onOpenTask?.(entry.task_id)}
                >
                  {labelForTask(entry.task_id)}
                </button>
                <span class="gp-chip" data-kind="label" data-tone={outboxTone(entry.state)}>
                  {outboxStateLabel(entry.state)}
                </span>
                <span class="meta">
                  {entry.op === "create_issue" ? "Create issue" : `Update #${entry.issue_number}`} · {entry.repo_slug}
                </span>
              </div>
              {#if entry.last_error}
                <p class="meta error-text">{entry.last_error}</p>
              {/if}
              {#if entry.conflict}
                <p class="meta error-text">
                  Conflicting fields: {entry.conflict.fields.join(", ")}
                </p>
              {/if}
              <p class="meta">
                Digest: <code>{entry.payload_digest.slice(0, 12)}</code> · Runs: {entry.attempts}/{entry.max_attempts}
              </p>
            </div>
            <div class="item-actions">
              {#if entry.state === "pending" || entry.state === "outcome_unknown"}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="primary"
                  data-testid="sync-outbox-deliver"
                  disabled={itemBusy}
                  onclick={() => void deliverOrReconcile(entry)}
                >
                  {entry.state === "outcome_unknown" ? "Reconcile & deliver" : "Deliver"}
                </button>
              {:else if entry.state === "failed" || entry.state === "conflict"}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="sync-outbox-requeue"
                  disabled={itemBusy}
                  onclick={() => void retryWithFreshPreview(entry)}
                >
                  Preview &amp; retry
                </button>
              {/if}
              {#if entry.state !== "delivering"}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="danger"
                  data-testid="sync-outbox-cancel"
                  disabled={itemBusy}
                  onclick={() => void cancelOutbox(entry)}
                >Cancel</button>
              {/if}
            </div>
          </article>
        {/each}
      </div>
    {/if}
  </div>

  <div class="drawer-section" data-testid="sync-links-section">
    <div class="section-head">
      <h3>Linked Issues ({allLinks.length})</h3>
    </div>

    {#if allLinks.length === 0}
      <p class="empty">No tasks are linked to GitHub issues yet.</p>
    {:else}
      <div class="items">
        {#each allLinks as link (link.id)}
          {@const itemBusy = Boolean(syncState.busyIds[link.id]) || previewLoadingId === link.id}
          <article class="gp-card item-row" data-testid="sync-link-item">
            <div class="item-body">
              <div class="item-top">
                <button
                  type="button"
                  class="drawer-task-title"
                  onclick={() => onOpenTask?.(link.task_id)}
                >
                  {labelForTask(link.task_id)}
                </button>
                <span class="gp-chip" data-kind="label">{link.repo_slug}#{link.issue_number}</span>
                {#if link.issue_url}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    aria-label={`Open #${link.issue_number} on GitHub`}
                    title="Open on GitHub"
                    onclick={() => void openExternalUrl(link.issue_url!)}
                  ><ExternalLink size={11} /></button>
                {/if}
              </div>
              <div class="opt-in-row">
                <Checkbox
                  label="Allow outbound GitHub updates"
                  checked={link.outbound_opt_in}
                  disabled={itemBusy}
                  onchange={(checked) => void toggleOptIn(link, checked)}
                />
              </div>
            </div>
            <div class="item-actions">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="sync-preview-update"
                disabled={itemBusy || !link.outbound_opt_in}
                title={link.outbound_opt_in ? "Preview outbound update to GitHub" : "Enable outbound opt-in first"}
                onclick={() => void openUpdatePreview(link)}
              >Preview update</button>
            </div>
          </article>
        {/each}
      </div>
    {/if}

    {#if activePreview}
      <div class="gp-card preview-box" data-testid="sync-update-preview">
        <div class="preview-head">
          <strong>Outbound Update Preview · {activePreview.link.repo_slug}#{activePreview.link.issue_number}</strong>
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Close update preview"
            onclick={() => { activePreview = null; }}
          ><X size={12} /></button>
        </div>
        <p class="meta">
          Fields: {activePreview.preview.payload.fields.join(", ")} · Digest:
          <code>{activePreview.preview.payload_digest.slice(0, 12)}</code>
        </p>
        <p class="snippet">{activePreview.preview.payload.title}</p>
        {#if Object.keys(activePreview.preview.conflicts ?? {}).length > 0}
          <p class="meta error-text">
            Conflicts detected: {Object.keys(activePreview.preview.conflicts).join(", ")}. Resolve before pushing.
          </p>
        {/if}
        <div class="preview-actions">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="primary"
            data-testid="sync-confirm-update"
            disabled={!activePreview.preview.can_enqueue}
            onclick={() => void confirmUpdatePush()}
          >Confirm &amp; push update</button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => { activePreview = null; }}
          >Close</button>
        </div>
      </div>
    {/if}
  </div>
</section>

<style>
  .sync-drawer {
    margin: 8px 14px 0;
    padding: 12px 14px;
    border-radius: var(--gp-r-md);
    display: flex;
    flex-direction: column;
    gap: 12px;
    max-height: 440px;
    overflow: auto;
  }
  .drawer-head,
  .section-head,
  .preview-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }
  .drawer-title {
    display: flex;
    align-items: baseline;
    gap: 8px;
    flex-wrap: wrap;
  }
  .drawer-controls,
  .bulk-actions,
  .item-actions,
  .preview-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .drawer-section {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .drawer-section h3 {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: var(--text-xs);
    font-weight: 600;
    margin: 0;
  }
  .items {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .item-row {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 10px;
    padding: 8px 10px;
  }
  .item-body {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
    flex: 1;
  }
  .item-top {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .drawer-task-title {
    background: transparent;
    border: 0;
    padding: 0;
    font-size: var(--text-xs);
    font-weight: 600;
    color: rgb(var(--c-text));
    cursor: pointer;
    text-align: left;
  }
  .drawer-task-title:hover {
    color: rgb(var(--c-accent));
    text-decoration: underline;
  }
  .meta {
    margin: 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .error-text {
    color: rgb(var(--c-danger));
  }
  .snippet {
    margin: 0;
    font-size: var(--text-xs);
    color: rgb(var(--c-text));
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .empty {
    margin: 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .opt-in-row {
    margin-top: 2px;
  }
  .preview-box {
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
</style>
