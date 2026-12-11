<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { ShieldCheck, X } from "@lucide/svelte";
  import TrustedFoldersSetting from "./TrustedFoldersSetting.svelte";
  import { LAYERS } from "../ui/layers";
  import { trapFocus } from "../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  function handleKeydown(event: KeyboardEvent) {
    if (isOpen && event.key === "Escape") {
      event.preventDefault();
      onClose?.();
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

{#if isOpen}
  <div
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="trusted-folders-modal-title"
      class="gp-card w-full max-w-xl max-h-[82vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="trusted-folders-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <h2
          id="trusted-folders-modal-title"
          class="text-sm font-semibold text-textPrimary flex items-center gap-1.5"
        >
          <ShieldCheck size={14} class="text-accent shrink-0" />
          <span>Trusted folders</span>
        </h2>
        <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
          <X size={14} />
        </button>
      </header>
      <div class="flex-1 overflow-y-auto p-4">
        <TrustedFoldersSetting active={isOpen} />
      </div>
      <footer class="px-4 py-3 bg-background/40 flex items-center justify-end">
        <button type="button" class="gp-btn" data-size="sm" onclick={onClose}>Done</button>
      </footer>
    </div>
  </div>
{/if}
