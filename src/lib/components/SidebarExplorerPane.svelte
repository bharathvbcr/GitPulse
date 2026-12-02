<script lang="ts">
  import { onDestroy } from "svelte";
  import { SquareTerminal } from "@lucide/svelte";
  import DockedExplorer, { type DockedExplorerOpen } from "./files/DockedExplorer.svelte";
  import { requestPin } from "../files/pinRequests";
  import { requestReveal, treeRevealRequest } from "../files/revealRequests";
  import { resolveFileOpen, sidebarNavStore, type SidebarLastOpen } from "../sidebar/layoutStore";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { terminalExplorerSidebar } from "../terminal/explorerSidebar";
  import { TERMINAL_SESSION_CANCELED, terminalLaunchRequests } from "../terminal/launchRequests";
  import { describeError } from "../ui/copy/describeFailure";
  import { lastSurface } from "../ui/lastSurface";

  let {
    repoPath = null,
  }: {
    repoPath?: string | null;
  } = $props();

  const effectiveRepoPath = $derived(repoPath ?? $currentRepoPath);
  const openTarget = $derived($sidebarNavStore.openTarget);
  /** Where the last click on a file sent it; a double-click follows it (`resolveFileOpen`). */
  let lastOpen: SidebarLastOpen | null = null;
  let inflightOpen: { key: string; controller: AbortController } | null = null;

  onDestroy(() => {
    inflightOpen?.controller.abort();
    inflightOpen = null;
  });

  /** The full Explorer page, through the page owner every Explorer entry uses. */
  function openExplorerPage() {
    repoStore.setActiveTab("code", "explorer");
  }

  /**
   * Moves the Explorer into the terminal. Opening the terminal's column claims
   * the Explorer (`explorerHome`), so this sidebar goes back to its Git view.
   */
  function moveExplorerToTerminal() {
    if (!effectiveRepoPath) return;
    terminalExplorerSidebar.setOpen(true);
    repoStore.setTerminalOpen(true);
  }

  async function handleOpenFile({ path, line, column, keep: pin, altKey, metaOrCtrlKey }: DockedExplorerOpen) {
    const targetRepo = effectiveRepoPath;
    if (!path || !targetRepo) return;
    const now = Date.now();
    const action = resolveFileOpen({
      path,
      pin,
      lastOpen,
      now,
      defaultTarget: openTarget,
      // A click here is on the sidebar, which `lastSurface` ignores, so this
      // is where the user was before it; the dock must also be showing.
      terminalActive: $lastSurface === "terminal" && $repoStore.terminalOpen,
      altKey,
      metaOrCtrlKey,
    });
    lastOpen = { path, action, at: now };

    if (action === "code") {
      // Double-click keeps the file's tab: the Explorer page owns the tabs, so
      // ask it to pin rather than leave a preview the next click replaces.
      if (pin) requestPin(targetRepo, path);
      requestReveal(path, line, column);
      repoStore.selectFilePath(path);
      repoStore.setActiveTab("code", "explorer");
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

<DockedExplorer
  surface="sidebar"
  repoPath={effectiveRepoPath}
  selectedFile={$repoStore.selectedFilePath}
  revealRequest={$treeRevealRequest}
  onOpen={(request) => void handleOpenFile(request)}
  onOpenExplorerPage={openExplorerPage}
>
  {#snippet trailing()}
    <button
      type="button"
      class="gp-icon-btn hover:text-accent"
      data-size="sm"
      data-testid="sidebar-explorer-dock-terminal"
      aria-label="Move Explorer into the terminal"
      disabled={!effectiveRepoPath}
      title="Move the Explorer into the terminal · this sidebar goes back to Git"
      onclick={moveExplorerToTerminal}
    >
      <SquareTerminal size={12} />
    </button>
  {/snippet}
</DockedExplorer>

