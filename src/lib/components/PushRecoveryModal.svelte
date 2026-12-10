<script lang="ts">
  import { AlertTriangle, Download, RefreshCw, ShieldAlert, Upload } from "@lucide/svelte";
  import Dialog from "./Dialog.svelte";
  import Checkbox from "./Checkbox.svelte";
  import { ipcErrorKind } from "../ipc/invoke";
  import { repoStore } from "../stores/repoStore";
  import {
    closePushRecovery,
    pushRecoveryState,
    recordPushRecoveryRefusal,
  } from "../stores/pushRecoveryStore";

  let request = $derived($pushRecoveryState);
  let open = $derived(request !== null);

  let acknowledged = $state(false);
  let busy = $state<"pull" | "force" | "fetch" | null>(null);

  // Reset confirmation checkbox whenever a new request opens or transitions
  // (e.g. from confirm-force to stale-lease rejection).
  $effect(() => {
    const id = request?.id;
    if (id !== undefined) {
      acknowledged = false;
    }
  });

  let requiresAck = $derived(Boolean(request && !request.staleLease && (request.isDefault || request.isProtected)));
  let forceDisabled = $derived(
    busy !== null ||
      !request ||
      request.staleLease ||
      request.forceBlocked === true ||
      (requiresAck && !acknowledged),
  );

  let branchListLabel = $derived.by(() => {
    if (!request) return "";
    if (request.branches && request.branches.length > 1) {
      return request.branches.join(", ");
    }
    return request.branch;
  });

  let targetRefLabel = $derived(
    request ? `${request.remote}/${request.branch}` : "",
  );

  let dialogTitle = $derived.by(() => {
    if (!request) return "Push rejected";
    if (request.staleLease) return "Remote branch has unseen commits";
    if (request.mode === "confirm-force") return "Force push with lease";
    return "Push rejected — branch diverged";
  });

  function handleClose() {
    if (busy !== null) return;
    closePushRecovery();
  }

  async function handlePullRebase() {
    const current = request;
    if (!current || busy !== null) return;
    busy = "pull";
    try {
      const outcome = await repoStore.pull(
        current.pushRemote,
        current.pushBranch,
        true,
        current.target,
      );
      if (outcome.ok) {
        closePushRecovery();
      } else if ($pushRecoveryState?.id === current.id) {
        recordPushRecoveryRefusal(
          current.id,
          outcome.error ?? "Pull (rebase) failed.",
        );
      }
    } finally {
      busy = null;
    }
  }

  async function handleFetchAndReview() {
    const current = request;
    if (!current || busy !== null) return;
    busy = "fetch";
    try {
      const outcome = await repoStore.fetch(
        current.pushRemote ?? current.remote,
        current.target,
      );
      if (outcome.ok) {
        closePushRecovery();
      } else if ($pushRecoveryState?.id === current.id) {
        recordPushRecoveryRefusal(
          current.id,
          outcome.error ?? "Fetch failed.",
        );
      }
    } finally {
      busy = null;
    }
  }

  async function handleForcePush() {
    const current = request;
    if (!current || forceDisabled) return;
    busy = "force";
    try {
      const outcome = current.onConfirmForce
        ? await current.onConfirmForce()
        : await repoStore.push(
            current.pushRemote,
            current.pushBranch,
            true,
            current.target,
          );
      if (!outcome || outcome.ok) {
        // Only close if the store didn't already transition to a newer request.
        if ($pushRecoveryState?.id === current.id) {
          closePushRecovery();
        }
        return;
      }
      const kind = ipcErrorKind(outcome.cause);
      if (kind === "push_non_fast_forward") {
        // repoStore.push already transitioned pushRecoveryState (e.g. to staleLease: true).
        return;
      }
      if (kind === "secret_scan_blocked") {
        // The sticky "Push anyway" secret-scan toast now owns recovery.
        if ($pushRecoveryState?.id === current.id) {
          closePushRecovery();
        }
        return;
      }
      // Policy denial (e.g. command.force_push) or another refusal: surface it
      // clearly inside the dialog without offering an override loop.
      if ($pushRecoveryState?.id === current.id) {
        recordPushRecoveryRefusal(
          current.id,
          outcome.error ?? "Force push with lease was refused.",
        );
      }
    } finally {
      busy = null;
    }
  }
</script>

<Dialog
  {open}
  title={titleSnippet}
  size="md"
  dismissable={busy === null}
  onclose={handleClose}
  footer={footerSnippet}
>
  {#if request}
    <div class="space-y-3" data-testid="push-recovery-dialog">
      {#if request.staleLease}
        <div class="gp-notice" data-tone="warning" role="status" data-testid="push-recovery-stale-lease">
          <p class="leading-relaxed">
            <strong class="font-semibold text-textPrimary">{targetRefLabel}</strong> contains commits you haven't
            reviewed locally. Waylode refused to overwrite them with
            <code class="font-mono text-micro whitespace-nowrap">--force-with-lease --force-if-includes</code>.
          </p>
        </div>
        <p class="text-textMuted leading-relaxed">
          Fetch the latest remote commits first so you can inspect or rebase onto them before pushing again.
        </p>
      {:else if request.mode === "confirm-force"}
        <p class="text-textMuted leading-relaxed">
          Force push
          <strong class="font-mono text-textPrimary">{branchListLabel}</strong>
          to <strong class="font-mono text-textPrimary">{request.remote}</strong> using
          <code class="font-mono text-micro whitespace-nowrap">--force-with-lease --force-if-includes</code>?
        </p>
        <p class="text-textMuted leading-relaxed">
          This updates the remote branch after an amend or rebase, and refuses automatically if the remote
          received commits you haven't seen.
        </p>
      {:else}
        <p class="text-textMuted leading-relaxed">
          Your local branch <strong class="font-mono text-textPrimary">{request.branch}</strong> has diverged
          from <strong class="font-mono text-textPrimary">{targetRefLabel}</strong> (for example after amending
          or rebasing pushed commits).
        </p>
        <p class="text-textMuted leading-relaxed">
          Choose <strong class="text-textPrimary">Pull (rebase)</strong> to replay your local commits on top of
          upstream, or <strong class="text-textPrimary">Force push with lease</strong> to update the remote with
          <code class="font-mono text-micro whitespace-nowrap">--force-with-lease --force-if-includes</code>.
        </p>
      {/if}

      {#if requiresAck}
        <div class="gp-notice flex-col! items-stretch! gap-2.5" data-tone="danger" role="alert" data-testid="push-recovery-protected-warning">
          <div class="flex items-start gap-2">
            <ShieldAlert size={14} class="mt-0.5 shrink-0" />
            <p class="leading-relaxed">
              <strong class="font-semibold">{branchListLabel}</strong> is a
              {request.isDefault ? "default" : "protected"} branch. Rewriting its history can disrupt collaborators
              and downstream branches.
            </p>
          </div>
          <Checkbox
            checked={acknowledged}
            onchange={(next) => (acknowledged = next)}
            disabled={busy !== null || request.forceBlocked === true}
            label="I understand this will rewrite shared history on {branchListLabel}"
          />
        </div>
      {/if}

      {#if request.refusalMessage}
        <div class="gp-notice" data-tone="danger" role="alert" data-testid="push-recovery-refusal">
          <p class="leading-relaxed whitespace-pre-wrap wrap-break-word">{request.refusalMessage}</p>
        </div>
      {/if}
    </div>
  {/if}
</Dialog>

{#snippet titleSnippet()}
  <span class="inline-flex items-center gap-2">
    {#if request?.staleLease || requiresAck}
      <AlertTriangle size={16} class="shrink-0 text-warn" />
    {:else}
      <Upload size={16} class="shrink-0 text-accent" />
    {/if}
    <span>{dialogTitle}</span>
  </span>
{/snippet}

{#snippet footerSnippet()}
  {#if request}
    <button
      type="button"
      class="gp-btn"
      disabled={busy !== null}
      onclick={handleClose}
      data-testid="push-recovery-cancel-btn"
    >
      {request.forceBlocked ? "Close" : "Cancel"}
    </button>

    {#if request.staleLease}
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        disabled={busy !== null}
        onclick={() => void handleFetchAndReview()}
        data-testid="push-recovery-fetch-btn"
      >
        <RefreshCw size={13} class={busy === "fetch" ? "animate-spin" : ""} />
        <span>{busy === "fetch" ? "Fetching…" : "Fetch and review"}</span>
      </button>
    {:else}
      {#if !request.forceBlocked}
        <button
          type="button"
          class="gp-btn-danger"
          disabled={forceDisabled}
          onclick={() => void handleForcePush()}
          data-testid="push-recovery-force-btn"
        >
          <Upload size={13} />
          <span>{busy === "force" ? "Force pushing…" : "Force push with lease"}</span>
        </button>
      {/if}

      {#if request.mode === "rejected"}
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          disabled={busy !== null}
          onclick={() => void handlePullRebase()}
          data-testid="push-recovery-pull-rebase-btn"
        >
          <Download size={13} />
          <span>{busy === "pull" ? "Rebasing…" : "Pull (rebase)"}</span>
        </button>
      {/if}
    {/if}
  {/if}
{/snippet}
