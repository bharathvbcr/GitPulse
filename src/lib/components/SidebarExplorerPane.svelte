<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onDestroy, tick, untrack } from "svelte";
  import Maximize2 from "@lucide/svelte/icons/maximize-2";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import ExplorerRail from "./files/ExplorerRail.svelte";
  import {
    clearExplorerBrowseFolder,
    explorerBrowseFolder,
    isExplorerBrowseFolder,
    syncBrowseFolderWithRepo,
  } from "../files/explorerFolder";
  import { opensExplorerPage } from "../files/explorerPageGesture";
  import { showExplorerPage } from "../files/openInCode";
  import { requestPin } from "../files/pinRequests";
  import { requestReveal, treeRevealRequest } from "../files/revealRequests";
  import {
    isFreshExplorerRequest,
    requestDockExplorer,
    resolveFileOpen,
    sidebarExplorerFocusRequest,
    sidebarNavStore,
    type SidebarLastOpen,
  } from "../sidebar/layoutStore";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { terminalDockExpanded } from "../terminal/dockExpansion";
  import { terminalExplorerSidebar } from "../terminal/explorerSidebar";
  import { TERMINAL_SESSION_CANCELED, terminalLaunchRequests } from "../terminal/launchRequests";
  import { describeError } from "../ui/copy/describeFailure";
  import { lastSurface } from "../ui/lastSurface";
  import { platformChord } from "../ui/platformCopy";
  import { hostPlatform } from "../stores/platformStore";

  let {
    repoPath = null,
  }: {
    repoPath?: string | null;
  } = $props();

  const baseRepoPath = $derived(repoPath ?? $currentRepoPath);
  const browseFolderPath = $derived($explorerBrowseFolder?.folderPath ?? null);
  const effectiveRepoPath = $derived(browseFolderPath ?? baseRepoPath);
  const codeViewClick = $derived(platformChord("⌘/Ctrl+Click", "Ctrl+Click", $hostPlatform.os));
  const openTarget = $derived($sidebarNavStore.openTarget);
  const OPEN_TARGETS = ["auto", "code", "tab", "split"] as const;
  let lastClickMods = { altKey: false, metaOrCtrlKey: false };
  /** Where the last click on a file sent it; a double-click follows it (`resolveFileOpen`). */
  let lastOpen: SidebarLastOpen | null = null;
  let inflightOpen: { key: string; controller: AbortController } | null = null;

  $effect(() => {
    const repo = $currentRepoPath;
    untrack(() => syncBrowseFolderWithRepo(repo));
  });

  // Compared by value: passed as `{$repoStore.selectedFilePath}` the prop is a
  // whole-store read, re-evaluated down the tree on every keystroke and poll.
  const selectedFile = $derived($repoStore.selectedFilePath);

  async function handleOpenRepo(repoRoot: string, relativePath: string | null) {
    clearExplorerBrowseFolder();
    const opened = await repoStore.openRepo(repoRoot);
    if (!opened) return;
    if (relativePath) {
      repoStore.selectFilePath(relativePath);
      showExplorerPage();
    }
  }

  onDestroy(() => {
    inflightOpen?.controller.abort();
    inflightOpen = null;
  });

  /**
   * Moves the tree to the dock rather than copying it there: one file tree per
   * checkout, so the dock's Explorer opens and the sidebar goes back to Git.
   */
  function moveExplorerToDock() {
    if (!effectiveRepoPath) return;
    requestDockExplorer(effectiveRepoPath);
    terminalExplorerSidebar.setOpen(true);
    repoStore.setTerminalOpen(true);
    sidebarNavStore.setView("git");
  }

  let paneEl = $state<HTMLDivElement | null>(null);
  /**
   * The request number already answered. A request made while this pane was
   * still loading (the dock asked a moment before the lazy chunk arrived) is
   * still answered on mount; an old one is not.
   */
  let answeredFocus = isFreshExplorerRequest($sidebarExplorerFocusRequest) ? -1 : $sidebarExplorerFocusRequest.n;
  $effect(() => {
    const request = $sidebarExplorerFocusRequest.n;
    if (request === answeredFocus || request === 0) return;
    answeredFocus = request;
    void tick().then(() => {
      paneEl
        ?.querySelector<HTMLElement>('[role="treeitem"][tabindex="0"], [role="tree"], [role="treeitem"], input')
        ?.focus({ preventScroll: true });
    });
  });

  async function handleOpenFile(
    path: string,
    line: number | null = null,
    column: number | null = null,
    pin = false,
  ) {
    const targetRepo = effectiveRepoPath;
    if (!path || !targetRepo) return;
    const mods = lastClickMods;
    lastClickMods = { altKey: false, metaOrCtrlKey: false };
    const now = Date.now();
    const action = isExplorerBrowseFolder(targetRepo)
      ? "code"
      : resolveFileOpen({
          path,
          pin,
          lastOpen,
          now,
          defaultTarget: openTarget,
          // A click here is on the sidebar, which `lastSurface` ignores, so this
          // is where the user was before it; the dock must also be showing.
          // An expanded dock is all there is to see, whatever was used last.
          terminalActive: $repoStore.terminalOpen && ($lastSurface === "terminal" || $terminalDockExpanded),
          altKey: mods.altKey,
          metaOrCtrlKey: mods.metaOrCtrlKey,
        });
    lastOpen = { path, action, at: now };

    if (action === "code") {
      // Double-click keeps the file's tab: the Explorer page owns the tabs, so
      // ask it to pin rather than leave a preview the next click replaces.
      if (pin) requestPin(targetRepo, path);
      if (line !== null) requestReveal(path, line, column);
      repoStore.selectFilePath(path);
      showExplorerPage();
      return;
    }

    // A double-click's keep is its own request, never deduped into its click's.
    const requestKey = `${targetRepo}\0${action}\0${path}\0${line ?? ""}\0${column ?? ""}\0${pin ? "keep" : ""}`;
    if (inflightOpen?.key === requestKey) return;
    inflightOpen?.controller.abort();
    const controller = new AbortController();
    const token = { key: requestKey, controller };
    inflightOpen = token;
    try {
      const requested = terminalLaunchRequests.requestFile(
        targetRepo,
        path,
        line,
        column,
        controller.signal,
        { mode: action, focus: true, keep: pin },
      );
      repoStore.setTerminalOpen(true);
      await requested;
    } catch (error) {
      if (error instanceof Error && error.message === TERMINAL_SESSION_CANCELED) return;
      toastStore.error(describeError(error, "terminal"));
    } finally {
      if (inflightOpen === token) inflightOpen = null;
    }
  }
</script>

<!-- The double-click is a mouse shortcut for the "Open the Explorer page"
     button in the strip below, which is the keyboard's way to the same place;
     `opensExplorerPage` leaves rows, fields and controls their own. -->
<!-- Justified: the capture-phase pointerdown only records which modifier keys
     a click on a file row carried (Alt, ⌘/Ctrl); it handles nothing itself,
     and every row and button inside keeps its own keyboard handling. -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  bind:this={paneEl}
  class="flex-1 min-h-0 flex flex-col overflow-hidden"
  data-testid="sidebar-explorer-pane"
  ondblclick={(event) => {
    if (opensExplorerPage(event)) showExplorerPage();
  }}
  onpointerdowncapture={(event) => {
    lastClickMods = {
      altKey: event.altKey,
      metaOrCtrlKey: event.metaKey || event.ctrlKey,
    };
  }}
>
  <div class="flex-1 min-h-0 overflow-hidden">
    <ExplorerRail
      repoPath={baseRepoPath}
      {selectedFile}
      revealRequest={$treeRevealRequest}
      onSelectFile={(path, line, col) => void handleOpenFile(path, line ?? null, col ?? null)}
      onPinFile={(path) => void handleOpenFile(path, null, null, true)}
      onSelectMatch={(path, line, col) => void handleOpenFile(path, line, col)}
      onOpenRepo={handleOpenRepo}
      supportsBrowseFolder={true}
      openTarget={{
        testidPrefix: "sidebar-explorer",
        targets: OPEN_TARGETS,
        titles: {
          auto: "Open clicked files beside the terminal when it fills the page or was the last thing you used, otherwise in Code view",
          code: "Open clicked files in Code view · Alt+Click opens in terminal split",
          tab: `Open clicked files in a standalone terminal Files tab · ${codeViewClick} opens in Code view`,
          split: `Open clicked files side-by-side in terminal split · ${codeViewClick} opens in Code view`,
        },
      }}
    >
      {#snippet headerActions()}
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          data-testid="sidebar-explorer-open-page"
          aria-label="Open the Explorer page"
          title="Open the Explorer page · or double-click empty space in this pane"
          onclick={showExplorerPage}
        >
          <Maximize2 size={13} />
        </button>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          data-testid="sidebar-explorer-dock-terminal"
          aria-label="Move Explorer to the dock"
          disabled={!effectiveRepoPath}
          title="Move the Explorer beside your terminal sessions; the sidebar goes back to Git"
          onclick={moveExplorerToDock}
        >
          <SquareTerminal size={13} />
        </button>
      {/snippet}
    </ExplorerRail>
  </div>
</div>
