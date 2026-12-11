<script lang="ts">
  import { onMount } from "svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import PromptModal from "./PromptModal.svelte";
  import ToastContainer from "./ToastContainer.svelte";
  import Tooltip from "./Tooltip.svelte";
  import { diagnostics, formatDiagnosticFailure } from "../diagnostics/diagnostics";
  import { createPaneCrashReporter } from "../diagnostics/paneCrash";
  import { cancelPrompt } from "../stores/modalStore";
  import { repoStore } from "../stores/repoStore";
  import { INTERNAL_ERROR_COPY } from "../ui/copy/describeFailure";
  import { isProgrammingError } from "../ui/formatError";
  import { LAYERS } from "../ui/layers";
  import { parsePopoutQuery } from "../windowing/popout";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );

  const paneCrashes = createPaneCrashReporter(diagnostics, () => ({
    view: target?.kind ?? "popout",
    section: "popout",
    repo: target?.repoPath ?? $repoStore.currentPath,
    file: null,
  }));

  function handlePromptCrash(error: unknown) {
    paneCrashes.report("popout-prompt", error);
    // Unblock callers awaiting askConfirm/askText/askChoice if PromptModal crashes mid-prompt.
    queueMicrotask(() => cancelPrompt());
  }

  onMount(() => {
    const repoPath = target?.repoPath;
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }
  });
</script>

{#snippet overlayFailed(error: unknown, reset: () => void)}
  <!-- Minimal crash isolation so an overlay error cannot take down the detached window. -->
  <div
    class="fixed bottom-4 left-4 gp-card p-3 flex items-center gap-2 text-xs text-textMuted shadow-float"
    style="z-index: {LAYERS.MODAL};"
    title={isProgrammingError(error) ? INTERNAL_ERROR_COPY : formatDiagnosticFailure(error)}
  >
    <span>Couldn't render overlay.</span>
    <button type="button" class="gp-btn" onclick={() => reset()}>Reset</button>
  </div>
{/snippet}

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

  <ToastContainer showDndToggle={false} />
  <svelte:boundary failed={overlayFailed} onerror={(error) => paneCrashes.report("popout-overlays", error)}>
    <Tooltip />
  </svelte:boundary>
  <div data-waylode-protected="true" class="contents">
    <svelte:boundary failed={overlayFailed} onerror={handlePromptCrash}>
      <PromptModal />
    </svelte:boundary>
  </div>
{/if}
