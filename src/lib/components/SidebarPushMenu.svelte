<script lang="ts" module>
  /** Keep at most one sidebar pull/push strategy menu open across expanded and rail mounts. */
  let closeOpenPushMenu: (() => void) | null = null;
</script>

<script lang="ts">
  import { onDestroy } from "svelte";
  import {
    AlertTriangle,
    ArrowDownToLine,
    ArrowUpFromLine,
    ChevronDown,
  } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import type { RemoteInfo } from "../repos/remotes";
  import { repoScope } from "../repos/repoScope.svelte";
  import { portal } from "../dom/portal";
  import {
    popover,
    popoverExit,
    restoreFocusTo,
    type DismissReason,
    type PopoverOptions,
  } from "../ui/popover";
  import { LAYERS } from "../ui/layers";

  let {
    disabled = false,
    isDiverged = false,
    aheadCount = 0,
    behindCount = 0,
    compact = false,
    align = "right",
  }: {
    disabled?: boolean;
    /** Whether the checked-out branch is both ahead of and behind its upstream. */
    isDiverged?: boolean;
    aheadCount?: number;
    behindCount?: number;
    /** Icon-only compact trigger for the collapsed 44 px sidebar rail. */
    compact?: boolean;
    /** Horizontal alignment of the portaled popover relative to the trigger. */
    align?: "left" | "right";
  } = $props();

  const uid = $props.id();
  const menuAttr = `sidebar-push-menu-${uid}`;

  let open = $state(false);
  let remotes = $state<RemoteInfo[]>([]);
  let loadingRemotes = $state(false);
  let remotesError = $state<string | null>(null);
  let triggerEl = $state<HTMLButtonElement | null>(null);
  let loadGeneration = 0;
  let destroyed = false;

  const hasMultipleRemotes = $derived(!remotesError && remotes.length > 1);
  const remoteSelectionUnavailable = $derived(
    !loadingRemotes && (Boolean(remotesError) || remotes.length === 0),
  );
  const triggerTitle = $derived(
    isDiverged
      ? `Branch diverged (↑${aheadCount} ↓${behindCount}) — choose a pull strategy or push remote`
      : "Pull strategies and push remote options",
  );

  const tabScope = repoScope(
    () => $currentRepoPath,
    () => {
      loadGeneration += 1;
      if (closeOpenPushMenu === closeThis) closeOpenPushMenu = null;
      open = false;
      remotes = [];
      loadingRemotes = false;
      remotesError = null;
    },
  );

  function close(options: { restoreFocus?: boolean } = {}) {
    if (closeOpenPushMenu === closeThis) closeOpenPushMenu = null;
    open = false;
    if (options.restoreFocus) restoreFocusTo(triggerEl);
  }

  const closeThis = () => close();

  onDestroy(() => {
    destroyed = true;
    loadGeneration += 1;
    if (closeOpenPushMenu === closeThis) closeOpenPushMenu = null;
  });

  async function loadRemotes() {
    const gen = ++loadGeneration;
    const epoch = tabScope.epoch;
    loadingRemotes = true;
    remotesError = null;
    try {
      const list = await repoStore.listRemotes();
      if (destroyed || gen !== loadGeneration || !tabScope.isCurrent(epoch)) return;
      remotes = list.remotes;
      remotesError = null;
    } catch {
      if (destroyed || gen !== loadGeneration || !tabScope.isCurrent(epoch)) return;
      remotes = [];
      remotesError = "Could not load configured remotes.";
    } finally {
      if (!destroyed && gen === loadGeneration && tabScope.isCurrent(epoch)) {
        loadingRemotes = false;
      }
    }
  }

  function toggle() {
    if (disabled) return;
    if (open) {
      close();
      return;
    }
    if (closeOpenPushMenu !== closeThis) closeOpenPushMenu?.();
    closeOpenPushMenu = closeThis;
    open = true;
    void loadRemotes();
  }

  function runAndClose(action: () => unknown) {
    close();
    void action();
  }

  const dismissal = $derived<PopoverOptions>({
    anchor: {
      kind: "element",
      element: triggerEl,
      gap: 4,
      align: align === "left" ? "start" : "end",
    },
    inset: 8,
    revision: `${remotes.length}|${loadingRemotes}|${remotesError ?? ""}|${isDiverged}`,
    dismiss: { inside: `[data-push-menu="${menuAttr}"]`, escape: "capture", resize: true },
    onDismiss: (reason: DismissReason) => close({ restoreFocus: reason === "escape" }),
  });
</script>

<button
  type="button"
  bind:this={triggerEl}
  data-push-menu={menuAttr}
  data-testid="sidebar-push-menu-trigger"
  data-diverged={isDiverged ? "true" : undefined}
  class={compact
    ? "gp-icon-btn relative hover:text-accent disabled:cursor-not-allowed"
    : "gp-btn relative shrink-0 justify-center px-1! hover:text-accent disabled:cursor-not-allowed"}
  data-size={compact ? undefined : "sm"}
  {disabled}
  aria-haspopup="menu"
  aria-expanded={open}
  aria-label={triggerTitle}
  title={triggerTitle}
  onclick={toggle}
>
  {#if isDiverged}
    <AlertTriangle size={compact ? 13 : 12} class="text-warn shrink-0" />
  {/if}
  <ChevronDown size={compact ? 12 : 12} class="shrink-0" />
</button>

{#if open}
  <div
    use:portal={"body"}
    use:popover={dismissal}
    out:popoverExit
    data-push-menu={menuAttr}
    data-testid="sidebar-push-menu"
    role="menu"
    aria-label="Pull strategies and push remote options"
    class="fixed gp-menu gp-pop p-1.5 w-60 flex flex-col gap-0.5"
    style="z-index: {LAYERS.MENU}"
  >
    {#if isDiverged}
      <div
        class="flex items-center gap-1.5 px-2 py-1 text-micro text-warn"
        data-testid="sidebar-push-menu-diverged-badge"
      >
        <AlertTriangle size={12} class="shrink-0" />
        <span>Branch diverged (↑{aheadCount} ↓{behindCount})</span>
      </div>
    {/if}

    <p class="gp-label px-2 pt-1 pb-0.5">Pull strategy</p>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="pull-strategy-ff-only"
      onclick={() =>
        runAndClose(() =>
          repoStore.pull(undefined, undefined, undefined, undefined, { ffOnly: true }),
        )}
    >
      <ArrowDownToLine size={13} class="shrink-0 text-textMuted" />
      <span>Pull (fast-forward only)</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="pull-strategy-merge"
      onclick={() => runAndClose(() => repoStore.pull(undefined, undefined, false))}
    >
      <ArrowDownToLine size={13} class="shrink-0 text-textMuted" />
      <span>Pull (merge)</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="pull-strategy-rebase"
      onclick={() => runAndClose(() => repoStore.pull(undefined, undefined, true))}
    >
      <ArrowDownToLine size={13} class="shrink-0 text-textMuted" />
      <span>Pull (rebase)</span>
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      data-testid="pull-strategy-autostash"
      onclick={() =>
        runAndClose(() =>
          repoStore.pull(undefined, undefined, undefined, undefined, { autostash: true }),
        )}
    >
      <ArrowDownToLine size={13} class="shrink-0 text-textMuted" />
      <span>Pull (autostash)</span>
    </button>

    <p class="gp-label px-2 pt-2 pb-0.5">Push</p>
    {#if loadingRemotes}
      <button type="button" role="menuitem" class="gp-menu-item" disabled>
        <ArrowUpFromLine size={13} class="shrink-0 text-textMuted" />
        <span class="text-textMuted">Loading remotes…</span>
      </button>
    {:else if hasMultipleRemotes}
      {#each remotes as remote (remote.name)}
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid={`push-remote-${remote.name}`}
          onclick={() => runAndClose(() => repoStore.push(remote.name))}
        >
          <ArrowUpFromLine size={13} class="shrink-0 text-textMuted" />
          <span class="truncate">Push to {remote.name}</span>
        </button>
      {/each}
    {:else}
      {#if remoteSelectionUnavailable}
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid="push-remote-unavailable"
          disabled
        >
          <ArrowUpFromLine size={13} class="shrink-0 text-textMuted" />
          <span class="text-textMuted">
            {remotesError ? "Remotes unavailable" : "No remotes configured"}
          </span>
        </button>
      {/if}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        data-testid="push-fallback"
        onclick={() => runAndClose(() => repoStore.push())}
      >
        <ArrowUpFromLine size={13} class="shrink-0 text-textMuted" />
        <span>Push to upstream</span>
      </button>
    {/if}

    {#if isDiverged}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item text-warn"
        data-testid="push-force-with-lease"
        onclick={() => runAndClose(() => repoStore.push(undefined, undefined, true))}
      >
        <AlertTriangle size={13} class="shrink-0" />
        <span>Force push (with lease)</span>
      </button>
    {/if}
  </div>
{/if}
