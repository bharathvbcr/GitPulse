<script lang="ts">
  import { FileCode2, RefreshCw } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import { listRepoFiles } from "../files/repoListing";
  import { isHtmlFile } from "../files/htmlPreview";
  import type { FileBlob } from "../files/types";
  import { currentRepoPath } from "../stores/repoStore";
  import { describeError } from "../ui/copy/describeFailure";
  import HtmlPreviewViewer from "./files/HtmlPreviewViewer.svelte";

  let {
    repoPath = null,
    filePath = null,
    onSelectFile,
  }: {
    repoPath?: string | null;
    filePath?: string | null;
    onSelectFile?: (path: string) => void;
  } = $props();

  const effectiveRepo = $derived(repoPath ?? $currentRepoPath);
  let activeFile = $state<string | null>(null);
  let htmlFiles = $state<string[]>([]);
  let loadingFiles = $state(false);
  let blob = $state<FileBlob | null>(null);
  let loadingBlob = $state(false);
  let loadError = $state<string | null>(null);

  $effect(() => {
    if (filePath && filePath !== activeFile) {
      activeFile = filePath;
    }
  });

  async function refreshFileList(repo: string) {
    loadingFiles = true;
    try {
      const files = await listRepoFiles(repo);
      const filtered = files.filter((f) => isHtmlFile(f));
      htmlFiles = filtered;
      if (!activeFile && filtered.length > 0) {
        activeFile = filtered[0];
        onSelectFile?.(filtered[0]);
      }
    } catch {
      htmlFiles = [];
    } finally {
      loadingFiles = false;
    }
  }

  async function loadBlob(repo: string, target: string) {
    loadingBlob = true;
    loadError = null;
    try {
      const result = await invoke<FileBlob>("cmd_get_file_blob", {
        repoPath: repo,
        filePath: target,
        commitId: null,
      });
      blob = result;
    } catch (error) {
      blob = null;
      loadError = describeError(error, "file");
    } finally {
      loadingBlob = false;
    }
  }

  $effect(() => {
    const repo = effectiveRepo;
    if (!repo) {
      htmlFiles = [];
      blob = null;
      return;
    }
    void refreshFileList(repo);
  });

  $effect(() => {
    const repo = effectiveRepo;
    const target = activeFile;
    if (!repo || !target) {
      blob = null;
      return;
    }
    void loadBlob(repo, target);
  });

  function chooseFile(nextPath: string) {
    activeFile = nextPath || null;
    if (nextPath) onSelectFile?.(nextPath);
  }
</script>

<div class="flex-1 min-h-0 flex flex-col bg-background" data-testid="detached-html-preview-pane">
  {#if !effectiveRepo}
    <div class="flex-1 flex flex-col items-center justify-center p-6 text-center gap-2 text-textMuted">
      <FileCode2 size={24} class="opacity-60" aria-hidden="true" />
      <p class="text-xs font-medium text-textPrimary">No repository selected</p>
      <p class="text-micro">Open a repository to preview static HTML files in this pane.</p>
    </div>
  {:else}
    {#if htmlFiles.length > 1 || (!activeFile && htmlFiles.length > 0)}
      <div class="shrink-0 px-2.5 py-1.5 bg-surface/60 flex items-center gap-2">
        <label class="text-micro text-textMuted shrink-0" for="detached-html-file-select">HTML file</label>
        <select
          id="detached-html-file-select"
          class="gp-select flex-1 min-w-0 font-mono text-micro"
          value={activeFile ?? ""}
          onchange={(e) => chooseFile((e.currentTarget as HTMLSelectElement).value)}
        >
          {#if !activeFile}
            <option value="">Select an HTML file…</option>
          {/if}
          {#each htmlFiles as candidate (candidate)}
            <option value={candidate}>{candidate}</option>
          {/each}
        </select>
        <button
          type="button"
          class="gp-icon-btn text-textMuted"
          data-size="sm"
          aria-label="Refresh HTML file"
          title="Refresh HTML file"
          onclick={() => {
            if (effectiveRepo && activeFile) void loadBlob(effectiveRepo, activeFile);
          }}
        >
          <RefreshCw size={12} aria-hidden="true" />
        </button>
      </div>
    {/if}

    {#if loadingBlob}
      <div class="flex-1 flex items-center justify-center text-xs text-textMuted">
        Loading HTML preview…
      </div>
    {:else if loadError}
      <div class="flex-1 flex flex-col items-center justify-center p-6 text-center gap-2">
        <p class="text-xs font-medium text-danger">Couldn't load HTML file</p>
        <p class="text-micro text-textMuted font-mono">{loadError}</p>
      </div>
    {:else if activeFile && blob}
      <HtmlPreviewViewer
        filePath={activeFile}
        {blob}
        repoPathOverride={effectiveRepo}
        readOnly={true}
      />
    {:else}
      <div class="flex-1 flex flex-col items-center justify-center p-6 text-center gap-2 text-textMuted">
        <FileCode2 size={24} class="opacity-60" aria-hidden="true" />
        <p class="text-xs font-medium text-textPrimary">
          {loadingFiles ? "Scanning repository for HTML files…" : "No HTML files found"}
        </p>
        <p class="text-micro">
          Open an <code class="font-mono">.html</code> file from Files or switch this pane to another surface.
        </p>
      </div>
    {/if}
  {/if}
</div>
