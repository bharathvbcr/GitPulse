<script lang="ts" generics="K extends ShellExtensionSlotId">
  /**
   * Renders typed Svelte 5 component overlays registered for a named shell slot.
   * Renders nothing (zero DOM nodes) when no extensions are registered.
   */
  import { untrack, type Component } from "svelte";
  import {
    extensionSlotRegistry,
    type ShellExtensionSlotId,
    type ShellExtensionSlotMap,
  } from "../ui/extensionSlots";
  import { diagnostics } from "../diagnostics/diagnostics";

  let {
    slot,
    props,
  }: {
    slot: K;
    props: ShellExtensionSlotMap[K];
  } = $props();

  const entries = $derived(extensionSlotRegistry.entriesForSlot(slot));
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  let loaded = $state<Record<string, Component<any>>>({});
  const inFlight = new Set<string>();

  // Re-runs when the slot's entries change, and only then: `loaded` is what
  // this effect writes, so reading it tracked would re-run the effect after
  // every load for nothing.
  $effect(() => {
    const list = $entries;
    untrack(() => {
      for (const entry of list) {
        if (loaded[entry.id] || inFlight.has(entry.id)) continue;
        inFlight.add(entry.id);
        void entry
          .load()
          .then((mod) => {
            loaded = { ...loaded, [entry.id]: mod.default };
          })
          .catch((error) => {
            diagnostics.warn(`extensionSlot:${slot}`, `failed to load ${entry.id}: ${String(error)}`);
          })
          .finally(() => {
            inFlight.delete(entry.id);
          });
      }
    });
  });
</script>

{#if $entries.length > 0}
  <div class="contents" data-waylode-extension-slot={slot}>
    {#each $entries as entry (entry.id)}
      {@const Comp = loaded[entry.id]}
      {#if Comp}
        <Comp {...props} />
      {/if}
    {/each}
  </div>
{/if}
