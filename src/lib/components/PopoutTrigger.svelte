<script lang="ts">
  import { Columns3, PictureInPicture2, Plus } from "@lucide/svelte";
  import {
    POPOUT_SURFACES,
    openPopoutWindow,
    type PopoutSurfaceKind,
  } from "../windowing/popout";
  import {
    MAX_DETACHED_PANES,
    appendPaneToActiveWorkspace,
    listActiveWorkspaces,
    listSavedWorkspaces,
    type ActiveWorkspaceEntry,
    type DetachedWorkspaceLayout,
  } from "../windowing/workspaceLayout";
  import { currentRepoPath } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { LAYERS } from "../ui/layers";

  let {
    surface,
    repoPath = undefined,
    filePath = null,
    threadKey = null,
    label,
    testId,
    size = "sm",
  }: {
    surface: PopoutSurfaceKind;
    repoPath?: string | null;
    filePath?: string | null;
    threadKey?: string | null;
    label?: string;
    testId?: string;
    size?: "sm" | "md";
  } = $props();

  const effectiveRepoPath = $derived(repoPath === undefined ? $currentRepoPath : repoPath);
  const spec = $derived(POPOUT_SURFACES[surface]);
  const ariaLabel = $derived(label ?? `Pop out ${spec.label}`);
  const resolvedTestId = $derived(testId ?? `popout-trigger-${surface}`);

  let menuOpen = $state(false);
  let activeWorkspaces = $state<ActiveWorkspaceEntry[]>([]);
  let savedWorkspaces = $state<DetachedWorkspaceLayout[]>([]);

  function refreshTargets() {
    activeWorkspaces = listActiveWorkspaces(effectiveRepoPath).filter(
      (entry) => entry.paneCount < MAX_DETACHED_PANES,
    );
    savedWorkspaces = listSavedWorkspaces(effectiveRepoPath).slice(0, 5);
  }

  async function openInNewWindow() {
    menuOpen = false;
    const result = await openPopoutWindow(surface, effectiveRepoPath, {
      filePath,
      threadKey,
    });
    if (!result.opened && result.reason) {
      toastStore.error(result.reason);
    }
  }

  async function appendToWorkspace(entry: ActiveWorkspaceEntry) {
    menuOpen = false;
    const sent = await appendPaneToActiveWorkspace({
      targetWindowLabel: entry.windowLabel,
      surface,
      repoPath: effectiveRepoPath,
      filePath,
      threadKey,
    });
    if (!sent) {
      toastStore.error(`Could not dock ${spec.shortLabel} into ${entry.name}.`);
    }
  }

  async function openSavedWorkspace(saved: DetachedWorkspaceLayout) {
    menuOpen = false;
    const result = await openPopoutWindow("workspace", saved.repoPath ?? effectiveRepoPath, {
      layoutId: saved.id,
      layoutName: saved.name,
    });
    if (!result.opened && result.reason) {
      toastStore.error(result.reason);
    }
  }

  function handleTriggerClick() {
    refreshTargets();
    if (activeWorkspaces.length === 0 && savedWorkspaces.length === 0) {
      void openInNewWindow();
      return;
    }
    menuOpen = !menuOpen;
  }

  function handleWindowPointerDown(event: PointerEvent) {
    if (!menuOpen) return;
    const el = event.target as HTMLElement | null;
    if (el && !el.closest(`[data-popout-trigger-root="${resolvedTestId}"]`)) {
      menuOpen = false;
    }
  }

  function handleWindowKeydown(event: KeyboardEvent) {
    if (menuOpen && event.key === "Escape") {
      menuOpen = false;
    }
  }
</script>

<svelte:window onpointerdown={handleWindowPointerDown} onkeydown={handleWindowKeydown} />

<div class="relative inline-flex" data-popout-trigger-root={resolvedTestId}>
  <button
    type="button"
    class="gp-icon-btn text-textMuted hover:text-textPrimary"
    data-size={size}
    data-testid={resolvedTestId}
    aria-label={ariaLabel}
    aria-haspopup={activeWorkspaces.length > 0 || savedWorkspaces.length > 0 ? "menu" : undefined}
    aria-expanded={menuOpen ? "true" : undefined}
    title={`${ariaLabel} (new window or active detached workspace)`}
    onclick={handleTriggerClick}
  >
    <PictureInPicture2 size={13} aria-hidden="true" />
  </button>

  {#if menuOpen}
    <div
      role="menu"
      aria-label={`${spec.label} detached window actions`}
      data-testid="{resolvedTestId}-menu"
      style:z-index={LAYERS.MENU}
      class="absolute right-0 top-full mt-1 w-60 rounded-xl border border-edge-soft bg-surface shadow-float p-1.5 space-y-1"
    >
      <button
        type="button"
        role="menuitem"
        data-testid="{resolvedTestId}-new-window"
        class="w-full text-left px-2 py-1.5 rounded-lg hover:bg-surfaceHover flex items-center gap-2 text-xs text-textPrimary"
        onclick={() => void openInNewWindow()}
      >
        <PictureInPicture2 size={12} class="text-textMuted shrink-0" aria-hidden="true" />
        <span class="truncate">Open in new detached window</span>
      </button>

      {#if activeWorkspaces.length > 0}
        <div class="pt-1.5 space-y-0.5">
          <div class="px-2 py-0.5 text-micro text-textMuted">Append to active workspace</div>
          {#each activeWorkspaces as entry (entry.windowLabel)}
            <button
              type="button"
              role="menuitem"
              data-testid="{resolvedTestId}-append-workspace"
              class="w-full text-left px-2 py-1.5 rounded-lg hover:bg-surfaceHover flex items-center justify-between gap-2 text-xs text-textPrimary"
              onclick={() => void appendToWorkspace(entry)}
            >
              <span class="flex items-center gap-1.5 min-w-0">
                <Plus size={11} class="text-accent shrink-0" aria-hidden="true" />
                <span class="truncate">{entry.name}</span>
              </span>
              <span class="text-micro font-mono text-textMuted shrink-0">
                {entry.paneCount}/{MAX_DETACHED_PANES}
              </span>
            </button>
          {/each}
        </div>
      {/if}

      {#if savedWorkspaces.length > 0}
        <div class="pt-1.5 space-y-0.5">
          <div class="px-2 py-0.5 text-micro text-textMuted">Reopen saved layout</div>
          {#each savedWorkspaces as saved (saved.id)}
            <button
              type="button"
              role="menuitem"
              class="w-full text-left px-2 py-1.5 rounded-lg hover:bg-surfaceHover flex items-center gap-1.5 text-xs text-textPrimary"
              onclick={() => void openSavedWorkspace(saved)}
            >
              <Columns3 size={11} class="text-textMuted shrink-0" aria-hidden="true" />
              <span class="truncate">{saved.name}</span>
            </button>
          {/each}
        </div>
      {/if}
    </div>
  {/if}
</div>
