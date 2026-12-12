<script lang="ts">
  import { onMount } from "svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import PromptModal from "./PromptModal.svelte";
  import { repoStore } from "../stores/repoStore";
  import { parsePopoutQuery } from "../windowing/popout";
  import {
    handlePopoutCloseRequest,
    POPOUT_CLOSE_REQUESTED_EVENT,
  } from "../windowing/popoutClose";
  import { isTauri } from "../platform";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );

  onMount(() => {
    const repoPath = target?.repoPath;
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }

    if (target?.kind !== "terminal" || !isTauri()) {
      return;
    }

    let disposed = false;
    let promptInFlight = false;
    let unlisten: (() => void) | null = null;

    void import("@tauri-apps/api/window")
      .then(({ getCurrentWindow }) =>
        getCurrentWindow().listen<unknown>(POPOUT_CLOSE_REQUESTED_EVENT, (event) => {
          if (disposed || promptInFlight) return;
          promptInFlight = true;
          void handlePopoutCloseRequest(event.payload)
            .catch(() => {})
            .finally(() => {
              promptInFlight = false;
            });
        }),
      )
      .then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {});

    return () => {
      disposed = true;
      unlisten?.();
      unlisten = null;
    };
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
      <LazyView load={loadDiffViewer} name="Detached Diff" />
    {:else}
      <LazyView
        load={loadTerminalPanel}
        name="Detached Terminal"
        props={{
          repoPath: target.repoPath ?? $repoStore.currentPath,
          visible: true,
          checkouts: $repoStore.openTabs,
        }}
      />
    {/if}
  </main>
  <div data-waylode-protected="true" class="contents">
    <PromptModal />
  </div>
{/if}
