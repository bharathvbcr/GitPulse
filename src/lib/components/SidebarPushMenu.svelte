<script lang="ts">
  import { onMount } from "svelte";
  import { AlertTriangle, ArrowDownToLine, ArrowUpFromLine } from "@lucide/svelte";
  import { repoStore } from "../stores/repoStore";
  import { confirmAndForcePush } from "../branches/forcePush";
  import { portal } from "../dom/portal";
  import { popover, popoverExit, type DismissReason, type PopoverOptions } from "../ui/popover";
  import { LAYERS } from "../ui/layers";

  interface Props {
    anchor: HTMLButtonElement | null;
    align: "start" | "end";
    branchLabel?: string | null;
    isDefault?: boolean;
    upstream?: string | null;
    onClose: (opts?: { restoreFocus?: boolean }) => void;
  }

  let {
    anchor,
    align,
    branchLabel,
    isDefault = false,
    upstream,
    onClose,
  }: Props = $props();

  let menuEl = $state<HTMLDivElement | null>(null);

  const menuPopover = $derived<PopoverOptions>({
    anchor: {
      kind: "element",
      element: anchor,
      gap: 4,
      place: "below",
      align,
    },
    estimate: { width: 204, height: 112 },
    inset: 8,
    dismiss: {
      inside: "[data-sidebar-push-menu], [data-push-menu-trigger]",
      pointer: "pointerdown",
      escape: "capture",
      scroll: true,
      resize: true,
    },
    onDismiss: (reason: DismissReason) => onClose({ restoreFocus: reason === "escape" }),
  });

  onMount(() => {
    menuEl?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
  });

  function handleKeydown(event: KeyboardEvent) {
    if (!menuEl) return;
    const items = [...menuEl.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
    if (items.length === 0) return;
    const currentIndex = items.indexOf(document.activeElement as HTMLButtonElement);
    if (event.key === "ArrowDown") {
      event.preventDefault();
      items[(currentIndex + 1) % items.length]?.focus();
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      items[(currentIndex - 1 + items.length) % items.length]?.focus();
    } else if (event.key === "Home") {
      event.preventDefault();
      items[0]?.focus();
    } else if (event.key === "End") {
      event.preventDefault();
      items[items.length - 1]?.focus();
    }
  }

  function choosePush() {
    onClose();
    void repoStore.push();
  }

  function chooseForcePush() {
    onClose();
    void confirmAndForcePush({
      branchLabel,
      isDefault,
      upstream,
    });
  }

  function choosePullRebase() {
    onClose();
    void repoStore.pull(undefined, undefined, true);
  }
</script>

<div
  bind:this={menuEl}
  id="sidebar-push-menu"
  data-sidebar-push-menu
  use:portal={"body"}
  use:popover={menuPopover}
  out:popoverExit
  class="fixed min-w-48 gp-menu gp-pop text-xs text-textPrimary focus:outline-hidden"
  style="z-index: {LAYERS.MENU};"
  role="menu"
  aria-label="Push options"
  aria-orientation="vertical"
  tabindex="-1"
  onkeydown={handleKeydown}
>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item"
    onclick={choosePush}
  >
    <ArrowUpFromLine size={12} aria-hidden="true" />
    Push
  </button>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item text-danger"
    onclick={chooseForcePush}
  >
    <AlertTriangle size={12} aria-hidden="true" />
    Force push with lease…
  </button>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item"
    onclick={choosePullRebase}
  >
    <ArrowDownToLine size={12} aria-hidden="true" />
    Pull (rebase)
  </button>
</div>
