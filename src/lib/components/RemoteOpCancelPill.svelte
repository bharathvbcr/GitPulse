<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Says that a fetch, pull or push is running in the repository on screen, and
   * offers to stop it. A stalled connection otherwise holds the repository
   * until the network deadline, and nothing else can run in it meanwhile.
   */
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Square from "@lucide/svelte/icons/square";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { describeFailure, failureLine } from "../ui/copy/describeFailure";

  const LABELS: Readonly<Record<string, string>> = {
    fetch: "Fetching…",
    pull: "Pulling…",
    "pull-rebase": "Pulling (rebase)…",
    push: "Pushing…",
    "push-force": "Force pushing…",
  };

  const activity = repoStore.mutationActivity;

  let stopping = $state(false);
  let label = $derived(
    ($currentRepoPath ? ($activity[$currentRepoPath] ?? []) : [])
      .map((kind) => LABELS[kind])
      .find((text) => text !== undefined),
  );

  async function stop() {
    stopping = true;
    try {
      const stopped = await repoStore.cancelRemote();
      if (stopped === 0) toastStore.info("There is nothing to stop: it has not started, or has just finished.");
    } catch (error) {
      const failure = describeFailure({ verb: "stop", object: "the remote operation" }, error);
      toastStore.error(failureLine(failure.headline, failure.detail));
    } finally {
      stopping = false;
    }
  }
</script>

{#if label}
  <div class="flex items-center gap-1.5 text-accent font-medium" role="status" data-testid="remote-op-status">
    <RefreshCw size={10} class="animate-spin shrink-0" />
    <span>{label}</span>
    <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={stopping} onclick={() => void stop()}>
      <Square size={10} /> Stop
    </button>
  </div>
{/if}
