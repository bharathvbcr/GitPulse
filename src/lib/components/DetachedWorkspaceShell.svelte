<script lang="ts">
  import { onDestroy, onMount, tick } from "svelte";
  import {
    Bookmark,
    Check,
    Columns3,
    CornerUpLeft,
    Plus,
    Save,
    Trash2,
    X,
  } from "@lucide/svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { repoStore } from "../stores/repoStore";
  import { isTauri } from "../platform";
  import {
    POPOUT_SURFACE_LIST,
    POPOUT_SURFACES,
    parsePopoutQuery,
    popoutWindowTitle,
    type PopoutSurfaceKind,
  } from "../windowing/popout";
  import {
    MAX_DETACHED_PANES,
    MIN_PANE_RATIO,
    WORKSPACE_APPEND_EVENT,
    WORKSPACE_COMMAND_CHANNEL,
    addPaneToLayout,
    deleteSavedWorkspace,
    emitPopBackToMain,
    equalizeRatios,
    listSavedWorkspaces,
    loadInitialWorkspaceLayout,
    notifyWorkspaceLayoutChange,
    notifyWorkspaceOverlayChange,
    registerActiveWorkspace,
    removePaneFromLayout,
    resizeAdjacentPanes,
    saveWorkspaceLayout,
    switchPaneSurface,
    unregisterActiveWorkspace,
    type AppendPaneCommand,
    type DetachedPaneSpec,
    type DetachedWorkspaceLayout,
  } from "../windowing/workspaceLayout";
  import { LAYERS } from "../ui/layers";

  const SURFACE_LOADERS: Record<PopoutSurfaceKind, ViewLoader> = {
    diff: () => import("./DiffViewer.svelte"),
    terminal: () => import("./TerminalPanel.svelte"),
    files: () => import("./FileViewer.svelte"),
    mavi: () => import("./mavi/MaviView.svelte"),
    agents: () => import("./AgentsView.svelte"),
    "html-preview": () => import("./DetachedHtmlPreviewPane.svelte"),
    worktrees: () => import("./WorktreesPanel.svelte"),
    "repo-map": () => import("./RepoMapPanel.svelte"),
    tasks: () => import("./TaskBoard.svelte"),
  };

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );

  let layout = $state<DetachedWorkspaceLayout | null>(null);
  let savedLayouts = $state<DetachedWorkspaceLayout[]>([]);
  let windowLabel = $state<string>("waylode-popout-workspace");
  let addMenuOpen = $state(false);
  let layoutsMenuOpen = $state(false);
  let saveNameInput = $state("");
  let justSaved = $state(false);
  let saveNoticeTimer: ReturnType<typeof setTimeout> | null = null;
  let workspaceContainer = $state<HTMLDivElement | null>(null);

  // Splitter drag state
  let draggingIndex = $state<number | null>(null);
  let dragStartX = 0;
  let dragStartRatios: number[] = [];
  let dragContainerWidth = 1;
  let lastDragEndAt = 0;

  const effectiveRepoPath = $derived(layout?.repoPath ?? target?.repoPath ?? $repoStore.currentPath ?? null);
  const canAddPane = $derived((layout?.panes.length ?? 0) < MAX_DETACHED_PANES);
  const anyOverlayOpen = $derived(addMenuOpen || layoutsMenuOpen);

  function syncSavedList(repoPath: string | null) {
    savedLayouts = listSavedWorkspaces(repoPath);
  }

  function persistCurrentLayout(next: DetachedWorkspaceLayout, explicitSave = false) {
    layout = next;
    const saved = saveWorkspaceLayout(next);
    layout = saved;
    syncSavedList(saved.repoPath);
    registerActiveWorkspace({
      windowLabel,
      layoutId: saved.id,
      name: saved.name,
      repoPath: saved.repoPath,
      paneCount: saved.panes.length,
      surfaces: saved.panes.map((p) => p.surface),
    });
    if (explicitSave) {
      justSaved = true;
      if (saveNoticeTimer) clearTimeout(saveNoticeTimer);
      saveNoticeTimer = setTimeout(() => {
        justSaved = false;
      }, 1500);
    }
    notifyWorkspaceLayoutChange("panes");
  }

  function updateDocumentTitle(current: DetachedWorkspaceLayout | null) {
    if (typeof document === "undefined" || !current) return;
    if (current.panes.length === 1) {
      document.title = popoutWindowTitle(current.panes[0].surface, current.repoPath);
    } else {
      document.title = popoutWindowTitle("workspace", current.repoPath, current.name);
    }
  }

  async function closeDetachedWindow() {
    unregisterActiveWorkspace(windowLabel);
    if (isTauri()) {
      try {
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        await getCurrentWindow().close();
        return;
      } catch {
        // Fall through to window.close
      }
    }
    if (typeof window !== "undefined") {
      window.close();
    }
  }

  function handleAddPane(
    surface: PopoutSurfaceKind,
    options: { filePath?: string | null; threadKey?: string | null } = {},
  ) {
    if (!layout) return;
    const updated = addPaneToLayout(layout, surface, options);
    addMenuOpen = false;
    if (!updated) return;
    persistCurrentLayout(updated);
  }

  function handleRemovePane(paneId: string) {
    if (!layout) return;
    const updated = removePaneFromLayout(layout, paneId);
    if (!updated) {
      void closeDetachedWindow();
      return;
    }
    persistCurrentLayout(updated);
  }

  function handleSwitchSurface(paneId: string, surface: PopoutSurfaceKind) {
    if (!layout) return;
    const updated = switchPaneSurface(layout, paneId, surface);
    persistCurrentLayout(updated);
  }

  function handleUpdatePaneFile(paneId: string, filePath: string) {
    if (!layout) return;
    const updated: DetachedWorkspaceLayout = {
      ...layout,
      panes: layout.panes.map((pane) => (pane.id === paneId ? { ...pane, filePath } : pane)),
      updatedAt: Date.now(),
    };
    persistCurrentLayout(updated);
  }

  async function handlePopBackToMain(pane: DetachedPaneSpec) {
    await emitPopBackToMain({
      surface: pane.surface,
      repoPath: effectiveRepoPath,
      filePath: pane.filePath ?? null,
      threadKey: pane.threadKey ?? null,
    });
    handleRemovePane(pane.id);
  }

  function handleSaveNamedLayout() {
    if (!layout) return;
    const trimmed = saveNameInput.trim();
    const name = trimmed || layout.name || "Detached Workspace";
    persistCurrentLayout({ ...layout, name }, true);
    saveNameInput = name;
  }

  function handleLoadSavedLayout(saved: DetachedWorkspaceLayout) {
    layoutsMenuOpen = false;
    layout = saved;
    saveNameInput = saved.name;
    registerActiveWorkspace({
      windowLabel,
      layoutId: saved.id,
      name: saved.name,
      repoPath: saved.repoPath,
      paneCount: saved.panes.length,
      surfaces: saved.panes.map((p) => p.surface),
    });
    notifyWorkspaceLayoutChange("panes");
  }

  function handleDeleteSavedLayout(layoutId: string) {
    deleteSavedWorkspace(layoutId, effectiveRepoPath);
    syncSavedList(effectiveRepoPath);
  }

  function paneProps(pane: DetachedPaneSpec): Record<string, unknown> {
    switch (pane.surface) {
      case "terminal":
        return {
          repoPath: effectiveRepoPath,
          visible: true,
          checkouts: $repoStore.openTabs,
        };
      case "html-preview":
        return {
          repoPath: effectiveRepoPath,
          filePath: pane.filePath ?? null,
          onSelectFile: (path: string) => handleUpdatePaneFile(pane.id, path),
        };
      case "tasks":
        return {
          repositoryPath: effectiveRepoPath,
          active: true,
          acceptsOpenRequests: true,
        };
      default:
        return {};
    }
  }

  // --- Accessible splitter drag & keyboard controls -------------------------
  function startSplitterDrag(index: number, event: PointerEvent) {
    if (!layout || !workspaceContainer) return;
    event.preventDefault();
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    draggingIndex = index;
    dragStartX = event.clientX;
    dragStartRatios = [...layout.ratios];
    dragContainerWidth = Math.max(1, workspaceContainer.getBoundingClientRect().width);
  }

  function moveSplitterDrag(event: PointerEvent) {
    if (draggingIndex === null || !layout) return;
    const deltaPx = event.clientX - dragStartX;
    const deltaRatio = deltaPx / dragContainerWidth;
    const nextRatios = resizeAdjacentPanes(dragStartRatios, draggingIndex, deltaRatio);
    layout = { ...layout, ratios: nextRatios };
    notifyWorkspaceLayoutChange("drag");
  }

  function endSplitterDrag(event: PointerEvent) {
    if (draggingIndex === null || !layout) return;
    draggingIndex = null;
    lastDragEndAt = Date.now();
    const targetEl = event.currentTarget as HTMLElement;
    if (targetEl.hasPointerCapture?.(event.pointerId)) {
      targetEl.releasePointerCapture(event.pointerId);
    }
    persistCurrentLayout(layout);
  }

  function equalizeSplitters() {
    if (!layout || Date.now() - lastDragEndAt <= 250) return;
    persistCurrentLayout({ ...layout, ratios: equalizeRatios(layout.panes.length) });
  }

  function handleSplitterKeydown(index: number, event: KeyboardEvent) {
    if (!layout) return;
    const step = event.shiftKey ? 0.1 : 0.04;
    switch (event.key) {
      case "ArrowLeft":
        event.preventDefault();
        persistCurrentLayout({
          ...layout,
          ratios: resizeAdjacentPanes(layout.ratios, index, -step),
        });
        break;
      case "ArrowRight":
        event.preventDefault();
        persistCurrentLayout({
          ...layout,
          ratios: resizeAdjacentPanes(layout.ratios, index, step),
        });
        break;
      case "Home":
        event.preventDefault();
        persistCurrentLayout({
          ...layout,
          ratios: resizeAdjacentPanes(layout.ratios, index, -1),
        });
        break;
      case "End":
        event.preventDefault();
        persistCurrentLayout({
          ...layout,
          ratios: resizeAdjacentPanes(layout.ratios, index, 1),
        });
        break;
      case "Enter":
        event.preventDefault();
        persistCurrentLayout({
          ...layout,
          ratios: equalizeRatios(layout.panes.length),
        });
        break;
    }
  }

  function handleIncomingAppend(cmd: AppendPaneCommand) {
    if (!cmd || cmd.targetWindowLabel !== windowLabel) return;
    handleAddPane(cmd.surface, {
      filePath: cmd.filePath ?? null,
      threadKey: cmd.threadKey ?? null,
    });
  }

  // Notify embedded native WKWebView panes whenever a workspace popover opens/closes
  // so overlays never hide behind native child webviews.
  $effect(() => {
    notifyWorkspaceOverlayChange(anyOverlayOpen);
  });

  $effect(() => {
    updateDocumentTitle(layout);
  });

  function handleWindowPointerDown(event: PointerEvent) {
    const el = event.target as HTMLElement | null;
    if (!el) return;
    if (addMenuOpen && !el.closest("[data-workspace-add-menu]")) {
      addMenuOpen = false;
    }
    if (layoutsMenuOpen && !el.closest("[data-workspace-layouts-menu]")) {
      layoutsMenuOpen = false;
    }
  }

  function handleWindowKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" && (addMenuOpen || layoutsMenuOpen)) {
      addMenuOpen = false;
      layoutsMenuOpen = false;
    }
  }

  let unlistenTauri: (() => void) | null = null;
  let broadcastChannel: BroadcastChannel | null = null;
  let heartbeatTimer: ReturnType<typeof setInterval> | null = null;

  onMount(() => {
    if (typeof document !== "undefined") {
      document.getElementById("gp-boot")?.remove();
    }
    const initialTarget = target;
    if (!initialTarget) return;

    const initialLayout = loadInitialWorkspaceLayout(initialTarget);
    layout = initialLayout;
    saveNameInput = initialLayout.name;
    syncSavedList(initialLayout.repoPath);

    const repoPath = initialLayout.repoPath ?? initialTarget.repoPath;
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }

    const setupMessaging = async () => {
      if (isTauri()) {
        try {
          const { getCurrentWindow } = await import("@tauri-apps/api/window");
          windowLabel = getCurrentWindow().label;
          const { listen } = await import("@tauri-apps/api/event");
          unlistenTauri = await listen<AppendPaneCommand>(WORKSPACE_APPEND_EVENT, (event) => {
            handleIncomingAppend(event.payload);
          });
        } catch {
          windowLabel = `waylode-popout-${initialTarget.kind}-${Date.now().toString(36)}`;
        }
      } else {
        windowLabel = `waylode-popout-${initialTarget.kind}-${Date.now().toString(36)}`;
      }

      if (layout) {
        registerActiveWorkspace({
          windowLabel,
          layoutId: layout.id,
          name: layout.name,
          repoPath: layout.repoPath,
          paneCount: layout.panes.length,
          surfaces: layout.panes.map((p) => p.surface),
        });
      }

      if (typeof BroadcastChannel !== "undefined") {
        try {
          broadcastChannel = new BroadcastChannel(WORKSPACE_COMMAND_CHANNEL);
          broadcastChannel.onmessage = (event: MessageEvent<AppendPaneCommand>) => {
            handleIncomingAppend(event.data);
          };
        } catch {
          broadcastChannel = null;
        }
      }
    };

    void setupMessaging();

    heartbeatTimer = setInterval(() => {
      if (!layout) return;
      registerActiveWorkspace({
        windowLabel,
        layoutId: layout.id,
        name: layout.name,
        repoPath: layout.repoPath,
        paneCount: layout.panes.length,
        surfaces: layout.panes.map((p) => p.surface),
      });
    }, 30_000);

    const onBeforeUnload = () => {
      unregisterActiveWorkspace(windowLabel);
    };
    window.addEventListener("beforeunload", onBeforeUnload);

    return () => {
      window.removeEventListener("beforeunload", onBeforeUnload);
    };
  });

  onDestroy(() => {
    notifyWorkspaceOverlayChange(false);
    if (saveNoticeTimer) clearTimeout(saveNoticeTimer);
    if (heartbeatTimer) clearInterval(heartbeatTimer);
    unlistenTauri?.();
    broadcastChannel?.close();
    unregisterActiveWorkspace(windowLabel);
  });
</script>

<svelte:window onpointerdown={handleWindowPointerDown} onkeydown={handleWindowKeydown} />

{#if layout}
  <div
    class="flex flex-col h-screen w-screen min-h-0 bg-background text-textPrimary overflow-hidden"
    data-testid="detached-workspace-shell"
    data-workspace-overlay-open={anyOverlayOpen ? "true" : "false"}
  >
    <div
      role="banner"
      class="h-10 shrink-0 px-3 flex items-center justify-between gap-3 bg-surface select-none"
      data-tauri-drag-region
      data-testid="popout-header"
    >
      <div class="flex items-center gap-2 min-w-0">
        <Logo size={16} variant="badge" />
        <span class="text-xs font-semibold text-textPrimary truncate" data-testid="workspace-title">
          {layout.panes.length === 1
            ? `Detached ${POPOUT_SURFACES[layout.panes[0].surface].shortLabel}`
            : layout.name}
        </span>
        <span
          class="gp-chip text-micro font-mono shrink-0"
          data-tone="neutral"
          data-testid="workspace-pane-count"
        >
          {layout.panes.length}/{MAX_DETACHED_PANES} panes
        </span>
        {#if effectiveRepoPath}
          <span class="text-micro font-mono text-textMuted truncate" title={effectiveRepoPath}>
            {effectiveRepoPath}
          </span>
        {/if}
      </div>

      <div class="flex items-center gap-1.5 shrink-0">
        <!-- Add Pane Menu -->
        <div class="relative" data-workspace-add-menu>
          <button
            type="button"
            class="gp-btn text-micro"
            data-size="sm"
            data-variant="ghost"
            disabled={!canAddPane}
            aria-haspopup="menu"
            aria-expanded={addMenuOpen}
            data-testid="workspace-add-pane-btn"
            title={canAddPane
              ? "Add a surface pane beside this workspace"
              : `Maximum ${MAX_DETACHED_PANES} panes per detached window`}
            onclick={() => {
              layoutsMenuOpen = false;
              addMenuOpen = !addMenuOpen;
            }}
          >
            <Plus size={12} aria-hidden="true" />
            <span>Add pane</span>
          </button>

          {#if addMenuOpen && canAddPane}
            <div
              role="menu"
              aria-label="Add workspace pane"
              data-testid="workspace-add-pane-menu"
              style:z-index={LAYERS.MENU}
              class="absolute right-0 mt-1.5 w-60 rounded-xl border border-edge-soft bg-surface shadow-float p-1.5 space-y-0.5"
            >
              <div class="px-2 py-1 text-micro font-medium text-textMuted">
                Dock surface ({layout.panes.length}/{MAX_DETACHED_PANES})
              </div>
              {#each POPOUT_SURFACE_LIST as spec (spec.kind)}
                <button
                  type="button"
                  role="menuitem"
                  data-testid="workspace-add-surface-{spec.kind}"
                  class="w-full text-left px-2 py-1.5 rounded-lg hover:bg-surfaceHover flex flex-col gap-0.5 transition-colors"
                  onclick={() => handleAddPane(spec.kind)}
                >
                  <span class="text-xs font-medium text-textPrimary">{spec.label}</span>
                  <span class="text-micro text-textMuted truncate">{spec.description}</span>
                </button>
              {/each}
            </div>
          {/if}
        </div>

        <!-- Saved Layouts Menu -->
        <div class="relative" data-workspace-layouts-menu>
          <button
            type="button"
            class="gp-btn text-micro"
            data-size="sm"
            data-variant="ghost"
            aria-haspopup="dialog"
            aria-expanded={layoutsMenuOpen}
            data-testid="workspace-layouts-btn"
            title="Save or restore detached workspace layouts"
            onclick={() => {
              addMenuOpen = false;
              syncSavedList(effectiveRepoPath);
              layoutsMenuOpen = !layoutsMenuOpen;
            }}
          >
            <Bookmark size={12} aria-hidden="true" />
            <span>Layouts</span>
          </button>

          {#if layoutsMenuOpen}
            <div
              role="dialog"
              aria-label="Detached workspace layouts"
              data-testid="workspace-layouts-popover"
              style:z-index={LAYERS.MENU}
              class="absolute right-0 mt-1.5 w-72 rounded-xl border border-edge-soft bg-surface shadow-float p-2.5 space-y-2.5"
            >
              <div class="space-y-1.5">
                <label class="text-micro font-medium text-textMuted block" for="workspace-layout-name-input">
                  Save current layout
                </label>
                <div class="flex items-center gap-1.5">
                  <input
                    id="workspace-layout-name-input"
                    type="text"
                    class="flex-1 min-w-0 bg-background border border-edge-soft rounded-lg px-2 py-1 text-xs text-textPrimary"
                    placeholder="e.g. Agent + Preview"
                    bind:value={saveNameInput}
                    data-testid="workspace-layout-name-input"
                    onkeydown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        handleSaveNamedLayout();
                      }
                    }}
                  />
                  <button
                    type="button"
                    class="gp-btn text-micro shrink-0"
                    data-size="sm"
                    data-variant="primary"
                    data-testid="workspace-save-layout-btn"
                    onclick={handleSaveNamedLayout}
                  >
                    {#if justSaved}
                      <Check size={12} aria-hidden="true" />
                      <span>Saved</span>
                    {:else}
                      <Save size={12} aria-hidden="true" />
                      <span>Save</span>
                    {/if}
                  </button>
                </div>
              </div>

              <div class="pt-2 space-y-1">
                <div class="flex items-center justify-between text-micro text-textMuted px-1">
                  <span>Saved for this repository</span>
                  <span class="font-mono">{savedLayouts.length}</span>
                </div>
                {#if savedLayouts.length === 0}
                  <p class="text-micro text-textMuted px-1 py-1.5">
                    No saved layouts yet.
                  </p>
                {:else}
                  <div class="max-h-48 overflow-y-auto space-y-1">
                    {#each savedLayouts as saved (saved.id)}
                      <div
                        class="flex items-center justify-between gap-1.5 px-2 py-1.5 rounded-lg hover:bg-surfaceHover {saved.id === layout.id ? 'bg-surfaceHover/70' : ''}"
                        data-testid="saved-layout-item"
                      >
                        <button
                          type="button"
                          class="flex-1 min-w-0 text-left"
                          onclick={() => handleLoadSavedLayout(saved)}
                        >
                          <div class="text-xs font-medium text-textPrimary truncate">{saved.name}</div>
                          <div class="text-micro text-textMuted truncate">
                            {saved.panes.map((p) => POPOUT_SURFACES[p.surface].shortLabel).join(" · ")}
                          </div>
                        </button>
                        <button
                          type="button"
                          class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                          data-size="sm"
                          aria-label={`Delete layout ${saved.name}`}
                          title="Delete saved layout"
                          onclick={() => handleDeleteSavedLayout(saved.id)}
                        >
                          <Trash2 size={11} aria-hidden="true" />
                        </button>
                      </div>
                    {/each}
                  </div>
                {/if}
              </div>
            </div>
          {/if}
        </div>
      </div>
    </div>

    <!-- Bounded Multi-Pane Split Container (max 3 panes) -->
    <main
      bind:this={workspaceContainer}
      class="flex-1 min-h-0 flex flex-row overflow-hidden relative"
      data-testid="detached-workspace-panes"
    >
      {#each layout.panes as pane, index (pane.id)}
        {@const ratio = layout.ratios[index] ?? 1 / layout.panes.length}
        <section
          class="min-w-0 min-h-0 flex flex-col overflow-hidden bg-background"
          style:flex={`${ratio} 1 0%`}
          data-testid="detached-pane"
          data-pane-surface={pane.surface}
          aria-label={POPOUT_SURFACES[pane.surface].label}
        >
          <header
            class="h-8 shrink-0 px-2 flex items-center justify-between gap-2 bg-surface/75 select-none"
            data-testid="detached-pane-header"
          >
            <div class="flex items-center gap-1.5 min-w-0">
              <Columns3 size={12} class="text-textMuted shrink-0" aria-hidden="true" />
              <select
                aria-label="Switch pane surface"
                data-testid="detached-pane-surface-select"
                class="gp-select text-xs font-medium"
                value={pane.surface}
                onchange={(e) =>
                  handleSwitchSurface(
                    pane.id,
                    (e.currentTarget as HTMLSelectElement).value as PopoutSurfaceKind,
                  )}
              >
                {#each POPOUT_SURFACE_LIST as spec (spec.kind)}
                  <option value={spec.kind}>{spec.label}</option>
                {/each}
              </select>
              {#if pane.filePath}
                <span class="text-micro font-mono text-textMuted truncate" title={pane.filePath}>
                  {pane.filePath}
                </span>
              {/if}
            </div>

            <div class="flex items-center gap-1 shrink-0">
              <button
                type="button"
                class="gp-icon-btn text-textMuted hover:text-textPrimary"
                data-size="sm"
                data-testid="detached-pane-popback-btn"
                aria-label={`Pop ${POPOUT_SURFACES[pane.surface].label} back to main window`}
                title="Pop back to main window"
                onclick={() => void handlePopBackToMain(pane)}
              >
                <CornerUpLeft size={12} aria-hidden="true" />
              </button>
              <button
                type="button"
                class="gp-icon-btn text-textMuted hover:text-danger"
                data-size="sm"
                data-testid="detached-pane-close-btn"
                aria-label={`Close ${POPOUT_SURFACES[pane.surface].label} pane`}
                title={layout.panes.length === 1 ? "Close detached window" : "Close pane"}
                onclick={() => handleRemovePane(pane.id)}
              >
                <X size={12} aria-hidden="true" />
              </button>
            </div>
          </header>

          <div class="flex-1 min-h-0 flex flex-col overflow-hidden relative">
            {#key `${pane.id}:${pane.surface}`}
              <LazyView
                load={SURFACE_LOADERS[pane.surface]}
                name={`Detached ${POPOUT_SURFACES[pane.surface].label}`}
                props={paneProps(pane)}
              />
            {/key}
          </div>
        </section>

        {#if index < layout.panes.length - 1}
          {@const currentPercent = Math.round(ratio * 100)}
          <!-- Justified: WAI-ARIA window-splitter pattern — focusable interactive separator with keyboard and pointer resizing. -->
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
          <div
            role="separator"
            aria-orientation="vertical"
            aria-label={`Resize ${POPOUT_SURFACES[pane.surface].shortLabel} and ${POPOUT_SURFACES[layout.panes[index + 1].surface].shortLabel} panes`}
            tabindex="0"
            aria-valuemin={Math.round(MIN_PANE_RATIO * 100)}
            aria-valuemax={Math.round((1 - MIN_PANE_RATIO) * 100)}
            aria-valuenow={currentPercent}
            data-testid="detached-workspace-splitter"
            data-splitter-index={index}
            title="Drag to resize · double-click to equalize · ←/→ to nudge"
            class="w-[6px] shrink-0 cursor-col-resize bg-edge-soft/60 hover:bg-accent/50 focus-visible:bg-accent/60 focus-visible:outline-none transition-colors {draggingIndex === index ? 'bg-accent/70' : ''}"
            onpointerdown={(e) => startSplitterDrag(index, e)}
            onpointermove={moveSplitterDrag}
            onpointerup={endSplitterDrag}
            onpointercancel={endSplitterDrag}
            onkeydown={(e) => handleSplitterKeydown(index, e)}
            ondblclick={equalizeSplitters}
          ></div>
        {/if}
      {/each}
    </main>
  </div>
{/if}
