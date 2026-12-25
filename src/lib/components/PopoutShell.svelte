<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
  import { onMount } from "svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import PromptModal from "./PromptModal.svelte";
  import ToastContainer from "./ToastContainer.svelte";
  import Tooltip from "./Tooltip.svelte";
  import { whenMainReady } from "../boot/bootReady";
  import { diagnostics } from "../diagnostics/diagnostics";
  import { isTauri } from "../platform";
  import { repoStore } from "../stores/repoStore";
  import { parsePopoutQuery } from "../windowing/popout";
  import { openPopoutSelection } from "../windowing/popoutSelection";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );

  onMount(() => {
    const repoPath = target?.repoPath ?? null;
    const selection = target?.selection;
    if (selection) {
      let cancelled = false;
      let unlisten: (() => void) | undefined;
      const show = () =>
        openPopoutSelection(repoStore, selection, {
          repoPath,
          currentPath: () => $repoStore.currentPath,
          ready: whenMainReady,
          cancelled: () => cancelled,
        }).catch((error) => diagnostics.warn("popout:selection", error));
      void show();
      if (isTauri()) {
        // The same diff popped out again brings this window forward
        // (src-tauri/src/desktop/popout.rs), whatever it has moved on to.
        getCurrentWebviewWindow()
          .listen("popout-show-selection", () => void show())
          .then(
            (stop) => (cancelled ? stop() : (unlisten = stop)),
            (error) => diagnostics.warn("popout:show-selection", error),
          );
      }
      return () => {
        cancelled = true;
        unlisten?.();
      };
    }
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }
  });
</script>

{#if target}
  <div
    role="banner"
    class="h-9 shrink-0 px-3 flex items-center justify-between bg-surface select-none"
    data-tauri-drag-region
    data-testid="popout-header"
  >
    <div class="flex items-center gap-2 min-w-0">
      <Logo size={16} variant="badge" />
      <span class="text-xs font-semibold text-textPrimary">
        {target.kind === "diff" ? "Detached Diff" : "Detached Terminal"}
      </span>
      {#if target.repoPath ?? $repoStore.currentPath}
        <span class="text-micro font-mono text-textMuted truncate">
          {target.repoPath ?? $repoStore.currentPath}
        </span>
      {/if}
    </div>
  </div>
  <main class="flex-1 min-h-0 flex flex-col">
    {#if target.kind === "diff"}
      <LazyView load={loadDiffViewer} name="Detached Diff" props={{ detached: true }} />
    {:else}
      <LazyView
        load={loadTerminalPanel}
        name="Detached Terminal"
        props={{
          repoPath: target.repoPath ?? $repoStore.currentPath,
          visible: true,
          checkouts: $repoStore.openTabs,
          detached: true,
        }}
      />
    {/if}
  </main>
  <!-- The diff and terminal ask before discarding, closing or pasting, and
       report failures: without these hosts a popout's prompt never appears. -->
  <ToastContainer />
  <Tooltip />
  <div data-waylode-protected="true" class="contents">
    <PromptModal />
  </div>
{/if}
