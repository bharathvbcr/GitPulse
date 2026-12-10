<script lang="ts">
  import { Play } from "@lucide/svelte";
  import type { HookExecutionResult, WorktreeRunAction } from "../branches/types";

  interface Props {
    showPicker: boolean;
    actions: WorktreeRunAction[];
    busy: boolean;
    error?: string;
    result?: HookExecutionResult;
    onRun: (actionName: string) => void;
    onDismiss: () => void;
  }

  let { showPicker, actions, busy, error, result, onRun, onDismiss }: Props = $props();
</script>

{#if showPicker && actions.length > 1}
  <div class="flex flex-wrap items-center gap-1 pt-1" data-testid="worktree-run-action-picker">
    {#each actions as action (action.name)}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-variant="ghost"
        disabled={busy}
        onclick={() => onRun(action.name)}
      >
        <Play size={9} />
        <span>{action.name}</span>
      </button>
    {/each}
  </div>
{/if}

{#if error}
  <div class="gp-notice mt-1" data-tone="danger" data-testid="worktree-run-action-error">
    <div class="flex items-center justify-between gap-2">
      <span class="truncate">{error}</span>
      <button type="button" class="underline shrink-0" onclick={onDismiss}>Dismiss</button>
    </div>
  </div>
{:else if result}
  <div class="rounded-xl bg-surface p-1.5 mt-1 border border-edge-soft text-micro space-y-1" data-testid="worktree-run-action-output">
    <div class="flex items-center justify-between gap-1 font-mono">
      <span class={result.success ? "text-ok" : "text-danger"}>
        {result.hook_name} · {result.success ? "ok" : `exit ${result.exit_code ?? "?"}`} · {result.duration_ms}ms
      </span>
      <button type="button" class="text-textMuted hover:text-textPrimary" onclick={onDismiss}>Dismiss</button>
    </div>
    {#if result.stdout.trim()}
      <pre class="max-h-24 overflow-auto whitespace-pre-wrap font-mono text-textPrimary">{result.stdout.trim()}</pre>
    {/if}
    {#if result.stderr.trim()}
      <pre class="max-h-24 overflow-auto whitespace-pre-wrap font-mono text-danger">{result.stderr.trim()}</pre>
    {/if}
  </div>
{/if}
