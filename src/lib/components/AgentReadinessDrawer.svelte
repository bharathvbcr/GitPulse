<script lang="ts">
  /**
   * On-demand slide-over drawer hosting `AgentReadinessPanel`.
   *
   * Opened from the dock when clicking an uninstalled agent launcher or
   * requesting agent setup, keeping users in-context instead of failing lazily
   * on session launch.
   */
  import { X } from "@lucide/svelte";
  import { agentReadinessStore } from "../stores/agentReadinessStore";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { LAYERS } from "../ui/layers";
  import AgentReadinessPanel from "./AgentReadinessPanel.svelte";

  interface Props {
    repoPath?: string | null;
  }

  let { repoPath = null }: Props = $props();

  const open = $derived($agentReadinessStore.drawerOpen);
  const focusHost = $derived($agentReadinessStore.drawerFocusHost);

  function close() {
    agentReadinessStore.closeDrawer();
  }

  function handleWindowKeydown(e: KeyboardEvent) {
    if (!open) return;
    if (isDialogEscape(e)) {
      e.preventDefault();
      close();
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

{#if open}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="fixed inset-0 flex justify-end bg-background/60"
    style="z-index: {LAYERS.modal}"
    data-testid="agent-readiness-drawer-backdrop"
    onclick={(e) => { if (e.target === e.currentTarget) close(); }}
  >
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Agent readiness"
      data-testid="agent-readiness-drawer"
      class="flex h-full w-full max-w-md flex-col bg-surface shadow-2xl"
    >
      <div class="flex items-center justify-between gap-2 bg-surfaceHover/30 px-4 py-3 shrink-0">
        <div class="min-w-0">
          <h3 class="text-sm font-semibold text-textPrimary">Agent setup &amp; readiness</h3>
          <p class="text-micro text-textMuted truncate">
            {#if focusHost}
              Showing setup guidance for <span class="font-mono">{focusHost}</span> and machine-wide MCP health.
            {:else}
              Verify agent CLIs, shell PATH, and Waylode MCP health.
            {/if}
          </p>
        </div>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          aria-label="Close agent readiness drawer"
          data-testid="agent-readiness-drawer-close"
          onclick={close}
        >
          <X size={13} />
        </button>
      </div>
      <div class="flex-1 min-h-0 overflow-y-auto p-4">
        <AgentReadinessPanel
          active={open}
          {repoPath}
          compact={true}
          {focusHost}
          stage2InitiallyExpanded={false}
        />
      </div>
    </div>
  </div>
{/if}
