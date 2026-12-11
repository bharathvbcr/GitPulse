<script lang="ts">
  import { onMount, tick } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { ChevronDown, FileCode, Layers, LayoutGrid, Minimize2, Search, Terminal } from "@lucide/svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import CommandPalette from "./CommandPalette.svelte";
  import { repoStore } from "../stores/repoStore";
  import { hostPlatform } from "../stores/platformStore";
  import { isTauri } from "../platform";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { applyUiScale, MAX_UI_SCALE, MIN_UI_SCALE, nativeZoomSetter } from "../ui/uiScale";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { shellOwnsKey } from "../keyboard/terminalFocus";
  import { LAYERS } from "../ui/layers";
  import type { NativeEvent } from "../desktop/nativeActions";
  import type { PopoutPaletteScope } from "../palette/catalog";
  import {
    dispatchWindowCommand,
    focusWindow,
    getCurrentWindowLabel,
    listOpenWindows,
    parsePopoutQuery,
    popoutWindowTitle,
    redockWindow,
    WINDOWS_CHANGED_EVENT,
    type WindowEntry,
  } from "../windowing/popout";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );
  const activeRepoPath = $derived(target?.repoPath ?? $repoStore.currentPath ?? null);

  let currentWindowLabel = $state("waylode-popout-diff-1");
  let openWindows = $state<WindowEntry[]>([]);
  let windowsMenuOpen = $state(false);
  let paletteOpenSignal = $state(0);
  let localScale = $state(1);
  let zoomSetter: ((scale: number) => Promise<void>) | null = null;
  let mainEl: HTMLElement | undefined = $state();
  let switcherEl: HTMLDivElement | undefined = $state();

  const displayedWindows = $derived.by<WindowEntry[]>(() => {
    if (openWindows.length > 0) return openWindows;
    if (!target) return [];
    return [
      {
        label: "main",
        kind: "main",
        title: "Waylode — Main Window",
        repoPath: activeRepoPath,
        focused: false,
      },
      {
        label: currentWindowLabel,
        kind: target.kind,
        title: popoutWindowTitle(target.kind, activeRepoPath),
        repoPath: activeRepoPath,
        focused: true,
      },
    ];
  });

  function applyLocalTheme(mode: "toggle" | "dark" | "light" | "system") {
    if (typeof document === "undefined") return;
    const root = document.documentElement;
    let next: "dark" | "light";
    if (mode === "dark" || mode === "light") {
      next = mode;
    } else if (mode === "system") {
      next =
        typeof window !== "undefined" &&
        typeof window.matchMedia === "function" &&
        window.matchMedia("(prefers-color-scheme: dark)").matches
          ? "dark"
          : "light";
    } else {
      next = root.classList.contains("dark") ? "light" : "dark";
    }
    root.classList.toggle("dark", next === "dark");
    root.classList.toggle("light", next === "light");
  }

  async function setLocalZoom(next: number) {
    const clamped = Math.min(MAX_UI_SCALE, Math.max(MIN_UI_SCALE, Math.round(next * 100) / 100));
    localScale = clamped;
    await applyUiScale(clamped, { setZoom: zoomSetter });
  }

  function focusFindInView() {
    const input = mainEl?.querySelector<HTMLElement>(
      'input[type="search"], input[placeholder*="Filter"], input[placeholder*="Search"], input[placeholder*="Find"]',
    );
    if (input) {
      input.focus();
      return;
    }
    window.dispatchEvent(new CustomEvent("gitpulse:popout-find"));
  }

  async function handleFocusWindow(label: string) {
    windowsMenuOpen = false;
    if (label === currentWindowLabel) return;
    if (isTauri()) {
      await focusWindow(label);
    }
  }

  async function handleRedock() {
    windowsMenuOpen = false;
    if (isTauri()) {
      await redockWindow(currentWindowLabel);
      return;
    }
    if (typeof window !== "undefined" && typeof window.close === "function") {
      window.close();
    }
  }

  function openPopoutPalette() {
    windowsMenuOpen = false;
    paletteOpenSignal += 1;
  }

  function handleLocalMenuAction(payload: NativeEvent) {
    switch (payload.id) {
      case "palette":
        openPopoutPalette();
        break;
      case "zoom-in":
        void setLocalZoom(localScale + 0.1);
        break;
      case "zoom-out":
        void setLocalZoom(localScale - 0.1);
        break;
      case "reset-zoom":
        void setLocalZoom(1);
        break;
      case "toggle-theme":
        applyLocalTheme("toggle");
        break;
      case "theme-dark":
        applyLocalTheme("dark");
        break;
      case "theme-light":
        applyLocalTheme("light");
        break;
      case "theme-system":
        applyLocalTheme("system");
        break;
      case "refresh":
        void repoStore.refresh();
        break;
      case "focus-filter":
        focusFindInView();
        break;
      case "redock-focused-window":
        void handleRedock();
        break;
      case "focus-window":
        if (payload.path) void handleFocusWindow(payload.path);
        break;
      default:
        break;
    }
  }

  async function dispatchOrRunLocal(id: string) {
    if (isTauri()) {
      const dispatched = await dispatchWindowCommand(id, { targetLabel: currentWindowLabel });
      if (dispatched) return;
    }
    handleLocalMenuAction({ id });
  }

  function handlePopoutKeydown(e: KeyboardEvent) {
    if (isImeComposition(e)) return;
    if (e.key === "Escape" && windowsMenuOpen) {
      e.preventDefault();
      windowsMenuOpen = false;
      return;
    }
    if (shellOwnsKey(e)) return;

    const primary = e.metaKey || e.ctrlKey;
    if (!primary || e.altKey) return;
    const key = e.key.toLowerCase();

    if (!e.shiftKey && key === "k") {
      windowsMenuOpen = false;
      return;
    }

    if (e.shiftKey && key === "d") {
      e.preventDefault();
      void dispatchOrRunLocal("redock-focused-window");
      return;
    }
    if (!e.shiftKey && key === "r") {
      e.preventDefault();
      void dispatchOrRunLocal("refresh");
      return;
    }
    if (!e.shiftKey && key === "f" && target?.kind === "diff") {
      e.preventDefault();
      void dispatchOrRunLocal("focus-filter");
      return;
    }
    if (key === "=" || key === "+") {
      e.preventDefault();
      void dispatchOrRunLocal("zoom-in");
      return;
    }
    if (key === "-") {
      e.preventDefault();
      void dispatchOrRunLocal("zoom-out");
      return;
    }
    if (key === "0") {
      e.preventDefault();
      void dispatchOrRunLocal("reset-zoom");
    }
  }

  function handleDocumentPointerDown(e: PointerEvent) {
    if (!windowsMenuOpen || !switcherEl) return;
    if (!switcherEl.contains(e.target as Node)) {
      windowsMenuOpen = false;
    }
  }

  const popoutPaletteScope = $derived.by<PopoutPaletteScope | null>(() => {
    if (!target) return null;
    return {
      kind: target.kind,
      repoPath: activeRepoPath,
      currentWindowLabel,
      openWindows: displayedWindows,
      onFocusWindow: handleFocusWindow,
      onRedock: handleRedock,
      onFind: target.kind === "diff" ? focusFindInView : undefined,
      onRefresh: () => dispatchOrRunLocal("refresh"),
      onToggleTheme: () => applyLocalTheme("toggle"),
      onZoomIn: () => setLocalZoom(localScale + 0.1),
      onZoomOut: () => setLocalZoom(localScale - 0.1),
      onResetZoom: () => setLocalZoom(1),
    };
  });

  onMount(() => {
    const repoPath = target?.repoPath;
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }

    const cleanups: Array<() => void> = [];
    let disposed = false;

    window.addEventListener("keydown", handlePopoutKeydown);
    cleanups.push(() => window.removeEventListener("keydown", handlePopoutKeydown));
    document.addEventListener("pointerdown", handleDocumentPointerDown);
    cleanups.push(() => document.removeEventListener("pointerdown", handleDocumentPointerDown));

    void nativeZoomSetter(isTauri()).then((setter) => {
      if (!disposed) zoomSetter = setter;
    });

    void getCurrentWindowLabel().then((label) => {
      if (!disposed) currentWindowLabel = label;
    });

    if (isTauri()) {
      void listOpenWindows()
        .then((windows) => {
          if (!disposed) openWindows = windows;
        })
        .catch(() => {});

      void listen<NativeEvent>("gitpulse-menu", (event) => {
        if (!disposed && event.payload) handleLocalMenuAction(event.payload);
      }).then((unlisten) => {
        if (disposed) unlisten();
        else cleanups.push(unlisten);
      });

      void listen<WindowEntry[]>(WINDOWS_CHANGED_EVENT, (event) => {
        if (!disposed && Array.isArray(event.payload)) openWindows = event.payload;
      }).then((unlisten) => {
        if (disposed) unlisten();
        else cleanups.push(unlisten);
      });
    }

    // Place initial focus inside the mounted view so keyboard actions work
    // immediately after the popout opens without an extra click.
    void tick().then(() => {
      if (disposed || !mainEl) return;
      const focusable = mainEl.querySelector<HTMLElement>(
        'input, textarea, button, [tabindex]:not([tabindex="-1"])',
      );
      (focusable ?? mainEl).focus({ preventScroll: true });
    });

    return () => {
      disposed = true;
      for (const cleanup of cleanups) cleanup();
    };
  });
</script>

{#if target}
  <div
    role="banner"
    class="h-10 shrink-0 px-3 flex items-center justify-between gap-3 bg-surface border-b border-border select-none"
    data-tauri-drag-region
    data-testid="popout-header"
  >
    <div class="flex items-center gap-2 min-w-0">
      <Logo size={16} variant="badge" />
      <span class="text-xs font-semibold text-textPrimary shrink-0">
        {target.kind === "diff" ? "Detached Diff" : "Detached Terminal"}
      </span>
      {#if activeRepoPath}
        <span class="text-textMuted/60 text-xs shrink-0" aria-hidden="true">/</span>
        <span class="text-micro font-mono text-textMuted truncate" title={activeRepoPath}>
          {activeRepoPath}
        </span>
      {/if}
    </div>

    <div class="flex items-center gap-2 shrink-0" data-tauri-drag-region="false">
      <div class="relative" bind:this={switcherEl}>
        <button
          type="button"
          class="h-7 px-2.5 inline-flex items-center gap-1.5 rounded-md border border-border bg-background/60 hover:bg-surfaceHover text-xs font-medium text-textPrimary transition-colors"
          data-testid="popout-windows-switcher"
          aria-haspopup="menu"
          aria-expanded={windowsMenuOpen}
          onclick={() => (windowsMenuOpen = !windowsMenuOpen)}
        >
          <Layers size={13} class="text-textMuted shrink-0" />
          <span>Windows ({displayedWindows.length})</span>
          <ChevronDown size={13} class="text-textMuted shrink-0" />
        </button>

        {#if windowsMenuOpen}
          <div
            role="menu"
            aria-label="Open windows"
            class="absolute right-0 mt-1.5 w-72 rounded-lg border border-edgeStrong bg-surface shadow-float py-1.5 text-xs"
            style="z-index: {LAYERS.MENU}"
          >
            <div class="px-2.5 py-1 text-[11px] font-semibold uppercase tracking-wider text-textMuted">
              Open Windows
            </div>
            {#each displayedWindows as win (win.label)}
              {@const isCurrent = win.label === currentWindowLabel}
              <button
                type="button"
                role="menuitem"
                class="w-full px-2.5 py-2 flex items-center gap-2 text-left hover:bg-surfaceHover transition-colors"
                onclick={() => void handleFocusWindow(win.label)}
              >
                <span class="text-textMuted shrink-0">
                  {#if win.kind === "terminal"}
                    <Terminal size={14} />
                  {:else if win.kind === "diff"}
                    <FileCode size={14} />
                  {:else}
                    <LayoutGrid size={14} />
                  {/if}
                </span>
                <span class="min-w-0 flex-1">
                  <span class="block truncate font-medium text-textPrimary">{win.title}</span>
                  {#if win.repoPath}
                    <span class="block truncate text-[11px] font-mono text-textMuted">{win.repoPath}</span>
                  {/if}
                </span>
                {#if isCurrent}
                  <span class="gp-chip shrink-0" data-kind="label" data-tone="accent">Current</span>
                {/if}
              </button>
            {/each}
            <div class="my-1 border-t border-border"></div>
            <button
              type="button"
              role="menuitem"
              class="w-full px-2.5 py-1.5 flex items-center justify-between text-textMuted hover:text-textPrimary hover:bg-surfaceHover transition-colors"
              onclick={openPopoutPalette}
            >
              <span class="inline-flex items-center gap-1.5">
                <Search size={13} />
                <span>Window Switcher &amp; Actions…</span>
              </span>
              <kbd class="gp-keycap">{shortcutTextLabel("⌘K", $hostPlatform.os)}</kbd>
            </button>
          </div>
        {/if}
      </div>

      <button
        type="button"
        class="h-7 px-2.5 inline-flex items-center gap-1.5 rounded-md border border-border bg-background/60 hover:bg-surfaceHover text-xs font-medium text-textPrimary transition-colors"
        data-testid="popout-redock-button"
        title="Close this detached window and return focus to the main window"
        onclick={() => void handleRedock()}
      >
        <Minimize2 size={13} class="text-textMuted shrink-0" />
        <span>Re-dock</span>
        <kbd class="gp-keycap">{shortcutTextLabel("⌘⇧D", $hostPlatform.os)}</kbd>
      </button>
    </div>
  </div>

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

  {#if popoutPaletteScope}
    <CommandPalette openSignal={paletteOpenSignal} popoutScope={popoutPaletteScope} />
  {/if}
{/if}
