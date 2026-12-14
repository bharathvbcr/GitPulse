<script lang="ts">
  import { onMount } from "svelte";
  import {
    Bot,
    ChevronDown,
    FileDiff,
    FolderTree,
    Globe,
    Layers,
    LayoutGrid,
    Maximize2,
    MessageSquareCode,
    SquareTerminal,
  } from "@lucide/svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { repoStore } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { isMacOS } from "../platform";
  import { invoke } from "../ipc/invoke";
  import { applyUiScale } from "../ui/uiScale";
  import { LAYERS } from "../ui/layers";
  import type { FileBlob } from "../files/types";
  import {
    POPOUT_KINDS,
    buildPopoutUrl,
    parsePopoutQuery,
    popoutWindowTitle,
    type PopoutKind,
  } from "../windowing/popout";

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

  type DocumentPreviewKind = "markdown" | "html" | "svg";

  interface SurfaceMeta {
    kind: PopoutKind;
    label: string;
    headerTitle: string;
    icon: typeof FileDiff;
  }

  const SURFACE_META: Record<PopoutKind, SurfaceMeta> = {
    diff: { kind: "diff", label: "Diff", headerTitle: "Detached Diff", icon: FileDiff },
    terminal: { kind: "terminal", label: "Terminal", headerTitle: "Detached Terminal", icon: SquareTerminal },
    explorer: { kind: "explorer", label: "Explorer", headerTitle: "Detached Explorer", icon: FolderTree },
    agents: { kind: "agents", label: "Agents", headerTitle: "Detached Agents", icon: Bot },
    mavi: { kind: "mavi", label: "Mavi", headerTitle: "Detached Mavi", icon: MessageSquareCode },
    fleet: { kind: "fleet", label: "Fleet", headerTitle: "Detached Fleet", icon: LayoutGrid },
    preview: { kind: "preview", label: "Preview", headerTitle: "Detached Preview", icon: Globe },
  };

  function detectDocumentPreviewKind(filePath: string | null | undefined): DocumentPreviewKind | null {
    if (!filePath) return null;
    const lower = filePath.toLowerCase();
    if (lower.endsWith(".md") || lower.endsWith(".markdown") || lower.endsWith(".mdx")) {
      return "markdown";
    }
    if (lower.endsWith(".html") || lower.endsWith(".htm")) {
      return "html";
    }
    if (lower.endsWith(".svg")) {
      return "svg";
    }
    return null;
  }

  const initialTarget =
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null;

  let activeKind = $state<PopoutKind | null>(initialTarget?.kind ?? null);
  let activeFilePath = $state<string | null>(initialTarget?.filePath ?? null);
  let activePreviewUrl = $state<string | null>(initialTarget?.previewUrl ?? null);
  let switcherOpen = $state(false);
  let switcherRoot: HTMLDivElement | undefined = $state();

  let previewBlob = $state.raw<FileBlob | null>(null);
  let previewLoading = $state(false);
  let previewError = $state<string | null>(null);

  const macos = isMacOS();
  const popoutBrowserTabId = `popout-browser-${Math.random().toString(36).slice(2, 10)}`;

  const activeRepoPath = $derived(initialTarget?.repoPath ?? $repoStore.currentPath ?? null);
  const activeMeta = $derived(activeKind ? SURFACE_META[activeKind] : null);
  const documentPreviewKind = $derived(
    activeKind === "preview" ? detectDocumentPreviewKind(activeFilePath) : null,
  );
  const headerSubtitle = $derived(
    activeKind === "preview" && activeFilePath
      ? activeFilePath
      : activeRepoPath,
  );

  async function loadPreviewBlob(repoPath: string, filePath: string) {
    previewLoading = true;
    previewError = null;
    try {
      previewBlob = await invoke<FileBlob>("cmd_get_file_blob", {
        repoPath,
        filePath,
        commitId: null,
        withDigest: false,
      });
    } catch (err) {
      previewBlob = null;
      previewError = err instanceof Error ? err.message : String(err);
    } finally {
      previewLoading = false;
    }
  }

  $effect(() => {
    const docKind = documentPreviewKind;
    const repo = activeRepoPath;
    const file = activeFilePath;
    if (!docKind || !repo || !file) {
      previewBlob = null;
      previewError = null;
      previewLoading = false;
      return;
    }
    void loadPreviewBlob(repo, file);
  });

  function switchSurface(nextKind: PopoutKind) {
    activeKind = nextKind;
    if (nextKind !== "preview") {
      activeFilePath = null;
      activePreviewUrl = null;
    }
    switcherOpen = false;
    if (typeof window !== "undefined") {
      const nextUrl = buildPopoutUrl(nextKind, activeRepoPath, window.location.href, {
        filePath: nextKind === "preview" ? activeFilePath : null,
        previewUrl: nextKind === "preview" ? activePreviewUrl : null,
      });
      window.history.replaceState(null, "", nextUrl);
      document.title = popoutWindowTitle(nextKind, activeRepoPath, activeFilePath);
    }
  }

  function resetZoom() {
    interfaceStore.resetZoom();
    void applyUiScale(1);
  }

  function onWindowPointerDown(event: PointerEvent) {
    if (!switcherOpen || !switcherRoot) return;
    if (event.target instanceof Node && !switcherRoot.contains(event.target)) {
      switcherOpen = false;
    }
  }

  function onWindowKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" && switcherOpen) {
      switcherOpen = false;
    }
  }

  onMount(() => {
    const repoPath = initialTarget?.repoPath;
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }
    if (initialTarget && typeof document !== "undefined") {
      document.title = popoutWindowTitle(
        initialTarget.kind,
        initialTarget.repoPath,
        initialTarget.filePath,
      );
    }
  });
</script>

<svelte:window onpointerdown={onWindowPointerDown} onkeydown={onWindowKeydown} />

{#if activeKind && activeMeta}
  <header
    data-waylode-moddable="true"
    data-waylode-region="titlebar"
    class="gp-glass relative bg-background shrink-0 select-none flex items-center justify-between gap-2 {macos
      ? 'h-12 pr-3'
      : 'h-10 px-3'}"
    style:z-index={LAYERS.SCROLL_CUE}
    data-tauri-drag-region
    data-testid="popout-header"
  >
    <div class="flex items-center gap-2 min-w-0 h-full" data-tauri-drag-region>
      {#if macos}
        <div class="gp-traffic-inset h-full shrink-0" data-tauri-drag-region></div>
      {/if}
      <div class="flex items-center gap-2 min-w-0" data-tauri-drag-region>
        <Logo size={16} variant="badge" />
        <span class="text-xs font-semibold text-textPrimary whitespace-nowrap">
          {activeMeta.headerTitle}
        </span>
        {#if headerSubtitle}
          <span class="text-border select-none" aria-hidden="true">/</span>
          <span class="text-micro font-mono text-textMuted truncate">
            {headerSubtitle}
          </span>
        {/if}
      </div>
    </div>

    <div class="gp-titlebar-actions flex items-center gap-1.5 shrink-0">
      <div bind:this={switcherRoot} class="relative">
        <button
          type="button"
          class="gp-btn text-meta inline-flex items-center gap-1.5"
          data-size="sm"
          aria-haspopup="menu"
          aria-expanded={switcherOpen}
          data-testid="popout-surface-switcher"
          onclick={() => (switcherOpen = !switcherOpen)}
        >
          <Layers size={12} />
          <span>Switch Surface</span>
          <ChevronDown size={11} class="text-textMuted" />
        </button>

        {#if switcherOpen}
          <div
            role="menu"
            aria-label="Switch detached surface"
            class="absolute right-0 mt-1 w-44 rounded-lg border border-border bg-surface shadow-lg py-1"
            style:z-index={LAYERS.MENU}
            data-testid="popout-surface-menu"
          >
            {#each POPOUT_KINDS as kind (kind)}
              {@const meta = SURFACE_META[kind]}
              {@const Icon = meta.icon}
              <button
                type="button"
                role="menuitemradio"
                aria-checked={activeKind === kind}
                class="w-full px-2.5 py-1.5 text-left text-meta flex items-center gap-2 hover:bg-surfaceHover transition-colors {activeKind === kind
                  ? 'text-accent font-medium bg-accent/10'
                  : 'text-textPrimary'}"
                data-testid={`popout-switch-${kind}`}
                onclick={() => switchSurface(kind)}
              >
                <Icon size={13} class="shrink-0" />
                <span class="truncate">{meta.label}</span>
              </button>
            {/each}
          </div>
        {/if}
      </div>

      <button
        type="button"
        class="gp-icon-btn text-textMuted hover:text-textPrimary"
        data-size="sm"
        aria-label="Reset zoom"
        title="Reset zoom to 100%"
        data-testid="popout-zoom-reset"
        onclick={resetZoom}
      >
        <Maximize2 size={13} />
      </button>
    </div>
  </header>

  <main
    data-waylode-moddable="true"
    data-waylode-region="workspace"
    data-waylode-view={activeKind}
    class="flex-1 min-h-0 flex flex-col bg-background overflow-hidden"
    data-testid="popout-workspace"
  >
    {#if activeKind === "diff"}
      <LazyView load={loadDiffViewer} name="Detached Diff" />
    {:else if activeKind === "terminal"}
      <LazyView
        load={loadTerminalPanel}
        name="Detached Terminal"
        props={{
          repoPath: activeRepoPath,
          visible: true,
          checkouts: $repoStore.openTabs,
          detached: true,
        }}
      />
    {:else if activeKind === "explorer"}
      <LazyView load={loadFileViewer} name="Detached Explorer" />
    {:else if activeKind === "agents"}
      <LazyView load={loadAgentsView} name="Detached Agents" props={{ active: true }} />
    {:else if activeKind === "mavi"}
      <LazyView load={loadMaviView} name="Detached Mavi" />
    {:else if activeKind === "fleet"}
      <LazyView load={loadFleetView} name="Detached Fleet" props={{ active: true }} />
    {:else if activeKind === "preview"}
      {#if documentPreviewKind && activeFilePath}
        {#if previewLoading}
          <div class="flex-1 flex items-center justify-center text-meta text-textMuted">
            Loading preview for <span class="font-mono ml-1">{activeFilePath}</span>…
          </div>
        {:else if previewError}
          <div class="flex-1 flex flex-col items-center justify-center gap-2 p-4 text-center">
            <p class="text-meta text-danger">{previewError}</p>
            {#if activeRepoPath}
              <button
                type="button"
                class="gp-btn text-meta"
                data-size="sm"
                onclick={() => activeRepoPath && activeFilePath && void loadPreviewBlob(activeRepoPath, activeFilePath)}
              >
                Try again
              </button>
            {/if}
          </div>
        {:else if previewBlob}
          {#if documentPreviewKind === "markdown"}
            <LazyView
              load={loadMarkDevViewer}
              name="Detached Markdown Preview"
              props={{
                filePath: activeFilePath,
                blob: previewBlob,
                repoPathOverride: activeRepoPath,
                readOnly: true,
              }}
            />
          {:else if documentPreviewKind === "html"}
            <LazyView
              load={loadHtmlPreviewViewer}
              name="Detached HTML Preview"
              props={{
                filePath: activeFilePath,
                blob: previewBlob,
                repoPathOverride: activeRepoPath,
                readOnly: true,
              }}
            />
          {:else if documentPreviewKind === "svg"}
            <LazyView
              load={loadSvgPreviewViewer}
              name="Detached SVG Preview"
              props={{
                filePath: activeFilePath,
                blob: previewBlob,
                repoPathOverride: activeRepoPath,
                readOnly: true,
              }}
            />
          {/if}
        {/if}
      {:else}
        <LazyView
          load={loadBrowserSession}
          name="Detached Browser Preview"
          props={{
            tabId: popoutBrowserTabId,
            onscreen: true,
            initialUrl: activePreviewUrl ?? undefined,
          }}
        />
      {/if}
    {/if}
  </main>
{/if}
