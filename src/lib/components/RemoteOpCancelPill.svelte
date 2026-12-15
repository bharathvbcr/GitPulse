<script lang="ts">
  import { RefreshCw, Square } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";

  const REMOTE_MUTATION_LABELS: Readonly<Record<string, string>> = {
    fetch: "Fetching…",
    pull: "Pulling…",
    "pull-rebase": "Pulling (rebase)…",
    push: "Pushing…",
    "push-force": "Force pushing…",
  };

  const mutationActivityStore = repoStore.mutationActivity;

  let cancelling = $state(false);
  let activeLabel = $derived.by(() => {
    const repo = $currentRepoPath;
    if (!repo) return null;
    const kinds = $mutationActivityStore[repo] ?? [];
    for (const kind of kinds) {
      if (kind in REMOTE_MUTATION_LABELS) {
        return REMOTE_MUTATION_LABELS[kind];
      }
    }
    return null;
  });

  async function cancelActiveRemote() {
    cancelling = true;
    try {
      await repoStore.cancelRemoteOp();
    } finally {
      cancelling = false;
    }
  }
</script>

{#if activeLabel}
  <div
    class="inline-flex items-center gap-1.5 text-accent font-medium"
    role="status"
    data-testid="remote-op-status"
  >
    <RefreshCw size={10} class="animate-spin shrink-0" />
    <span>{activeLabel}</span>
    <button
      type="button"
      class="gp-chip cursor-pointer text-micro text-textPrimary hover:text-danger"
      disabled={cancelling}
      onclick={() => void cancelActiveRemote()}
      data-testid="remote-op-cancel-btn"
    >
      <Square size={9} class="shrink-0" />
      <span>{cancelling ? "Cancelling…" : "Cancel"}</span>
    </button>
  </div>
{/if}
