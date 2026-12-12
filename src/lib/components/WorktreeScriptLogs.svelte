<script lang="ts">
  import type { WorktreeScriptOutputEvent } from "../branches/types";

  interface Props {
    running: boolean;
    logs: WorktreeScriptOutputEvent[];
  }

  let { running, logs }: Props = $props();
</script>

<div
  class="rounded-lg bg-surface border border-edge-soft px-2 py-1.5 max-h-28 overflow-auto font-mono text-micro leading-relaxed space-y-0.5"
  data-testid="worktree-script-logs"
>
  {#if logs.length === 0 && running}
    <div class="text-textMuted italic">Starting script…</div>
  {:else}
    {#each logs as entry, idx (idx)}
      <div class="whitespace-pre-wrap break-all {entry.stream === 'stderr' ? 'text-danger' : 'text-textPrimary'}">
        {entry.line}
      </div>
    {/each}
  {/if}
</div>
