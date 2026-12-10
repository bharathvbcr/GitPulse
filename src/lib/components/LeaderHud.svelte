<script lang="ts">
  import { hostPlatform } from "../stores/platformStore";
  import { chordToKeyTokens, keymapStore } from "../stores/keymapStore";
  import { LAYERS } from "../ui/layers";

  const ACTION_LABELS: Readonly<Record<string, string>> = {
    "agent.next": "Next agent",
    "agent.prev": "Previous agent",
    "agent.next_urgent": "Next urgent agent",
    "agents.open": "Open Agents",
    "fleet.open": "Open Fleet",
    "focus.toggle": "Toggle Agent Focus",
    "palette.open": "Command palette",
    "terminal.dock": "Toggle Dock",
    "shortcuts.open": "Keyboard shortcuts",
    "settings.open": "Settings",
    "mavi.next_waiting": "Next waiting Mavi",
    "worktree.next_review": "Next worktree review",
    "diff.stage_line": "Stage diff line",
    "code.goto_definition": "Go to definition",
    "zoom.reset": "Actual size",
  };

  const leaderTokens = $derived(
    $keymapStore.leaderKey ? chordToKeyTokens($keymapStore.leaderKey, $hostPlatform.os) : [],
  );
  const entries = $derived(
    Object.entries($keymapStore.keys.leader)
      .filter(([, action]) => action && action !== "unbind")
      .slice(0, 12)
      .map(([key, action]) => ({
        key,
        label: ACTION_LABELS[action] ?? action,
      })),
  );
</script>

{#if $keymapStore.leaderActive}
  <div
    class="fixed bottom-10 left-1/2 -translate-x-1/2 gp-glass bg-surface border border-edge rounded-xl shadow-float px-3.5 py-2.5 flex flex-col gap-2 max-w-lg select-none"
    style:z-index={LAYERS.MODAL}
    role="status"
    aria-live="polite"
    data-testid="leader-hud"
  >
    <div class="flex items-center justify-between gap-4">
      <div class="flex items-center gap-1.5 text-xs font-medium text-textPrimary">
        <span class="text-accent">Leader</span>
        {#each leaderTokens as token, _idx (_idx)}
          <kbd
            class="px-1.5 py-0.5 rounded bg-background border border-edge text-micro font-mono text-textPrimary"
          >
            {token}
          </kbd>
        {/each}
      </div>
      <span class="text-micro text-textMuted">Esc to cancel</span>
    </div>
    <div class="flex flex-wrap gap-x-3 gap-y-1.5">
      {#each entries as entry (entry.key)}
        <div class="flex items-center gap-1.5 text-meta">
          <kbd
            class="px-1.5 py-0.5 rounded bg-background border border-edge text-micro font-mono text-textPrimary"
          >
            {entry.key}
          </kbd>
          <span class="text-textMuted">{entry.label}</span>
        </div>
      {/each}
    </div>
  </div>
{/if}
