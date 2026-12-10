<script lang="ts">
  import { Check, ExternalLink, RefreshCw, Upload } from "@lucide/svelte";
  import Checkbox from "./Checkbox.svelte";
  import { openExternal as openExternalUrl } from "../desktop/openExternal";
  import { askConfirm } from "../stores/modalStore";
  import { toastStore } from "../stores/toastStore";
  import { explainError, newID } from "../workbench/client";
  import type { OutboxPreview } from "../workbench/githubSync";
  import { githubSyncStore, type GitHubSyncStore } from "../workbench/githubSyncStore";

  let {
    taskId,
    repoPath = "",
    store = githubSyncStore,
    disabled = false,
    onSynced,
  }: {
    taskId: string;
    repoPath?: string;
    store?: GitHubSyncStore;
    disabled?: boolean;
    onSynced?: () => void;
  } = $props();

  let preview = $state<OutboxPreview | null>(null);
  let busy = $state(false);
  let error = $state("");

  const syncState = $derived($store);
  const link = $derived(syncState.links.find((item) => item.task_id === taskId) ?? null);
  const itemBusy = $derived(busy || (link ? Boolean(syncState.busyIds[link.id]) : false));

  async function toggleOptIn(enabled: boolean) {
    if (!link) return;
    error = "";
    busy = true;
    try {
      await store.setOutboundOptIn(link, enabled);
      if (!enabled) preview = null;
      toastStore.success(
        enabled
          ? `Outbound sync enabled for #${link.issue_number}`
          : `Outbound sync disabled for #${link.issue_number}`,
      );
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function pollNow() {
    if (!link || !repoPath) {
      error = "Open a working checkout of this repository to poll GitHub.";
      return;
    }
    error = "";
    busy = true;
    try {
      await store.pollLink(link.id, repoPath);
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function acceptInbound() {
    if (!link) return;
    error = "";
    busy = true;
    try {
      await store.acceptProposal(link);
      toastStore.success(`Accepted GitHub changes for #${link.issue_number}`);
      onSynced?.();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function dismissInbound() {
    if (!link) return;
    error = "";
    busy = true;
    try {
      await store.dismissProposal(link);
      toastStore.success(`Dismissed proposal for #${link.issue_number}`);
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function loadUpdatePreview() {
    if (!link) return;
    error = "";
    busy = true;
    try {
      preview = await store.previewOutbound({
        task_id: link.task_id,
        op: "update_issue",
        repo_slug: link.repo_slug,
      });
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function pushOutboundUpdate() {
    if (!link || !preview) return;
    if (!repoPath) {
      error = "Open a working checkout of this repository to push updates.";
      return;
    }
    if (!preview.outbound_opt_in || !preview.can_enqueue) {
      error = "Outbound opt-in must be enabled with no unresolved conflicts before pushing.";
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

    error = "";
    busy = true;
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
        idempotency_key: `task-upd-${link.id.slice(0, 20)}-${newID().slice(0, 12)}`,
      });
      preview = null;
      if (delivered.state === "delivered") {
        toastStore.success(`Updated GitHub issue #${link.issue_number}`);
        onSynced?.();
      } else {
        error = delivered.last_error || `Outbox write ended in state: ${delivered.state}`;
      }
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }
</script>

{#if link}
  <div class="gh-sync-panel gp-card" data-testid="task-github-sync">
    <div class="gh-sync-head">
      <span class="gh-sync-title">
        <strong>GitHub Sync</strong>
        <span class="gp-chip" data-kind="label">{link.repo_slug}#{link.issue_number}</span>
      </span>
      <div class="gh-sync-actions">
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
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="task-github-sync-poll"
          disabled={disabled || itemBusy || !repoPath}
          onclick={() => void pollNow()}
        ><RefreshCw size={11} /> Poll</button>
      </div>
    </div>

    <Checkbox
      label="Allow outbound GitHub updates"
      checked={link.outbound_opt_in}
      disabled={disabled || itemBusy}
      onchange={(checked) => void toggleOptIn(checked)}
    />

    {#if link.pending_proposal}
      <div class="gh-sync-proposal" data-testid="task-github-sync-proposal">
        <p class="meta">
          Inbound changes: {link.pending_proposal.changed_fields.join(", ")}
          {#if link.pending_proposal.locked_skipped.length > 0}
            · Locked: {link.pending_proposal.locked_skipped.join(", ")}
          {/if}
        </p>
        <div class="gh-sync-actions">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="primary"
            data-testid="task-github-sync-accept"
            disabled={disabled || itemBusy || link.pending_proposal.applicable_fields.length === 0}
            onclick={() => void acceptInbound()}
          ><Check size={11} /> Accept</button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="task-github-sync-dismiss"
            disabled={disabled || itemBusy}
            onclick={() => void dismissInbound()}
          >Dismiss</button>
        </div>
      </div>
    {/if}

    <div class="gh-sync-actions">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="task-github-sync-preview"
        disabled={disabled || itemBusy || !link.outbound_opt_in}
        title={link.outbound_opt_in ? "Preview outbound GitHub update" : "Enable outbound opt-in first"}
        onclick={() => void loadUpdatePreview()}
      ><Upload size={11} /> Preview outbound update</button>
    </div>

    {#if preview}
      <div class="gh-sync-preview" data-testid="task-github-sync-preview-box">
        <p class="meta">
          Fields: {preview.payload.fields.join(", ")} · Digest:
          <code>{preview.payload_digest.slice(0, 12)}</code>
        </p>
        {#if Object.keys(preview.conflicts ?? {}).length > 0}
          <p class="meta error-text">
            Conflicts: {Object.keys(preview.conflicts).join(", ")}
          </p>
        {/if}
        <div class="gh-sync-actions">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="primary"
            data-testid="task-github-sync-push"
            disabled={disabled || itemBusy || !preview.can_enqueue}
            onclick={() => void pushOutboundUpdate()}
          >Confirm &amp; push</button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => { preview = null; }}
          >Cancel</button>
        </div>
      </div>
    {/if}

    {#if error}<p class="meta error-text" role="alert">{error}</p>{/if}
  </div>
{/if}

<style>
  .gh-sync-panel {
    margin-top: 10px;
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .gh-sync-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }
  .gh-sync-title,
  .gh-sync-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .gh-sync-proposal,
  .gh-sync-preview {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-top: 6px;
    border-top: 1px solid rgb(var(--c-border) / 0.35);
  }
  .meta {
    margin: 0;
    font-size: var(--text-meta);
    color: rgb(var(--c-text-muted));
  }
  .error-text {
    color: rgb(var(--c-danger));
  }
</style>
