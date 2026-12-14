<script lang="ts">
  /**
   * Dedicated Quick Open dialog (`Cmd+P` / `Ctrl+P`).
   *
   * Consumes the single repository file listing owner (`src/lib/files/repoListing.ts`),
   * ranks open tabs first followed by path-boundary fuzzy matches with no `/`
   * prefix clutter, and supports opening in the focused pane (`Enter`) or an
   * adjacent split pane (`Cmd+Enter` / `Ctrl+Enter`).
   */
  import { onMount, tick, untrack } from "svelte";
  import { fade, scale } from "svelte/transition";
  import { Columns2, LoaderCircle, Search, X } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { hostPlatform } from "../stores/platformStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { listRepoFiles, peekRepoListing } from "../files/repoListing";
  import { openTabsRegistry } from "../files/openTabsRegistry";
  import { rankQuickOpenFiles, type QuickOpenCandidate } from "../files/quickOpen";
  import { requestSplitOpen } from "../files/splitOpenRequests";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { formatError } from "../ui/formatError";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import LanguageLogo from "./LanguageLogo.svelte";

  let { openSignal = 0 }: { openSignal?: number } = $props();

  let isOpen = $state(false);
  let query = $state("");
  let highlighted = $state(0);
  let files = $state.raw<readonly string[]>([]);
  let loading = $state(false);
  let loadError = $state<string | null>(null);
  let servedSignal = 0;
  let inflight: AsyncGuard | null = null;
  let inputEl: HTMLInputElement | undefined = $state();
  let listEl: HTMLDivElement | undefined = $state();
  let previousFocus: HTMLElement | null = null;

  const repoPath = $derived($currentRepoPath);
  const openTabsForRepo = $derived(repoPath ? ($openTabsRegistry[repoPath] ?? []) : []);
  const results = $derived<QuickOpenCandidate[]>(
    rankQuickOpenFiles(files, openTabsForRepo, query),
  );

  function closeModal() {
    if (!isOpen) return;
    inflight?.cancel();
    isOpen = false;
    const toRestore = previousFocus;
    previousFocus = null;
    if (toRestore && toRestore.isConnected) {
      queueMicrotask(() => toRestore.focus());
    }
  }

  async function loadListing(repo: string, force = false) {
    inflight?.cancel();
    const held = force ? null : peekRepoListing(repo);
    if (held) {
      files = held;
      loading = false;
      loadError = null;
      return;
    }
    const guard = createAsyncGuard();
    inflight = guard;
    loading = true;
    loadError = null;
    try {
      const next = await listRepoFiles(repo, { force });
      if (!guard.isLive()) return;
      files = next;
    } catch (err) {
      if (!guard.isLive()) return;
      loadError = formatError(err);
      files = [];
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  async function openModal() {
    if (!isOpen) {
      previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    }
    isOpen = true;
    query = "";
    highlighted = 0;
    loadError = null;
    const repo = repoPath;
    if (repo) {
      void loadListing(repo);
    } else {
      files = [];
      loading = false;
    }
    await tick();
    inputEl?.focus();
    inputEl?.select();
  }

  function openCandidate(candidate: QuickOpenCandidate, inSplit: boolean) {
    const repo = repoPath;
    if (!repo) return;
    closeModal();
    if (inSplit) {
      requestSplitOpen(repo, candidate.path, "horizontal");
    } else {
      repoStore.selectFilePath(candidate.path);
    }
    interfaceStore.setGlobalSurface("repository");
    repoStore.setActiveTab("code", "explorer");
  }

  function scrollHighlightedIntoView() {
    const row = listEl?.querySelector<HTMLElement>(`[data-quick-open-idx="${highlighted}"]`);
    row?.scrollIntoView({ block: "nearest" });
  }

  function handleKeydown(event: KeyboardEvent) {
    if (!isOpen || isImeComposition(event)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeModal();
      return;
    }
    if (event.key === "ArrowDown") {
      event.preventDefault();
      if (results.length > 0) {
        highlighted = (highlighted + 1) % results.length;
        void tick().then(scrollHighlightedIntoView);
      }
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      if (results.length > 0) {
        highlighted = (highlighted - 1 + results.length) % results.length;
        void tick().then(scrollHighlightedIntoView);
      }
      return;
    }
    if (event.key === "Enter") {
      const selected = results[highlighted];
      if (!selected) return;
      event.preventDefault();
      event.stopPropagation();
      const splitRequested = event.metaKey || event.ctrlKey;
      openCandidate(selected, splitRequested);
    }
  }

  function renderHighlightedPath(path: string, indices: readonly number[]): Array<{ text: string; hit: boolean }> {
    if (indices.length === 0) return [{ text: path, hit: false }];
    const set = new Set(indices);
    const out: Array<{ text: string; hit: boolean }> = [];
    let current = "";
    let currentHit = set.has(0);
    for (let i = 0; i < path.length; i += 1) {
      const hit = set.has(i);
      if (hit !== currentHit) {
        if (current) out.push({ text: current, hit: currentHit });
        current = path[i]!;
        currentHit = hit;
      } else {
        current += path[i]!;
      }
    }
    if (current) out.push({ text: current, hit: currentHit });
    return out;
  }

  $effect(() => {
    const sig = openSignal;
    if (sig > 0 && sig !== servedSignal) {
      servedSignal = sig;
      untrack(() => void openModal());
    }
  });

  $effect(() => {
    void query;
    const len = results.length;
    untrack(() => {
      if (highlighted >= len) {
        highlighted = Math.max(0, len - 1);
      }
    });
  });

  onMount(() => () => inflight?.cancel());
</script>

{#if isOpen}
  <div
    class="fixed inset-0 flex items-start justify-center pt-[12vh] px-4 gp-scrim"
    style="z-index: {LAYERS.MODAL}"
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    role="presentation"
    onclick={(e) => { if (e.target === e.currentTarget) closeModal(); }}
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      role="dialog"
      tabindex="-1"
      aria-modal="true"
      aria-label="Quick open file"
      data-quick-open-modal
      onkeydown={handleKeydown}
      class="w-full max-w-2xl bg-surface border border-edge rounded-xl shadow-2xl overflow-hidden flex flex-col max-h-[68vh]"
    >
      <div class="flex items-center gap-2 px-3 py-2.5 gp-section-edge shrink-0">
        <Search size={15} class="text-textMuted shrink-0" />
        <input
          bind:this={inputEl}
          bind:value={query}
          type="text"
          role="combobox"
          aria-expanded="true"
          aria-controls="quick-open-listbox"
          aria-activedescendant={results[highlighted] ? `quick-open-opt-${highlighted}` : undefined}
          placeholder={repoPath ? "Go to file… (no / needed)" : "Open a repository to browse files"}
          disabled={!repoPath}
          data-quick-open-input
          class="flex-1 min-w-0 bg-transparent text-sm text-textPrimary placeholder:text-textMuted outline-none"
        />
        {#if loading}
          <LoaderCircle size={14} class="animate-spin text-textMuted shrink-0" />
        {/if}
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          aria-label="Close quick open"
          onclick={closeModal}
        >
          <X size={14} />
        </button>
      </div>

      <div
        bind:this={listEl}
        id="quick-open-listbox"
        role="listbox"
        aria-label="Matching repository files"
        class="flex-1 min-h-0 overflow-y-auto py-1"
      >
        {#if !repoPath}
          <div class="px-4 py-8 text-center text-xs text-textMuted">
            No active repository. Open a repository first.
          </div>
        {:else if loadError}
          <div class="px-4 py-6 text-center text-xs text-danger flex flex-col items-center gap-2">
            <span>{loadError}</span>
            <button type="button" class="gp-btn" data-size="sm" onclick={() => repoPath && void loadListing(repoPath, true)}>
              Try again
            </button>
          </div>
        {:else if loading && results.length === 0}
          <div class="px-4 py-8 text-center text-xs text-textMuted">
            Loading repository files…
          </div>
        {:else if results.length === 0}
          <div class="px-4 py-8 text-center text-xs text-textMuted">
            No matching files for "{query}"
          </div>
        {:else}
          {#each results as item, idx (item.path)}
            {@const active = idx === highlighted}
            {@const spans = renderHighlightedPath(item.path, item.matchIndices)}
            <div
              id={`quick-open-opt-${idx}`}
              role="option"
              aria-selected={active}
              tabindex="-1"
              data-quick-open-idx={idx}
              class="flex items-center gap-2 px-3 py-1.5 mx-1 rounded cursor-pointer text-xs {active ? 'bg-accent/15 text-textPrimary' : 'text-textPrimary hover:bg-surfaceHover'}"
              onmouseenter={() => (highlighted = idx)}
              onclick={(e) => openCandidate(item, e.metaKey || e.ctrlKey)}
              onkeydown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  openCandidate(item, e.metaKey || e.ctrlKey);
                }
              }}
            >
              <LanguageLogo filePath={item.path} size={14} />
              <div class="flex-1 min-w-0 flex items-baseline gap-2">
                <span class="font-medium truncate">{item.name}</span>
                <span class="font-mono text-micro text-textMuted truncate">
                  {#each spans as part}<span class={part.hit ? "text-accent font-semibold" : ""}>{part.text}</span>{/each}
                </span>
              </div>
              {#if item.isOpenTab}
                <span class="px-1.5 py-0.5 rounded bg-accent/15 text-accent text-micro shrink-0">Open</span>
              {/if}
              <button
                type="button"
                class="gp-icon-btn shrink-0 opacity-70 hover:opacity-100"
                title="Open in split ({shortcutTextLabel('⌘Enter', $hostPlatform.os)})"
                aria-label={`Open ${item.path} in split`}
                onclick={(e) => { e.stopPropagation(); openCandidate(item, true); }}
              >
                <Columns2 size={13} />
              </button>
            </div>
          {/each}
        {/if}
      </div>

      <div class="px-3 py-1.5 bg-background/60 flex items-center justify-between text-micro text-textMuted shrink-0">
        <div class="flex items-center gap-3">
          <span><kbd class="px-1.5 py-0.5 rounded bg-surface border border-edge font-mono text-micro">Enter</kbd> open</span>
          <span><kbd class="px-1.5 py-0.5 rounded bg-surface border border-edge font-mono text-micro">{shortcutTextLabel("⌘Enter", $hostPlatform.os)}</kbd> open in split</span>
          <span><kbd class="px-1.5 py-0.5 rounded bg-surface border border-edge font-mono text-micro">Esc</kbd> close</span>
        </div>
        <span class="tabular-nums">{results.length} {results.length === 1 ? "file" : "files"}</span>
      </div>
    </div>
  </div>
{/if}
