<script lang="ts">
  import { onMount } from "svelte";
  import { get } from "svelte/store";
  import { listen } from "@tauri-apps/api/event";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { repoStore } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { themeStore } from "../stores/themeStore";
  import { hostPlatform } from "../stores/platformStore";
  import { isMacOS, isTauri } from "../platform";
  import type { NativeEvent } from "../desktop/nativeActions";
  import { applyUiScale, nativeZoomSetter, normalizeUiScale } from "../ui/uiScale";
  import {
    POPOUT_FIND_EVENT,
    findInitialPopoutFocusTarget,
    focusMainWindow,
    isWindowLocalMenuAction,
    parsePopoutQuery,
    redockPopoutWindow,
    resolvePopoutShortcut,
    stepLocalZoom,
  } from "../windowing/popout";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );
  const activeRepoPath = $derived(target?.repoPath ?? $repoStore.currentPath);
  const macos = $derived($hostPlatform.os === "macos" || isMacOS());
  const focusMainHint = $derived(macos ? "⌘⇧M" : "Ctrl+Shift+M");
  const redockHint = $derived(macos ? "⌘⇧D" : "Ctrl+Shift+D");

  let mainEl = $state<HTMLElement | undefined>(undefined);
  let localZoom = $state(normalizeUiScale(get(interfaceStore).uiFontScale));
  let zoomSetter: ((scale: number) => Promise<void>) | null = null;
  let zoomSetterResolved = false;

  async function applyLocalZoom(scale: number) {
    localZoom = normalizeUiScale(scale);
    if (!zoomSetterResolved) {
      zoomSetter = await nativeZoomSetter(isTauri());
      zoomSetterResolved = true;
    }
    await applyUiScale(localZoom, { setZoom: zoomSetter });
  }

  function handleLocalFind() {
    window.dispatchEvent(new CustomEvent(POPOUT_FIND_EVENT));
  }

  function handleLocalRefresh() {
    void repoStore.refresh();
  }

  function handleFocusMain() {
    void focusMainWindow();
  }

  function handleRedock() {
    if (!target) return;
    void redockPopoutWindow(target.kind, activeRepoPath);
  }

  function handleWindowLocalMenuAction(id: string) {
    if (!isWindowLocalMenuAction(id)) return;
    switch (id) {
      case "focus-filter":
        handleLocalFind();
        break;
      case "refresh":
        handleLocalRefresh();
        break;
      case "zoom-in":
        void applyLocalZoom(stepLocalZoom(localZoom, "in"));
        break;
      case "zoom-out":
        void applyLocalZoom(stepLocalZoom(localZoom, "out"));
        break;
      case "reset-zoom":
        void applyLocalZoom(stepLocalZoom(localZoom, "reset"));
        break;
      case "toggle-theme":
        themeStore.toggle();
        break;
      case "theme-system":
        themeStore.setPreference("system");
        break;
      case "theme-light":
        themeStore.setTheme("light");
        break;
      case "theme-dark":
        themeStore.setTheme("dark");
        break;
    }
  }

  onMount(() => {
    const repoPath = target?.repoPath;
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }

    void applyLocalZoom(localZoom);

    const handlePopoutKeydown = (e: KeyboardEvent) => {
      const action = resolvePopoutShortcut(e, macos);
      if (!action) return;
      e.preventDefault();
      e.stopPropagation();
      switch (action) {
        case "redock":
          handleRedock();
          break;
        case "focus-main":
          handleFocusMain();
          break;
        case "find":
          handleLocalFind();
          break;
        case "refresh":
          handleLocalRefresh();
          break;
        case "zoom-in":
          void applyLocalZoom(stepLocalZoom(localZoom, "in"));
          break;
        case "zoom-out":
          void applyLocalZoom(stepLocalZoom(localZoom, "out"));
          break;
        case "zoom-reset":
          void applyLocalZoom(stepLocalZoom(localZoom, "reset"));
          break;
      }
    };
    window.addEventListener("keydown", handlePopoutKeydown);

    let disposed = false;
    let unlistenMenu: (() => void) | null = null;
    if (isTauri()) {
      void listen<NativeEvent>("gitpulse-menu", (event) => {
        if (disposed || !event.payload?.id) return;
        handleWindowLocalMenuAction(event.payload.id);
      }).then((unlisten) => {
        if (disposed) unlisten();
        else unlistenMenu = unlisten;
      });
    }

    // Place initial keyboard focus inside the mounted view without requiring a
    // mouse click, while never stealing focus once the user has focused a control.
    const kind = target?.kind ?? "diff";
    let observer: MutationObserver | null = null;
    const placeInitialFocus = (): boolean => {
      const container = mainEl ?? null;
      if (!container) return false;
      const active = document.activeElement;
      const canMoveFocus =
        active === null ||
        active === document.body ||
        active === document.documentElement ||
        active === container;
      if (!canMoveFocus) return true;
      const focusTarget = findInitialPopoutFocusTarget(container, kind);
      if (!focusTarget) return false;
      focusTarget.focus();
      return focusTarget !== container;
    };

    const rafId = requestAnimationFrame(() => {
      if (disposed) return;
      if (!placeInitialFocus() && mainEl && typeof MutationObserver !== "undefined") {
        observer = new MutationObserver(() => {
          if (placeInitialFocus()) {
            observer?.disconnect();
            observer = null;
          }
        });
        observer.observe(mainEl, { childList: true, subtree: true });
      }
    });

    return () => {
      disposed = true;
      cancelAnimationFrame(rafId);
      observer?.disconnect();
      window.removeEventListener("keydown", handlePopoutKeydown);
      unlistenMenu?.();
    };
  });
</script>

{#if target}
  <header
    class="h-10 shrink-0 px-3 flex items-center justify-between gap-2 bg-surface select-none"
    data-tauri-drag-region
    data-testid="popout-header"
  >
    <div class="flex items-center gap-2 min-w-0" data-tauri-drag-region>
      <Logo size={16} variant="badge" />
      <span class="text-xs font-semibold text-textPrimary shrink-0">
        {target.kind === "diff" ? "Detached Diff" : "Detached Terminal"}
      </span>
      {#if activeRepoPath}
        <span class="text-border shrink-0" aria-hidden="true">/</span>
        <span class="text-micro font-mono text-textMuted truncate" title={activeRepoPath}>
          {activeRepoPath}
        </span>
      {/if}
    </div>
    <div class="flex items-center gap-1.5 shrink-0">
      <button
        type="button"
        class="flex items-center gap-1.5 h-[26px] px-2 rounded text-xs font-medium text-textMuted hover:bg-surfaceHover hover:text-textPrimary transition-colors cursor-pointer"
        data-testid="popout-focus-main-btn"
        aria-label={`Focus main window (${focusMainHint})`}
        title={`Focus main window (${focusMainHint})`}
        onclick={handleFocusMain}
      >
        <span>Focus Main</span>
        <kbd
          class="text-micro font-mono px-1.5 py-0.5 rounded bg-background border border-border text-textMuted"
          aria-hidden="true"
        >
          {focusMainHint}
        </kbd>
      </button>
      <button
        type="button"
        class="flex items-center gap-1.5 h-[26px] px-2 rounded text-xs font-medium text-textMuted hover:bg-surfaceHover hover:text-textPrimary transition-colors cursor-pointer"
        data-testid="popout-redock-btn"
        aria-label={`Re-dock ${target.kind === "diff" ? "diff" : "terminal"} into main window (${redockHint})`}
        title={`Re-dock into main window (${redockHint})`}
        onclick={handleRedock}
      >
        <span>Re-dock</span>
        <kbd
          class="text-micro font-mono px-1.5 py-0.5 rounded bg-background border border-border text-textMuted"
          aria-hidden="true"
        >
          {redockHint}
        </kbd>
      </button>
    </div>
  </header>
  <main
    bind:this={mainEl}
    tabindex="-1"
    class="flex-1 min-h-0 flex flex-col outline-none"
    data-testid="popout-main"
  >
    {#if target.kind === "diff"}
      <LazyView load={loadDiffViewer} name="Detached Diff" />
    {:else}
      <LazyView
        load={loadTerminalPanel}
        name="Detached Terminal"
        props={{
          repoPath: activeRepoPath,
          visible: true,
          checkouts: $repoStore.openTabs,
        }}
      />
    {/if}
  </main>
{/if}
