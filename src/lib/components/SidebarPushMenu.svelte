<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onDestroy } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import ArrowDownToLine from "@lucide/svelte/icons/arrow-down-to-line";
  import { confirmForcePush, planForcePush, type ForcePushBranch } from "../branches/forcePush";
  import { portal } from "../dom/portal";
  import { reportFailure } from "../stores/mutationOutcome";
  import { repoStore } from "../stores/repoStore";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit, type PopoverOptions } from "../ui/popover";

  let {
    anchor,
    branch,
    onClose,
  }: {
    /** The button that opened the menu. */
    anchor: HTMLElement | null;
    /** The checked-out branch. */
    branch: ForcePushBranch | null;
    onClose: () => void;
  } = $props();

  const plan = $derived(planForcePush(branch));

  const dismissal = $derived<PopoverOptions>({
    anchor: { kind: "element", element: anchor, gap: 4, align: "end" },
    inset: 8,
    dismiss: {
      inside: "[data-sidebar-push-menu], [data-sidebar-push-trigger]",
      scroll: true,
      resize: true,
    },
    menuKeyboard: { restoreFocusTo: () => anchor },
    onDismiss: () => onClose(),
  });

  // Its trigger can go away under it (the branch stops diverging, the sidebar
  // collapses); left open, the menu would come back with the trigger.
  onDestroy(() => onClose());

  async function forcePush() {
    const chosen = branch;
    onClose();
    const outcome = await confirmForcePush(chosen);
    if (outcome) reportFailure(outcome, "Couldn't force push the branch");
  }

  async function pullRebase() {
    onClose();
    reportFailure(await repoStore.pull(undefined, undefined, true), "Couldn't pull");
  }
</script>

<div
  use:portal={"body"}
  use:popover={dismissal}
  out:popoverExit
  data-sidebar-push-menu
  class="gp-menu gp-pop fixed min-w-52 max-w-[min(20rem,calc(100vw-1rem))] text-xs text-textPrimary py-1"
  style="z-index: {LAYERS.MENU}"
  role="menu"
  aria-label="Pull and push options"
  tabindex="-1"
>
  <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void pullRebase()}>
    <ArrowDownToLine size={13} />
    <span>Pull (rebase)</span>
  </button>
  <div class="gp-menu-sep" role="separator"></div>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item text-danger disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent"
    disabled={!plan.ok}
    title={plan.ok ? `Replace ${plan.remote}/${plan.branch} with your local branch` : plan.reason}
    onclick={() => void forcePush()}
  >
    <AlertTriangle size={13} />
    <span>Force push…</span>
  </button>
</div>
