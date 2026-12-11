<script lang="ts">
  import { onMount } from "svelte";
  import { cooldownStore } from "../cooldown/store.svelte";
  import { formatCooldownRemaining } from "../cooldown/client";
  import CooldownQueueDrawer from "./CooldownQueueDrawer.svelte";

  onMount(() => {
    void cooldownStore.start();
  });
</script>

{#if cooldownStore.activeCount > 0}
  <button
    type="button"
    data-testid="statusbar-cooldown-pill"
    data-waylode-protected="true"
    onclick={() => cooldownStore.toggleDrawer()}
    aria-expanded={cooldownStore.drawerOpen}
    class="inline-flex items-center gap-1.5 h-5 px-2 rounded-full border border-warn/35 bg-warn/15 hover:bg-warn/25 text-warn font-medium text-micro transition-colors cursor-pointer"
    title="Open Cooldown Queue — {cooldownStore.activeCount} rate-limited session{cooldownStore.activeCount === 1 ? '' : 's'}"
  >
    <span class="w-1.5 h-1.5 rounded-full bg-warn shrink-0" aria-hidden="true"></span>
    <span>{cooldownStore.activeCount} rate-limited</span>
    {#if cooldownStore.nextResumeAtMs !== null}
      <span class="text-warn/70" aria-hidden="true">·</span>
      <span class="font-mono tabular-nums"
        >{formatCooldownRemaining(Math.max(0, cooldownStore.nextResumeAtMs - cooldownStore.nowMs))}</span
      >
    {/if}
  </button>
{/if}

{#if cooldownStore.drawerOpen}
  <CooldownQueueDrawer />
{/if}
