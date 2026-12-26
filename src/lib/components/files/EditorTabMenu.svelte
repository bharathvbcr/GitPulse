<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import Check from "@lucide/svelte/icons/check";
  import type { EditorTabMenuItem } from "../../files/editorGroups";
  import { portal } from "../../dom/portal";
  import { popover, popoverExit, restoreFocusTo, type PopoverAnchor } from "../../ui/popover";
  import { LAYERS } from "../../ui/layers";

  /**
   * A menu of an editor group: the context menu of a tab, and the list of open
   * tabs behind the strip's overflow button. The rows are decided by the caller
   * (`editorTabMenuItems`); this only draws them and owns the menu's keyboard.
   */
  let {
    items,
    anchor,
    label,
    opener = null,
    onAction,
    onClose,
  }: {
    items: readonly EditorTabMenuItem[];
    anchor: PopoverAnchor;
    label: string;
    /** Takes focus back when the menu closes without a choice. */
    opener?: HTMLElement | null;
    onAction: (id: string) => void;
    onClose: () => void;
  } = $props();

  const dismissal = $derived({
    anchor,
    estimate: { width: 232, height: 380 },
    inset: 8,
    revision: items.length,
    dismiss: {
      // The buttons that open it count as inside, so pressing one again closes it.
      inside: "[data-editor-tab-menu], [data-editor-tab-menu-trigger]",
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "capture" as const,
    },
    menuKeyboard: true,
    onDismiss: (reason: string) => close(reason === "escape"),
  });

  function close(refocus: boolean) {
    // Read first: closing clears the caller's state that `opener` comes from.
    const target = opener;
    onClose();
    if (refocus) restoreFocusTo(target);
  }

  /** Tab leaves the menu, as in every other menu here. */
  function handleKeydown(event: KeyboardEvent) {
    if (event.key !== "Tab") return;
    event.preventDefault();
    close(true);
  }

  function choose(item: EditorTabMenuItem) {
    if (item.disabled) return;
    // Where focus goes depends on what the action did, so the caller places it.
    onAction(item.id);
    onClose();
  }
</script>

<div
  use:portal={"body"}
  use:popover={dismissal}
  out:popoverExit
  data-editor-tab-menu
  class="gp-menu gp-pop fixed min-w-56 max-w-[min(22rem,calc(100vw-1rem))] max-h-[min(32rem,calc(100vh-1rem))] overflow-y-auto py-1 text-xs text-textPrimary"
  style="z-index: {LAYERS.MENU}"
  role="menu"
  aria-label={label}
  tabindex="-1"
  onkeydown={handleKeydown}
>
  {#each items as item (item.id)}
    {#if item.separatorBefore}<div class="gp-menu-sep" role="separator"></div>{/if}
    <button
      type="button"
      role={item.checked === undefined ? "menuitem" : "menuitemradio"}
      aria-checked={item.checked}
      data-editor-tab-action={item.id}
      class="gp-menu-item"
      disabled={item.disabled}
      onclick={() => choose(item)}
    >
      {#if item.checked !== undefined}
        <span class="inline-flex w-3.5 shrink-0 justify-center" aria-hidden="true">
          {#if item.checked}<Check size={12} />{/if}
        </span>
      {/if}
      <span class="min-w-0 flex-1 truncate text-left">{item.label}</span>
      {#if item.hint}<span class="shrink-0 text-micro text-textMuted">{item.hint}</span>{/if}
    </button>
  {/each}
</div>
