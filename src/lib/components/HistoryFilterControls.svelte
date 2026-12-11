<script lang="ts">
  /**
   * Compact inline filter controls (`Date`, `Topology`, `More`) mounted inside
   * History's existing `ViewContextBar` row so `CommitTable` keeps its full
   * vertical height.
   *
   * Every control reads from and writes back to `$filterStore.searchQuery` as
   * the single canonical filter state, so keyboard power users can type, copy,
   * and edit every token in `PageSearch`.
   */
  import { Calendar, GitMerge, SlidersHorizontal, Square, SquareCheck } from "@lucide/svelte";
  import { filterStore } from "../stores/filterStore";
  import {
    formatLocalIsoDate,
    readFilterTokens,
    upsertFilterToken,
    type MergeFilter,
    type SignedFilter,
  } from "../filter/queryTokens";
  import { portal } from "../dom/portal";
  import { foldTarget } from "../ui/headerSlots";
  import { popover, popoverExit, restoreFocusTo } from "../ui/popover";
  import { LAYERS } from "../ui/layers";

  type OpenMenu = "date" | "topology" | "more" | null;

  const folded = $derived($foldTarget !== null);

  let openMenu = $state<OpenMenu>(null);
  let dateBtn: HTMLButtonElement | undefined = $state();
  let topologyBtn: HTMLButtonElement | undefined = $state();
  let moreBtn: HTMLButtonElement | undefined = $state();

  const parsed = $derived(readFilterTokens($filterStore.searchQuery));
  const dateActive = $derived(Boolean(parsed.date || parsed.since || parsed.until));
  const topologyActive = $derived(parsed.firstParent || parsed.merges !== null);
  const moreActive = $derived(
    Boolean(parsed.body || parsed.grep || parsed.pickaxe || parsed.diffRegex || parsed.signed),
  );

  function setToken(key: string, value: string | null) {
    filterStore.setSearch(upsertFilterToken($filterStore.searchQuery, key, value));
  }

  function applyRelativeDays(daysAgo: number) {
    const d = new Date();
    d.setDate(d.getDate() - daysAgo);
    let next = upsertFilterToken($filterStore.searchQuery, "date", null);
    next = upsertFilterToken(next, "until", null);
    next = upsertFilterToken(next, "since", formatLocalIsoDate(d));
    filterStore.setSearch(next);
  }

  function clearDate() {
    let next = upsertFilterToken($filterStore.searchQuery, "date", null);
    next = upsertFilterToken(next, "since", null);
    next = upsertFilterToken(next, "until", null);
    filterStore.setSearch(next);
  }

  function setMerges(value: MergeFilter | null) {
    setToken("merges", value);
  }

  function setSigned(value: SignedFilter | null) {
    setToken("signed", value);
  }

  function clearMore() {
    let next = upsertFilterToken($filterStore.searchQuery, "body", null);
    next = upsertFilterToken(next, "grep", null);
    next = upsertFilterToken(next, "pickaxe", null);
    next = upsertFilterToken(next, "diff-regex", null);
    next = upsertFilterToken(next, "signed", null);
    filterStore.setSearch(next);
  }

  function toggleMenu(menu: Exclude<OpenMenu, null>) {
    openMenu = openMenu === menu ? null : menu;
  }

  const activeTrigger = $derived(
    openMenu === "date" ? dateBtn : openMenu === "topology" ? topologyBtn : openMenu === "more" ? moreBtn : undefined,
  );

  const dismissal = $derived({
    anchor: { kind: "element" as const, element: activeTrigger, gap: 4, align: "start" as const },
    inset: 8,
    revision: `${openMenu ?? ""}|${$filterStore.searchQuery}`,
    dismiss: { inside: "[data-history-filter-menu]", escape: "bubble" as const, resize: true },
    onDismiss: (reason: string) => {
      const target = activeTrigger;
      openMenu = null;
      if (reason === "escape") restoreFocusTo(target);
    },
  });
</script>

{#snippet mark(checked: boolean)}
  {#if checked}
    <SquareCheck size={13} class="shrink-0 text-accent" aria-hidden="true" />
  {:else}
    <Square size={13} class="shrink-0 text-textMuted" aria-hidden="true" />
  {/if}
{/snippet}

<div class="flex items-center {folded ? 'gap-1' : 'gap-1.5'}" data-history-filter-menu>
  <button
    type="button"
    bind:this={dateBtn}
    class="gp-btn {folded ? 'px-1.5!' : ''}"
    data-size="sm"
    data-active={dateActive || openMenu === "date"}
    data-history-filter-trigger="date"
    aria-label="Date"
    aria-expanded={openMenu === "date"}
    aria-haspopup="true"
    onclick={() => toggleMenu("date")}
    title="Filter commits by date or date range (date:, since:, until:)"
  >
    <Calendar size={12} aria-hidden="true" />
    {#if !folded}<span>Date</span>{/if}
  </button>

  <button
    type="button"
    bind:this={topologyBtn}
    class="gp-btn {folded ? 'px-1.5!' : ''}"
    data-size="sm"
    data-active={topologyActive || openMenu === "topology"}
    data-history-filter-trigger="topology"
    aria-label="Topology"
    aria-expanded={openMenu === "topology"}
    aria-haspopup="true"
    onclick={() => toggleMenu("topology")}
    title="Filter commits by merge topology (first-parent:true, merges:no, merges:only)"
  >
    <GitMerge size={12} aria-hidden="true" />
    {#if !folded}<span>Topology</span>{/if}
  </button>

  <button
    type="button"
    bind:this={moreBtn}
    class="gp-btn {folded ? 'px-1.5!' : ''}"
    data-size="sm"
    data-active={moreActive || openMenu === "more"}
    data-history-filter-trigger="more"
    aria-label="More"
    aria-expanded={openMenu === "more"}
    aria-haspopup="true"
    onclick={() => toggleMenu("more")}
    title="Filter commits by body, pickaxe (-S), diff regex (-G), or signature (signed:)"
  >
    <SlidersHorizontal size={12} aria-hidden="true" />
    {#if !folded}<span>More</span>{/if}
  </button>
</div>

{#if openMenu === "date"}
  <div
    use:portal={"body"}
    use:popover={dismissal}
    out:popoverExit
    data-history-filter-menu
    data-testid="history-filter-date-popover"
    class="fixed gp-menu gp-pop p-2.5 w-64 flex flex-col gap-2"
    style="z-index: {LAYERS.MENU}"
    role="group"
    aria-label="Date filter"
  >
    <div class="flex items-center justify-between gap-2">
      <span class="gp-label">Date range</span>
      {#if dateActive}
        <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={clearDate}>
          Clear
        </button>
      {/if}
    </div>
    <div class="flex flex-wrap gap-1">
      <button type="button" class="gp-btn" data-size="sm" onclick={() => applyRelativeDays(0)}>Today</button>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => applyRelativeDays(7)}>7 days</button>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => applyRelativeDays(30)}>30 days</button>
    </div>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Since</span>
      <input
        type="date"
        value={parsed.since}
        oninput={(e) => setToken("since", e.currentTarget.value || null)}
        class="h-7 rounded-md border border-edgeStrong bg-background/90 px-2 text-xs text-textPrimary"
      />
    </label>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Until</span>
      <input
        type="date"
        value={parsed.until}
        oninput={(e) => setToken("until", e.currentTarget.value || null)}
        class="h-7 rounded-md border border-edgeStrong bg-background/90 px-2 text-xs text-textPrimary"
      />
    </label>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Exact day (local)</span>
      <input
        type="date"
        value={parsed.date}
        oninput={(e) => setToken("date", e.currentTarget.value || null)}
        class="h-7 rounded-md border border-edgeStrong bg-background/90 px-2 text-xs text-textPrimary"
      />
    </label>
  </div>
{:else if openMenu === "topology"}
  <div
    use:portal={"body"}
    use:popover={dismissal}
    out:popoverExit
    data-history-filter-menu
    data-testid="history-filter-topology-popover"
    class="fixed gp-menu gp-pop p-2 w-56 flex flex-col gap-0.5"
    style="z-index: {LAYERS.MENU}"
    role="group"
    aria-label="Topology filter"
  >
    <button
      type="button"
      class="flex items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-textPrimary hover:bg-surfaceHover"
      role="switch"
      aria-checked={parsed.firstParent}
      onclick={() => setToken("first-parent", parsed.firstParent ? null : "true")}
    >
      {@render mark(parsed.firstParent)}
      <span class="flex-1">First-parent only</span>
    </button>

    <p class="gp-label px-2 pt-2 pb-1" id="history-merges-label">Merges</p>
    <div role="radiogroup" aria-labelledby="history-merges-label" class="flex flex-col gap-0.5">
      <button
        type="button"
        class="flex items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-textPrimary hover:bg-surfaceHover"
        role="radio"
        aria-checked={parsed.merges === null}
        onclick={() => setMerges(null)}
      >
        {@render mark(parsed.merges === null)}
        <span class="flex-1">All commits</span>
      </button>
      <button
        type="button"
        class="flex items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-textPrimary hover:bg-surfaceHover"
        role="radio"
        aria-checked={parsed.merges === "no"}
        onclick={() => setMerges("no")}
      >
        {@render mark(parsed.merges === "no")}
        <span class="flex-1">No merges</span>
      </button>
      <button
        type="button"
        class="flex items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-textPrimary hover:bg-surfaceHover"
        role="radio"
        aria-checked={parsed.merges === "only"}
        onclick={() => setMerges("only")}
      >
        {@render mark(parsed.merges === "only")}
        <span class="flex-1">Merges only</span>
      </button>
    </div>
  </div>
{:else if openMenu === "more"}
  <div
    use:portal={"body"}
    use:popover={dismissal}
    out:popoverExit
    data-history-filter-menu
    data-testid="history-filter-more-popover"
    class="fixed gp-menu gp-pop p-2.5 w-72 flex flex-col gap-2"
    style="z-index: {LAYERS.MENU}"
    role="group"
    aria-label="Advanced commit filters"
  >
    <div class="flex items-center justify-between gap-2">
      <span class="gp-label">Git log predicates</span>
      {#if moreActive}
        <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={clearMore}>
          Clear
        </button>
      {/if}
    </div>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Commit body / grep</span>
      <input
        type="text"
        value={parsed.body || parsed.grep}
        placeholder="Issue key or body text…"
        oninput={(e) => {
          const val = e.currentTarget.value.trim();
          let next = upsertFilterToken($filterStore.searchQuery, "grep", null);
          next = upsertFilterToken(next, "body", val || null);
          filterStore.setSearch(next);
        }}
        class="h-7 rounded-md border border-edgeStrong bg-background/90 px-2 text-xs text-textPrimary"
      />
    </label>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Pickaxe (-S)</span>
      <input
        type="text"
        value={parsed.pickaxe}
        placeholder="Symbol added or removed…"
        oninput={(e) => setToken("pickaxe", e.currentTarget.value.trim() || null)}
        class="h-7 rounded-md border border-edgeStrong bg-background/90 px-2 font-mono text-xs text-textPrimary"
      />
    </label>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Diff regex (-G)</span>
      <input
        type="text"
        value={parsed.diffRegex}
        placeholder="Regex matching diff lines…"
        oninput={(e) => setToken("diff-regex", e.currentTarget.value.trim() || null)}
        class="h-7 rounded-md border border-edgeStrong bg-background/90 px-2 font-mono text-xs text-textPrimary"
      />
    </label>
    <div class="flex flex-col gap-1">
      <span class="text-micro text-textMuted" id="history-signed-label">Signature</span>
      <div role="radiogroup" aria-labelledby="history-signed-label" class="flex flex-wrap gap-1">
        {#each [
          { value: null, label: "Any" },
          { value: "good", label: "Good" },
          { value: "bad", label: "Bad" },
          { value: "unsigned", label: "Unsigned" },
        ] as opt (opt.label)}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-active={parsed.signed === opt.value}
            role="radio"
            aria-checked={parsed.signed === opt.value}
            onclick={() => setSigned(opt.value as SignedFilter | null)}
          >
            {opt.label}
          </button>
        {/each}
      </div>
    </div>
  </div>
{/if}
