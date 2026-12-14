<script lang="ts">
  import { Search, X } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import type { CommitTargetKind } from "../stores/commitTargetStore";
  import type { FixupTargetCandidate } from "../repos/storeTypes";

  let {
    repoPath,
    initialMode = "fixup",
    onSelect,
    onClose,
  }: {
    repoPath: string | null;
    initialMode?: CommitTargetKind;
    onSelect: (mode: CommitTargetKind, candidate: FixupTargetCandidate) => void;
    onClose: () => void;
  } = $props();

  let mode = $state<CommitTargetKind>("fixup");
  $effect(() => {
    mode = initialMode;
  });
  let query = $state("");
  let candidates = $state<FixupTargetCandidate[]>([]);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let seq = 0;

  async function search(q: string) {
    if (!repoPath) {
      candidates = [];
      return;
    }
    const current = ++seq;
    loading = true;
    error = null;
    try {
      const results = await invoke<FixupTargetCandidate[]>("cmd_search_fixup_targets", {
        repoPath,
        query: q.trim() || undefined,
        limit: 20,
      });
      if (current !== seq) return;
      candidates = results;
    } catch (err: unknown) {
      if (current !== seq) return;
      error = err instanceof Error ? err.message : String(err);
      candidates = [];
    } finally {
      if (current === seq) loading = false;
    }
  }

  $effect(() => {
    void repoPath;
    void search(query);
  });
</script>

<div
  class="flex flex-col gap-1.5 rounded-lg border border-edge bg-background p-2"
  data-testid="commit-target-picker"
>
  <div class="flex items-center justify-between gap-1.5">
    <div class="flex items-center gap-1" role="group" aria-label="Target mode">
      <button
        type="button"
        class="gp-btn px-2! text-micro {mode === 'fixup' ? 'bg-accent/15 text-accent' : ''}"
        data-size="sm"
        data-variant="ghost"
        onclick={() => (mode = "fixup")}
      >
        Fixup
      </button>
      <button
        type="button"
        class="gp-btn px-2! text-micro {mode === 'squash' ? 'bg-accent/15 text-accent' : ''}"
        data-size="sm"
        data-variant="ghost"
        onclick={() => (mode = "squash")}
      >
        Squash
      </button>
    </div>
    <button
      type="button"
      class="rounded p-0.5 text-textMuted hover:text-textPrimary"
      onclick={onClose}
      aria-label="Close target search"
    >
      <X size={12} />
    </button>
  </div>
  <div class="relative flex items-center">
    <Search size={11} class="pointer-events-none absolute left-2 text-textMuted" />
    <input
      type="text"
      value={query}
      oninput={(e) => {
        query = (e.currentTarget as HTMLInputElement).value;
      }}
      placeholder="Search commits by hash or subject…"
      aria-label="Search fixup or squash target commits"
      class="gp-field w-full pl-6! text-micro font-mono"
    />
  </div>
  {#if loading}
    <div class="px-1 py-1 text-micro text-textMuted">Searching commits…</div>
  {:else if error}
    <div class="px-1 py-1 text-micro text-danger">{error}</div>
  {:else if candidates.length === 0}
    <div class="px-1 py-1 text-micro text-textMuted">No matching commits found.</div>
  {:else}
    <ul class="max-h-36 overflow-y-auto gp-scroll space-y-0.5">
      {#each candidates as candidate (candidate.oid)}
        <li>
          <button
            type="button"
            class="flex w-full items-center gap-1.5 rounded px-1.5 py-1 text-left text-micro hover:bg-surfaceHover"
            onclick={() => onSelect(mode, candidate)}
          >
            <span class="shrink-0 font-mono text-accent">{candidate.short_oid}</span>
            <span class="min-w-0 flex-1 truncate text-textPrimary">{candidate.summary}</span>
          </button>
        </li>
      {/each}
    </ul>
  {/if}
</div>
