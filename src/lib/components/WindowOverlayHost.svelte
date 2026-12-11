<script lang="ts">
  import { onDestroy, type Snippet } from "svelte";
  import { diagnostics } from "../diagnostics/diagnostics";
  import { claimWindowOverlayHost, type WindowOverlayMode } from "../ui/windowOverlayHost";
  import PromptModal from "./PromptModal.svelte";
  import ToastContainer from "./ToastContainer.svelte";
  import Tooltip from "./Tooltip.svelte";

  interface Props {
    windowMode?: WindowOverlayMode;
    failed?: Snippet<[unknown, () => void]>;
    onPromptCrash?: (error: unknown) => void;
    onOverlayCrash?: (error: unknown) => void;
  }

  let {
    windowMode = "main",
    failed,
    onPromptCrash = (error) => diagnostics.error("pane-crash:prompt", error),
    onOverlayCrash = (error) => diagnostics.error("pane-crash:overlays", error),
  }: Props = $props();

  const hostDoc = typeof document !== "undefined" ? document : null;
  let active = $state(false);
  const claim = claimWindowOverlayHost(hostDoc, (promoted) => {
    active = promoted;
  });
  active = claim.isOwner();

  onDestroy(() => {
    claim.release();
  });
</script>

{#snippet defaultFailed(_error: unknown, reset: () => void)}
  <div class="flex flex-col items-center justify-center gap-2 p-4 text-center">
    <span class="text-xs text-textMuted font-sans">Couldn't render this overlay.</span>
    <span class="text-meta text-textMuted">See Diagnostics for crash details</span>
    <button type="button" class="gp-btn" onclick={() => reset()}>Reset</button>
  </div>
{/snippet}

{#if active}
  {@const boundaryFailed = failed ?? defaultFailed}
  <div class="contents" data-testid="window-overlay-host" data-window-mode={windowMode}>
    <svelte:boundary failed={boundaryFailed} onerror={onOverlayCrash}>
      <ToastContainer {windowMode} />
    </svelte:boundary>
    <svelte:boundary failed={boundaryFailed} onerror={onOverlayCrash}>
      <Tooltip />
    </svelte:boundary>
    <div data-waylode-protected="true" class="contents">
      <svelte:boundary failed={boundaryFailed} onerror={onPromptCrash}>
        <PromptModal />
      </svelte:boundary>
    </div>
  </div>
{/if}
