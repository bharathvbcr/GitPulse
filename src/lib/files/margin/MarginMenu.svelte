<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** The status bar's control for what stands beside the code, and why something is missing from it. */
  import Check from "@lucide/svelte/icons/check";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import { portal } from "../../dom/portal";
  import { hostPlatform } from "../../stores/platformStore";
  import { LAYERS } from "../../ui/layers";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { popover, popoverExit, type PopoverOptions } from "../../ui/popover";
  import { NEXT_CHANGE_KEYS, PREVIOUS_CHANGE_KEYS } from "./marginKeys";
  import { MARGIN_SIDES, marginPref } from "./marginPref";

  let {
    notes,
    changeCount,
    onStep,
    onRetry,
  }: {
    /** Why marks are missing or partial. Shown here and nowhere louder. */
    notes: readonly string[];
    /** Null when changes are not being followed. */
    changeCount: number | null;
    onStep: (delta: 1 | -1) => void;
    /** Set when a read failed and can be asked again. */
    onRetry?: () => void;
  } = $props();

  const notesId = $props.id();
  let open = $state(false);
  let anchor: HTMLButtonElement | undefined = $state();
  let current = $derived(MARGIN_SIDES.find((option) => option.id === $marginPref.side));

  const options = $derived<PopoverOptions>({
    anchor: { kind: "element", element: anchor, gap: 4, place: "above", align: "end" },
    estimate: { width: 260, height: 320 },
    inset: 8,
    revision: notes.join("|"),
    dismiss: { inside: "[data-margin-menu], [data-margin-menu-trigger]", pointer: "pointerdown", escape: "capture" },
    menuKeyboard: { restoreFocusTo: () => anchor },
    onDismiss: () => (open = false),
  });
</script>

{#snippet choice(label: string, checked: boolean, pick: () => void)}
  <button type="button" role="menuitemradio" aria-checked={checked} class="gp-menu-item text-meta" onclick={pick}>
    <span class="flex-1">{label}</span>
    {#if checked}<Check size={11} class="shrink-0" />{/if}
  </button>
{/snippet}

<button
  type="button"
  bind:this={anchor}
  class="flex cursor-pointer items-center gap-1 transition-colors hover:text-textPrimary"
  aria-haspopup="menu"
  aria-expanded={open}
  title="Choose what is shown beside the code"
  data-margin-menu-trigger
  data-testid="code-margin-menu"
  onclick={() => (open = !open)}
>
  <span>Margin: {current?.short}{changeCount !== null && $marginPref.side === "changes" ? ` (${changeCount.toLocaleString()})` : ""}</span>
  <ChevronDown size={10} />
</button>
{#if open}
  <div
    use:portal={"body"}
    use:popover={options} out:popoverExit
    data-margin-menu
    class="fixed gp-menu gp-pop flex min-w-60 max-w-80 flex-col p-1 font-sans"
    style="z-index: {LAYERS.MENU}"
    role="menu"
    aria-label="Beside the code"
    aria-describedby={notes.length > 0 ? notesId : undefined}
    tabindex="-1"
  >
    <div role="group" aria-label="On the left">
      <p class="gp-label px-2.5 pb-0.5 pt-1" aria-hidden="true">On the left</p>
      {#each MARGIN_SIDES as option (option.id)}
        {@render choice(option.label, $marginPref.side === option.id, () => marginPref.change({ side: option.id }))}
      {/each}
    </div>
    <span class="gp-menu-sep" role="presentation"></span>
    <div role="group" aria-label="Overview on the right">
      <p class="gp-label px-2.5 pb-0.5 pt-1" aria-hidden="true">Overview on the right</p>
      {@render choice("Shown", $marginPref.overview, () => marginPref.change({ overview: true }))}
      {@render choice("Hidden", !$marginPref.overview, () => marginPref.change({ overview: false }))}
    </div>
    <span class="gp-menu-sep" role="presentation"></span>
    <button type="button" role="menuitem" class="gp-menu-item text-meta" onclick={() => onStep(1)}>
      <span class="flex-1">Next change</span>
      <span class="gp-keycap text-micro!">{shortcutTextLabel(NEXT_CHANGE_KEYS, $hostPlatform.os)}</span>
    </button>
    <button type="button" role="menuitem" class="gp-menu-item text-meta" onclick={() => onStep(-1)}>
      <span class="flex-1">Previous change</span>
      <span class="gp-keycap text-micro!">{shortcutTextLabel(PREVIOUS_CHANGE_KEYS, $hostPlatform.os)}</span>
    </button>
    {#if notes.length > 0}
      <div id={notesId} role="note" class="flex flex-col gap-1 px-2.5 py-1.5 text-meta text-textMuted" data-testid="margin-notes">
        {#each notes as note (note)}<p class="wrap-break-word">{note}</p>{/each}
      </div>
    {/if}
    {#if onRetry}
      <button type="button" role="menuitem" class="gp-menu-item text-meta" onclick={onRetry}>Try again</button>
    {/if}
  </div>
{/if}
