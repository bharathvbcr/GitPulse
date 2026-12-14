<script lang="ts">
  import { onMount } from "svelte";
  import {
    Command,
    Maximize2,
    Minimize2,
    Terminal as TerminalIcon,
  } from "@lucide/svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import LazyMount from "./LazyMount.svelte";
  import { repoStore } from "../stores/repoStore";
  import { isMacOS, isTauri } from "../platform";
  import { invoke } from "../ipc/invoke";
  import type { FileBlob } from "../files/types";
  import {
    listWorkspaceWindows,
    parsePopoutQuery,
    popoutHeaderLabel,
    redockPopoutWindow,
    takePopoutHandoff,
    updatePopoutGeometry,
    type PopoutHandoff,
  } from "../windowing/popout";
  import {
    currentWindowLabel,
    installWindowSyncBridge,
    publishWindowSync,
  } from "../windowing/windowSync";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");
  const loadFileViewer: ViewLoader = () => import("./FileViewer.svelte");
  const loadAgentsView: ViewLoader = () => import("./AgentsView.svelte");
  const loadMaviView: ViewLoader = () => import("./mavi/MaviView.svelte");
  const loadFleetView: ViewLoader = () => import("./FleetView.svelte");
  const loadBrowserSession: ViewLoader = () => import("./BrowserSession.svelte");
  const loadMarkDevViewer: ViewLoader = () => import("./files/MarkDevViewer.svelte");
  const loadHtmlPreviewViewer: ViewLoader = () => import("./files/HtmlPreviewViewer.svelte");
  const loadSvgPreviewViewer: ViewLoader = () => import("./files/SvgPreviewViewer.svelte");
  const loadCommandPalette: ViewLoader = () => import("./CommandPalette.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );
  const macos = isMacOS();
  const windowLabel = $derived(target?.windowLabel ?? currentWindowLabel());

  let handoff = $state<PopoutHandoff | null>(null);
  let displayLabel = $state<string | null>(null);
  let splitTerminalOpen = $state(false);
  let redocking = $state(false);
  let syncedWithMain = $state(true);
  let previewBlob = $state.raw<FileBlob | null>(null);
  let previewError = $state<string | null>(null);
  let previewLoading = $state(false);
  let paletteMounted = $state(false);
  let paletteOpenSignal = $state(0);

  const effectiveRepoPath = $derived(
    handoff?.repoPath ?? target?.repoPath ?? $repoStore.currentPath ?? null,
  );
  const effectiveFilePath = $derived(handoff?.filePath ?? target?.filePath ?? null);
  const effectiveTabId = $derived(
    handoff?.tabId ?? target?.tabId ?? `popout-browser-${windowLabel}`,
  );
  const effectiveUrl = $derived(handoff?.url ?? target?.url ?? undefined);
  const isFilePreview = $derived(
    target?.kind === "markdown" || target?.kind === "html" || target?.kind === "svg",
  );
  const supportsSplitTerminal = $derived(
    target?.kind === "agents" || target?.kind === "mavi",
  );

  function openCommandPalette() {
    paletteMounted = true;
    paletteOpenSignal += 1;
  }

  async function handleRedock() {
    if (!target || redocking) return;
    redocking = true;
    try {
      const payload: PopoutHandoff = {
        ...(handoff ?? {}),
        kind: target.kind,
        repoPath: effectiveRepoPath,
        filePath: effectiveFilePath,
        tabId: effectiveTabId,
        url: effectiveUrl ?? null,
        splitTerminal: splitTerminalOpen,
      };
      const ok = await redockPopoutWindow(windowLabel, payload);
      if (!ok && typeof window !== "undefined") {
        window.close();
      }
    } finally {
      redocking = false;
    }
  }

  async function loadPreviewBlob(repoPath: string, filePath: string) {
    previewLoading = true;
    previewError = null;
    try {
      previewBlob = await invoke<FileBlob>("cmd_get_file_blob", {
        repoPath,
        filePath,
      });
    } catch (err) {
      previewBlob = null;
      previewError = err instanceof Error ? err.message : String(err);
    } finally {
      previewLoading = false;
    }
  }

  $effect(() => {
    if (isFilePreview && effectiveRepoPath && effectiveFilePath) {
      void loadPreviewBlob(effectiveRepoPath, effectiveFilePath);
    }
  });

  onMount(() => {
    const label = windowLabel;
    displayLabel = target?.displayLabel ?? "Display 1";
    const stopSync = installWindowSyncBridge(label);

    const onKeydown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        openCommandPalette();
      }
    };
    window.addEventListener("keydown", onKeydown);

    void (async () => {
      const taken = await takePopoutHandoff(label).catch(() => null);
      if (taken) {
        handoff = taken;
        if (taken.splitTerminal) {
          splitTerminalOpen = true;
        }
      }
      const repoPath = taken?.repoPath ?? target?.repoPath;
      if (repoPath && $repoStore.currentPath !== repoPath) {
        void repoStore.openRepo(repoPath);
      }
      if (isTauri()) {
        const windows = await listWorkspaceWindows().catch(() => []);
        const self = windows.find((w) => w.label === label);
        if (self?.surface.displayLabel) {
          displayLabel = self.surface.displayLabel;
        }
      }
      await publishWindowSync(
        "window-heartbeat",
        { kind: target?.kind ?? "unknown", repoPath: repoPath ?? null },
        label,
      );
      syncedWithMain = true;
    })();

    const onResize = () => {
      if (isTauri() && label.startsWith("waylode-popout-")) {
        void updatePopoutGeometry(label, null, displayLabel);
      }
    };
    window.addEventListener("resize", onResize);

    return () => {
      stopSync();
      window.removeEventListener("keydown", onKeydown);
      window.removeEventListener("resize", onResize);
    };
  });
</script>

{#if target}
  <div class="h-screen w-screen flex flex-col bg-background text-textPrimary overflow-hidden">
    <header
      class="h-12 shrink-0 px-4 flex items-center justify-between bg-surface/75 backdrop-blur-md border-b border-edge select-none z-20"
      class:pl-[78px]={macos}
      data-tauri-drag-region
      data-testid="popout-header"
      data-waylode-moddable="true"
      data-waylode-region="popout-header"
    >
      <div class="flex items-center gap-2.5 min-w-0" data-tauri-drag-region>
        <div class="w-6 h-6 rounded-md bg-accent/15 border border-accent/30 flex items-center justify-center shrink-0">
          <Logo size={14} variant="badge" />
        </div>
        <span class="text-sm font-semibold text-textPrimary tracking-tight whitespace-nowrap">
          {popoutHeaderLabel(target.kind)}
        </span>
        {#if effectiveRepoPath}
          <span class="text-edge select-none">/</span>
          <span class="text-xs font-mono text-textMuted truncate" title={effectiveRepoPath}>
            {effectiveRepoPath}
          </span>
        {/if}
      </div>

      <div class="flex items-center gap-2 shrink-0">
        {#if displayLabel}
          <span
            class="inline-flex items-center gap-1.5 h-6 px-2 rounded-md bg-background/80 border border-edge text-micro font-medium text-textMuted"
            data-testid="popout-display-badge"
          >
            <span class="w-1.5 h-1.5 rounded-full bg-accent"></span>
            {displayLabel}
          </span>
        {/if}

        {#if supportsSplitTerminal}
          <button
            type="button"
            class="gp-icon-btn h-7 px-2 gap-1 text-xs border border-edge rounded-md {splitTerminalOpen ? 'text-accent bg-accent/10 border-accent/30' : 'text-textMuted hover:text-textPrimary'}"
            title={splitTerminalOpen ? "Hide synced terminal pane" : "Show synced terminal pane"}
            aria-pressed={splitTerminalOpen}
            data-testid="popout-split-terminal-btn"
            onclick={() => (splitTerminalOpen = !splitTerminalOpen)}
          >
            <TerminalIcon size={13} />
            <span>Terminal</span>
          </button>
        {/if}

        <button
          type="button"
          class="gp-icon-btn h-7 px-2 gap-1 text-xs border border-edge rounded-md text-textMuted hover:text-textPrimary"
          title="Open Command Palette (⌘K)"
          aria-label="Open Command Palette"
          data-testid="popout-palette-btn"
          data-waylode-protected="true"
          onclick={openCommandPalette}
        >
          <Command size={13} />
        </button>

        <button
          type="button"
          class="inline-flex items-center gap-1.5 h-7 px-2.5 rounded-md bg-surface hover:bg-surfaceHover border border-edge text-xs font-medium text-textPrimary transition-colors disabled:opacity-50"
          title="Re-dock this surface back into the main Waylode window"
          data-testid="popout-redock-btn"
          disabled={redocking}
          onclick={() => void handleRedock()}
        >
          {#if redocking}
            <Minimize2 size={13} class="text-accent" />
          {:else}
            <Maximize2 size={13} class="text-accent" />
          {/if}
          <span>Re-dock</span>
        </button>
      </div>
    </header>

    <main
      class="flex-1 min-h-0 flex w-full overflow-hidden"
      data-waylode-moddable="true"
      data-waylode-region="popout-workspace"
      data-popout-kind={target.kind}
    >
      <div class="flex-1 min-w-0 min-h-0 flex flex-col">
        {#if target.kind === "diff"}
          <LazyView load={loadDiffViewer} name="Detached Diff" />
        {:else if target.kind === "terminal"}
          <LazyView
            load={loadTerminalPanel}
            name="Detached Terminal"
            props={{
              repoPath: effectiveRepoPath,
              visible: true,
              checkouts: $repoStore.openTabs,
            }}
          />
        {:else if target.kind === "files"}
          <LazyView load={loadFileViewer} name="Detached Files" />
        {:else if target.kind === "agents"}
          <LazyView load={loadAgentsView} name="Detached Agents" />
        {:else if target.kind === "mavi"}
          <LazyView load={loadMaviView} name="Detached Mavi" />
        {:else if target.kind === "fleet"}
          <LazyView load={loadFleetView} name="Detached Fleet" props={{ active: true }} />
        {:else if target.kind === "browser"}
          <LazyView
            load={loadBrowserSession}
            name="Detached Browser Preview"
            props={{
              tabId: effectiveTabId,
              onscreen: true,
              initialUrl: effectiveUrl,
              reparentExisting: Boolean(handoff?.tabId || target.tabId),
            }}
          />
        {:else if isFilePreview}
          {#if previewLoading}
            <div class="flex-1 flex items-center justify-center text-xs text-textMuted">
              Loading {effectiveFilePath ?? "preview"}…
            </div>
          {:else if previewError}
            <div class="flex-1 flex items-center justify-center p-6 text-xs text-danger">
              Could not load preview: {previewError}
            </div>
          {:else if previewBlob && effectiveFilePath}
            {#if target.kind === "markdown"}
              <LazyView
                load={loadMarkDevViewer}
                name="Detached Markdown"
                props={{
                  filePath: effectiveFilePath,
                  blob: previewBlob,
                  repoPathOverride: effectiveRepoPath,
                }}
              />
            {:else if target.kind === "html"}
              <LazyView
                load={loadHtmlPreviewViewer}
                name="Detached HTML Preview"
                props={{
                  filePath: effectiveFilePath,
                  blob: previewBlob,
                  repoPathOverride: effectiveRepoPath,
                }}
              />
            {:else}
              <LazyView
                load={loadSvgPreviewViewer}
                name="Detached SVG Preview"
                props={{
                  filePath: effectiveFilePath,
                  blob: previewBlob,
                  repoPathOverride: effectiveRepoPath,
                }}
              />
            {/if}
          {:else}
            <div class="flex-1 flex items-center justify-center text-xs text-textMuted">
              Select a file to preview in this detached window.
            </div>
          {/if}
        {/if}
      </div>

      {#if supportsSplitTerminal && splitTerminalOpen}
        <aside
          class="w-[45%] min-w-[320px] h-full flex flex-col border-l border-edge bg-background"
          data-testid="popout-split-terminal"
        >
          <LazyView
            load={loadTerminalPanel}
            name="Synced Terminal"
            props={{
              repoPath: effectiveRepoPath,
              visible: true,
              checkouts: $repoStore.openTabs,
            }}
          />
        </aside>
      {/if}
    </main>

    <footer
      class="h-6 shrink-0 px-3 border-t border-edge bg-surface/60 flex items-center justify-between text-micro text-textMuted select-none"
      data-testid="popout-sync-footer"
    >
      <span class="inline-flex items-center gap-1.5">
        <span class="w-1.5 h-1.5 rounded-full {syncedWithMain ? 'bg-accent' : 'bg-warn'}"></span>
        {syncedWithMain ? "Synced with Main" : "Reconnecting to Main…"}
      </span>
      <span class="font-mono text-micro opacity-75">{windowLabel}</span>
    </footer>
  </div>

  {#if paletteMounted}
    <LazyMount
      load={loadCommandPalette}
      name="The command palette"
      props={{ openSignal: paletteOpenSignal }}
    />
  {/if}
{/if}
