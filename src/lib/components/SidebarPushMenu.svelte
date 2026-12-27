<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import ArrowDownToLine from "@lucide/svelte/icons/arrow-down-to-line";
  import ArrowUpFromLine from "@lucide/svelte/icons/arrow-up-from-line";
  import { confirmForcePush, planForcePush, type ForcePushBranch } from "../branches/forcePush";
  import { portal } from "../dom/portal";
  import type { PullOptions } from "../repos/pullOptions";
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

  /** Offered only where there is a choice: with one remote the plain Push already goes to it. */
  let remotes = $state<string[]>([]);
  let remotesFailed = $state(false);

  onMount(() => {
    repoStore.listRemotes().then(
      (list) => {
        remotes = list.remotes.length > 1 ? list.remotes.map((remote) => remote.name) : [];
      },
      () => {
        remotesFailed = true;
      },
    );
  });

  const dismissal = $derived<PopoverOptions>({
    anchor: { kind: "element", element: anchor, gap: 4, align: "end" },
    inset: 8,
    revision: `${remotes.length}:${remotesFailed}`,
    dismiss: {
      inside: "[data-sidebar-push-menu], [data-sidebar-push-trigger]",
      scroll: true,
      resize: true,
    },
    menuKeyboard: { restoreFocusTo: () => anchor },
    onDismiss: () => onClose(),
  });

  // Its trigger can go away under it (HEAD is detached, the sidebar
  // collapses); left open, the menu would come back with the trigger.
  onDestroy(() => onClose());

  async function forcePush() {
    const chosen = branch;
    onClose();
    const outcome = await confirmForcePush(chosen);
    if (outcome) reportFailure(outcome, "Couldn't force push the branch");
  }

  async function pull(rebase?: boolean, options?: PullOptions) {
    onClose();
    reportFailure(await repoStore.pull(undefined, undefined, rebase, undefined, options), "Couldn't pull");
  }

  async function pushTo(remote: string, name: string) {
    onClose();
    reportFailure(await repoStore.push(remote, name), `Couldn't push to ${remote}`);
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
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item"
    title="Move the branch forward, or stop if it has diverged from its upstream"
    onclick={() => void pull(undefined, { ffOnly: true })}
  >
    <ArrowDownToLine size={13} />
    <span>Pull (fast-forward only)</span>
  </button>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item"
    title="Replay your unpushed commits on top of the upstream"
    onclick={() => void pull(true)}
  >
    <ArrowDownToLine size={13} />
    <span>Pull (rebase)</span>
  </button>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item"
    title="Set uncommitted changes aside, pull, then put them back"
    onclick={() => void pull(undefined, { autostash: true })}
  >
    <ArrowDownToLine size={13} />
    <span>Pull (autostash)</span>
  </button>
  <div class="gp-menu-sep" role="separator"></div>
  {#if branch}
    {@const name = branch.name}
    {#each remotes as remote (remote)}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        title={`Push ${name} to ${remote}`}
        onclick={() => void pushTo(remote, name)}
      >
        <ArrowUpFromLine size={13} />
        <span class="min-w-0 truncate">Push to {remote}</span>
      </button>
    {/each}
  {/if}
  {#if remotesFailed}
    <p class="px-2.5 py-1.5 text-meta text-textMuted">Couldn't list the remotes.</p>
  {/if}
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
