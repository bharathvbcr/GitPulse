<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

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
        entry.slot === slot &&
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
  <div class="inline-flex items-center gap-1.5 min-w-0" data-waylode-slot-host={slot}>
    {#each items as item (item.id)}
      {@const n = item.node}
      {#if n.kind === "text"}
        <span class="text-micro truncate {toneClass(n.tone)}" title={n.title}>{n.text}</span>
      {:else if n.kind === "badge"}
        <span
          class="gp-chip text-micro py-0! px-1.5!"
          data-tone={n.tone && n.tone !== "neutral" ? n.tone : undefined}
          title={n.title}
        >
          {n.text}
        </span>
      {:else if n.kind === "button"}
        <button
          type="button"
          class="gp-btn text-micro py-0! px-1.5! {toneClass(n.tone)}"
          title={n.title}
          onclick={() => runRegisteredAction(n.actionId, $featureStore.disabled)}
        >
          {n.label}
        </button>
      {:else if n.kind === "divider"}
        <span class="gp-separator h-3! w-px!" aria-hidden="true"></span>
      {:else if n.kind === "progress"}
        {@const pct = Math.max(0, Math.min(100, Math.round((n.value / (n.max || 100)) * 100)))}
        <span class="inline-flex items-center gap-1 text-micro text-textMuted" title="{n.label}: {pct}%">
          <span class="truncate max-w-20">{n.label}</span>
          <span class="font-mono tabular-nums">{pct}%</span>
        </span>
      {:else if n.kind === "spacer"}
        <span class="flex-1 min-w-2" aria-hidden="true"></span>
      {/if}
    {/each}
  </div>
{/if}
