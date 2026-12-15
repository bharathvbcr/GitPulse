<script lang="ts">
  import {
    AlertTriangle,
    ChevronDown,
    ChevronRight,
    Copy,
    Check,
    GitPullRequest,
    RefreshCw,
    ShieldAlert,
    Upload,
    WifiOff,
    X,
  } from "@lucide/svelte";
  import { LAYERS } from "../ui/layers";
  import { trapFocus } from "../ui/focusTrap";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import {
    remoteRecoveryStore,
    verificationCommandFor,
    type RemoteRecoveryState,
  } from "../stores/remoteRecoveryStore";

  let recovery = $derived($remoteRecoveryStore);
  let busyAction = $state<string | null>(null);
  let stderrExpanded = $state(false);
  let copiedCommand = $state(false);

  $effect(() => {
    // Reset local drawer state whenever a new recovery payload opens.
    if (recovery) {
      stderrExpanded = false;
      copiedCommand = false;
      busyAction = null;
    }
  });

  let verifyCmd = $derived(recovery ? verificationCommandFor(recovery) : null);

  function headlineFor(s: RemoteRecoveryState): string {
    switch (s.kind) {
      case "remote_non_fast_forward":
        return "Push rejected (remote has newer commits)";
      case "remote_host_key_untrusted":
        return "Remote host key could not be verified";
      case "remote_auth_failed":
        return "Remote authentication failed";
      case "remote_unreachable":
        return "Remote host could not be reached";
    }
  }

  function guidanceFor(s: RemoteRecoveryState): string {
    switch (s.kind) {
      case "remote_non_fast_forward":
        return "Your local branch has diverged from the remote. Pull remote changes with rebase or merge, or update the remote safely with force-with-lease.";
      case "remote_host_key_untrusted":
        return "OpenSSH refused to connect because the host key is unknown or changed. Host-key verification is kept strict; inspect the host fingerprint in your terminal before retrying.";
      case "remote_auth_failed":
        return s.transport === "ssh"
          ? "The remote rejected your SSH key or agent credentials in non-interactive mode. Unlock your SSH agent or verify your configured key, then retry."
          : "The remote rejected your credentials. Refresh your credential helper or access token, then retry.";
      case "remote_unreachable":
        return "The connection timed out or the host could not be resolved. Check your VPN or network connection, then retry.";
    }
  }

  function close() {
    if (busyAction) return;
    remoteRecoveryStore.close();
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      close();
    }
  }

  async function runRecovery(actionId: string, fn: () => Promise<{ ok: boolean }>) {
    busyAction = actionId;
    try {
      const outcome = await fn();
      if (outcome.ok) {
        remoteRecoveryStore.close();
      }
    } finally {
      busyAction = null;
    }
  }

  async function pullRebase(s: RemoteRecoveryState) {
    await runRecovery("pull-rebase", () =>
      repoStore.pull(s.remote ?? undefined, s.branch ?? undefined, true, s.target),
    );
  }

  async function pullMerge(s: RemoteRecoveryState) {
    await runRecovery("pull-merge", () =>
      repoStore.pull(s.remote ?? undefined, s.branch ?? undefined, false, s.target),
    );
  }

  async function forcePushWithLease(s: RemoteRecoveryState) {
    await runRecovery("force-push", () =>
      repoStore.push(s.remote ?? undefined, s.branch ?? undefined, true, s.target),
    );
  }

  async function retryOperation(s: RemoteRecoveryState) {
    await runRecovery("retry", () => {
      if (s.operation === "fetch") {
        return repoStore.fetch(s.remote ?? undefined, s.target);
      }
      if (s.operation === "pull") {
        return repoStore.pull(s.remote ?? undefined, s.branch ?? undefined, undefined, s.target);
      }
      return repoStore.push(s.remote ?? undefined, s.branch ?? undefined, false, s.target);
    });
  }

  async function copyVerificationCommand(cmd: string) {
    try {
      await navigator.clipboard.writeText(cmd);
      copiedCommand = true;
      toastStore.info("Copied verification command to clipboard.");
    } catch {
      toastStore.error("Could not copy command to clipboard.");
    }
  }
</script>

{#if recovery}
  <div
    class="fixed inset-x-0 bottom-8 flex justify-end px-4 pointer-events-none select-none"
    style:z-index={LAYERS.MODAL}
  >
    <div
      role="dialog"
      aria-modal="false"
      aria-label="Remote recovery"
      tabindex="-1"
      onkeydown={handleKeydown}
      use:trapFocus={{ autofocus: false }}
      data-testid="remote-recovery-drawer"
      class="pointer-events-auto w-full max-w-lg gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs"
    >
      <!-- Header -->
      <div class="px-4 pt-3.5 pb-2.5 flex items-start justify-between gap-3">
        <div class="flex items-start gap-2.5 min-w-0">
          <div class="mt-0.5 shrink-0 text-warn">
            {#if recovery.kind === "remote_host_key_untrusted" || recovery.kind === "remote_auth_failed"}
              <ShieldAlert size={16} />
            {:else if recovery.kind === "remote_unreachable"}
              <WifiOff size={16} />
            {:else}
              <AlertTriangle size={16} />
            {/if}
          </div>
          <div class="min-w-0">
            <h2 class="text-sm font-semibold text-textPrimary leading-snug">
              {headlineFor(recovery)}
            </h2>
            <div class="mt-1 flex flex-wrap items-center gap-1.5 text-micro text-textMuted">
              <span class="gp-chip font-mono">{recovery.operation}</span>
              {#if recovery.remote}
                <span class="gp-chip font-mono">{recovery.remote}</span>
              {/if}
              {#if recovery.branch}
                <span class="gp-chip font-mono">{recovery.branch}</span>
              {/if}
              {#if recovery.host}
                <span class="gp-chip font-mono">{recovery.host}</span>
              {/if}
              {#if recovery.transport !== "unknown"}
                <span class="gp-chip font-mono">{recovery.transport}</span>
              {/if}
            </div>
          </div>
        </div>

        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          aria-label="Close remote recovery drawer"
          disabled={busyAction !== null}
          onclick={close}
        >
          <X size={14} />
        </button>
      </div>

      <!-- Guidance -->
      <div class="px-4 pb-3 space-y-3">
        <p class="text-textMuted leading-relaxed">
          {guidanceFor(recovery)}
        </p>

        {#if verifyCmd}
          <div class="rounded-lg bg-surfaceHover px-3 py-2 flex items-center justify-between gap-2">
            <code class="font-mono text-micro text-textPrimary truncate" data-testid="remote-verify-cmd">
              {verifyCmd}
            </code>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              onclick={() => void copyVerificationCommand(verifyCmd)}
              data-testid="remote-copy-verify-btn"
            >
              {#if copiedCommand}
                <Check size={12} />
                <span>Copied</span>
              {:else}
                <Copy size={12} />
                <span>Copy verification command</span>
              {/if}
            </button>
          </div>
        {/if}

        <!-- Actions -->
        <div class="flex flex-wrap items-center gap-2 pt-0.5">
          {#if recovery.kind === "remote_non_fast_forward"}
            <button
              type="button"
              class="gp-btn-primary"
              data-size="sm"
              disabled={busyAction !== null}
              onclick={() => void pullRebase(recovery)}
              data-testid="remote-action-pull-rebase"
            >
              <GitPullRequest size={12} />
              <span>{busyAction === "pull-rebase" ? "Pulling…" : "Pull (Rebase)"}</span>
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busyAction !== null}
              onclick={() => void pullMerge(recovery)}
              data-testid="remote-action-pull-merge"
            >
              <GitPullRequest size={12} />
              <span>{busyAction === "pull-merge" ? "Pulling…" : "Pull (Merge)"}</span>
            </button>
            {#if recovery.canForceWithLease}
              <button
                type="button"
                class="gp-btn-danger"
                data-size="sm"
                disabled={busyAction !== null}
                onclick={() => void forcePushWithLease(recovery)}
                data-testid="remote-action-force-with-lease"
              >
                <Upload size={12} />
                <span>{busyAction === "force-push" ? "Pushing…" : "Force push with lease"}</span>
              </button>
            {/if}
          {:else}
            <button
              type="button"
              class="gp-btn-primary"
              data-size="sm"
              disabled={busyAction !== null}
              onclick={() => void retryOperation(recovery)}
              data-testid="remote-action-retry"
            >
              <RefreshCw size={12} />
              <span>{busyAction === "retry" ? "Retrying…" : "Retry"}</span>
            </button>
          {/if}
        </div>

        <!-- Collapsible raw stderr -->
        <div class="rounded-lg bg-surfaceHover/60 px-3 py-2">
          <button
            type="button"
            class="flex w-full items-center gap-1.5 text-left text-micro font-medium text-textMuted hover:text-textPrimary"
            aria-expanded={stderrExpanded}
            onclick={() => (stderrExpanded = !stderrExpanded)}
            data-testid="remote-toggle-stderr"
          >
            {#if stderrExpanded}
              <ChevronDown size={12} class="shrink-0" />
            {:else}
              <ChevronRight size={12} class="shrink-0" />
            {/if}
            <span>Raw error output</span>
          </button>
          {#if stderrExpanded}
            <pre
              class="mt-2 max-h-40 overflow-auto font-mono text-micro text-textMuted whitespace-pre-wrap wrap-break-word select-text"
              data-testid="remote-raw-stderr"
            >{recovery.rawStderr}</pre>
          {/if}
        </div>
      </div>
    </div>
  </div>
{/if}
