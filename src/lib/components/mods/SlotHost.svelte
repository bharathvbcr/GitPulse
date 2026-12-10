<script lang="ts">
  /**
   * Renders validated declarative mod UI primitives in a named extension slot.
   * Deliberately renders ONLY structured Svelte primitives (`text`, `badge`,
   * `button`, `divider`, `progress`, `spacer`) — zero {@html}, zero URLs, and
   * buttons can only invoke registered action ids.
   */
  import { slotRegistry, type SlotTone, type UIExtensionSlotId } from "../../ui/slotRegistry";
  import { runRegisteredAction } from "../../palette/actionRegistry";
  import { featureStore } from "../../features/featureStore";
  import { isFeatureDisabled } from "../../features/clamp";

  let { slot }: { slot: UIExtensionSlotId } = $props();

  const items = $derived(
    $slotRegistry.filter(
      (entry) =>
        entry &&
        entry.slot === slot &&
        entry.node &&
        typeof entry.node === "object" &&
        typeof entry.node.kind === "string" &&
        (!entry.requiresFeature || !isFeatureDisabled(entry.requiresFeature, $featureStore.disabled)),
    ),
  );

  function toneClass(tone: SlotTone | undefined): string {
    switch (tone) {
      case "accent":
        return "text-accent";
      case "ok":
        return "text-ok";
      case "warn":
        return "text-warn";
      case "danger":
        return "text-danger";
      default:
        return "text-textMuted";
    }
  }
</script>

{#if items.length > 0}
  <div
    class="inline-flex items-center gap-1.5 min-w-0 max-w-full overflow-hidden"
    data-waylode-slot-host={slot}
  >
    {#each items as item (item.id)}
      {@const n = item?.node}
      {#if n?.kind === "text"}
        <span
          class="text-micro truncate max-w-36 min-w-0 {toneClass(n.tone)}"
          title={n.title ?? n.text}
        >
          {n.text}
        </span>
      {:else if n?.kind === "badge"}
        <span
          class="gp-chip text-micro py-0! px-1.5! inline-block truncate max-w-32 min-w-0"
          data-tone={n.tone && n.tone !== "neutral" ? n.tone : undefined}
          title={n.title ?? n.text}
        >
          {n.text}
        </span>
      {:else if n?.kind === "button"}
        <button
          type="button"
          class="gp-btn text-micro py-0! px-1.5! max-w-36 min-w-0 {toneClass(n.tone)}"
          title={n.title ?? n.label}
          onclick={() => {
            if (n.actionId) runRegisteredAction(n.actionId, $featureStore.disabled);
          }}
        >
          <span class="truncate">{n.label}</span>
        </button>
      {:else if n?.kind === "divider"}
        <span class="gp-separator h-3! w-px! shrink-0" aria-hidden="true"></span>
      {:else if n?.kind === "progress"}
        {@const rawMax = typeof n.max === "number" && Number.isFinite(n.max) && n.max > 0 ? n.max : 100}
        {@const rawVal = typeof n.value === "number" && Number.isFinite(n.value) ? n.value : 0}
        {@const pct = Math.max(0, Math.min(100, Math.round((rawVal / rawMax) * 100)))}
        <span class="inline-flex items-center gap-1 text-micro text-textMuted min-w-0" title="{n.label}: {pct}%">
          <span class="truncate max-w-20">{n.label}</span>
          <span class="font-mono tabular-nums shrink-0">{pct}%</span>
        </span>
      {:else if n?.kind === "spacer"}
        <span class="flex-1 min-w-2" aria-hidden="true"></span>
      {/if}
    {/each}
  </div>
{/if}
