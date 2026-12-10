<script lang="ts">
  import { BellOff, Focus, Maximize2 } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { focusModeStore } from "../stores/focusModeStore";
  import { notificationRoutingStore } from "../notifications/routing";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { portal } from "../dom/portal";
  import { popover, popoverExit } from "../ui/popover";
  import { LAYERS } from "../ui/layers";

  let {
    anchor,
    open = false,
    onClose,
  }: {
    anchor: HTMLButtonElement | undefined;
    open: boolean;
    onClose: () => void;
  } = $props();

  const focusMenuPlacement = $derived({
    anchor: { kind: "element" as const, element: anchor, gap: 6, align: "end" as const },
    estimate: { width: 280, height: 196 },
    dismiss: {
      inside: "[data-focus-menu-trigger], [data-focus-menu]",
      pointer: "pointerdown" as const,
      scroll: true,
      resize: true,
      escape: "none" as const,
    },
    onDismiss: () => onClose(),
    revision: open,
  });

  function onFocusMenuKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
      anchor?.focus();
      return;
    }
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const items = [...(event.currentTarget as HTMLElement).querySelectorAll<HTMLElement>("[role='switch']")];
    if (!items.length) return;
    const at = items.indexOf(document.activeElement as HTMLElement);
    const next = event.key === "ArrowDown" ? (at + 1) % items.length : (at - 1 + items.length) % items.length;
    event.preventDefault();
    items[next]?.focus();
  }
</script>

{#if open && anchor}
  <div
    use:portal={"body"}
    use:popover={focusMenuPlacement}
    out:popoverExit
    data-focus-menu
    data-testid="focus-menu"
    role="menu"
    aria-label="Focus controls"
    tabindex="-1"
    onkeydown={onFocusMenuKeydown}
    class="fixed w-72 gp-menu gp-pop p-2 text-xs text-textPrimary"
    style="z-index: {LAYERS.MENU}"
  >
    <div class="gp-label px-2 pb-1.5">Focus</div>
    <div class="flex flex-col gap-1">
      <button
        type="button"
        role="switch"
        aria-checked={$focusModeStore.active}
        data-testid="focus-workspace-toggle"
        class="gp-view-flyout-item w-full items-center justify-between gap-2.5 px-2! py-1.5!"
        onclick={() => focusModeStore.toggle()}
      >
        <span class="flex min-w-0 items-start gap-2">
          <Focus size={14} class="mt-0.5 shrink-0 {$focusModeStore.active ? 'text-accent' : 'text-textMuted'}" aria-hidden="true" />
          <span class="min-w-0 text-left">
            <span class="flex items-center gap-1.5 font-medium text-textPrimary">
              <span>Workspace focus</span>
              <kbd class="gp-keycap text-micro!">{shortcutTextLabel("⌘⇧Z", $hostPlatform.os)}</kbd>
            </span>
            <span class="block text-micro leading-snug text-textMuted whitespace-normal">Keep Work, Agent Chat, and Terminal dock front and center</span>
          </span>
        </span>
        <span
          class="relative inline-flex h-4 w-7 shrink-0 items-center rounded-full transition-colors {$focusModeStore.active ? 'bg-accent' : 'bg-surfaceHover border border-edgeStrong'}"
          aria-hidden="true"
        >
          <span class="inline-block h-3 w-3 rounded-full bg-surface shadow-sm transition-transform {$focusModeStore.active ? 'translate-x-3.5' : 'translate-x-0.5'}"></span>
        </span>
      </button>

      <button
        type="button"
        role="switch"
        aria-checked={$interfaceStore.zenMode}
        data-testid="focus-zen-toggle"
        class="gp-view-flyout-item w-full items-center justify-between gap-2.5 px-2! py-1.5!"
        onclick={() => interfaceStore.toggleZenMode()}
      >
        <span class="flex min-w-0 items-start gap-2">
          <Maximize2 size={14} class="mt-0.5 shrink-0 {$interfaceStore.zenMode ? 'text-accent' : 'text-textMuted'}" aria-hidden="true" />
          <span class="min-w-0 text-left">
            <span class="flex items-center gap-1.5 font-medium text-textPrimary">
              <span>Zen layout</span>
              <kbd class="gp-keycap text-micro!">{shortcutTextLabel("⌥⇧Z", $hostPlatform.os)}</kbd>
            </span>
            <span class="block text-micro leading-snug text-textMuted whitespace-normal">Hide header and sidebar chrome for focused reading</span>
          </span>
        </span>
        <span
          class="relative inline-flex h-4 w-7 shrink-0 items-center rounded-full transition-colors {$interfaceStore.zenMode ? 'bg-accent' : 'bg-surfaceHover border border-edgeStrong'}"
          aria-hidden="true"
        >
          <span class="inline-block h-3 w-3 rounded-full bg-surface shadow-sm transition-transform {$interfaceStore.zenMode ? 'translate-x-3.5' : 'translate-x-0.5'}"></span>
        </span>
      </button>

      <button
        type="button"
        role="switch"
        aria-checked={$notificationRoutingStore.focusDnd}
        data-testid="focus-dnd-toggle"
        class="gp-view-flyout-item w-full items-center justify-between gap-2.5 px-2! py-1.5!"
        onclick={() => notificationRoutingStore.toggleFocusDnd()}
      >
        <span class="flex min-w-0 items-start gap-2">
          <BellOff size={14} class="mt-0.5 shrink-0 {$notificationRoutingStore.focusDnd ? 'text-accent' : 'text-textMuted'}" aria-hidden="true" />
          <span class="min-w-0 text-left">
            <span class="block font-medium text-textPrimary">Mute notifications</span>
            <span class="block text-micro leading-snug text-textMuted whitespace-normal">Silence non-blocking agent alerts while focusing</span>
          </span>
        </span>
        <span
          class="relative inline-flex h-4 w-7 shrink-0 items-center rounded-full transition-colors {$notificationRoutingStore.focusDnd ? 'bg-accent' : 'bg-surfaceHover border border-edgeStrong'}"
          aria-hidden="true"
        >
          <span class="inline-block h-3 w-3 rounded-full bg-surface shadow-sm transition-transform {$notificationRoutingStore.focusDnd ? 'translate-x-3.5' : 'translate-x-0.5'}"></span>
        </span>
      </button>
    </div>
  </div>
{/if}
