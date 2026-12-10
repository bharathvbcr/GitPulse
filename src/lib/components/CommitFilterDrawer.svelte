<script lang="ts">
  import { AlertCircle, Plus, RotateCcw, X } from "@lucide/svelte";
  import {
    activeFacetChips,
    DATE_PRESET_DAYS,
    datePresetRange,
    filterStore,
    hasActiveCommitFilter,
    SEARCH_SCOPE_OPTIONS,
    SIGNATURE_OPTIONS,
    TOPOLOGY_OPTIONS,
    validateCommitGraphFilter,
    type CommitSignatureFilter,
    type FacetChip,
  } from "../stores/filterStore";
  import { graphStore } from "../stores/graphStore";
  import SettingSegment from "./SettingSegment.svelte";

  let {
    open = $bindable(false),
  }: {
    open?: boolean;
  } = $props();

  let authorDraft = $state("");
  let pathDraft = $state("");

  const clientValidation = $derived(validateCommitGraphFilter($filterStore));
  const mergedErrors = $derived({
    ...$graphStore.filterErrors,
    ...clientValidation.fields,
  });
  const textError = $derived(mergedErrors.text ?? null);
  const dateError = $derived(
    mergedErrors.dateRange ?? mergedErrors.dateFrom ?? mergedErrors.dateTo ?? null,
  );
  const firstError = $derived(textError ?? dateError);

  const chips = $derived(activeFacetChips($filterStore));
  const hasAnyFilter = $derived(hasActiveCommitFilter($filterStore));

  function isPresetActive(days: number): boolean {
    if (!$filterStore.dateFrom || !$filterStore.dateTo) return false;
    const preset = datePresetRange(days);
    return (
      $filterStore.dateFrom === preset.dateFrom &&
      $filterStore.dateTo === preset.dateTo
    );
  }

  function commitAuthor() {
    const trimmed = authorDraft.trim();
    if (!trimmed) return;
    filterStore.addAuthor(trimmed);
    authorDraft = "";
  }

  function commitPath() {
    const trimmed = pathDraft.trim();
    if (!trimmed) return;
    filterStore.addPath(trimmed);
    pathDraft = "";
  }

  function handleAuthorKeydown(event: KeyboardEvent) {
    if (event.key === "Enter") {
      event.preventDefault();
      commitAuthor();
    }
  }

  function handlePathKeydown(event: KeyboardEvent) {
    if (event.key === "Enter") {
      event.preventDefault();
      commitPath();
    }
  }

  function handleSignatureChange(event: Event) {
    const target = event.currentTarget as HTMLSelectElement;
    filterStore.setSignature(target.value as CommitSignatureFilter);
  }

  function removeChip(chip: FacetChip) {
    filterStore.removeFacetChip(chip);
  }
</script>

{#if open}
  <section
    id="commit-filter-drawer"
    aria-label="Commit history filters"
    data-filter-drawer
    class="shrink-0 mx-3 mb-2 rounded-lg border border-edgeSoft bg-surface px-3 py-2.5 flex flex-col gap-2.5 text-xs"
  >
    <!-- Row 1: Date range + presets & Topology -->
    <div class="flex flex-wrap items-start justify-between gap-x-4 gap-y-2">
      <div class="flex flex-col gap-1 min-w-0">
        <div class="flex flex-wrap items-center gap-2">
          <span class="text-meta font-medium text-textMuted">Date range</span>
          <label class="flex items-center gap-1.5 text-meta text-textMuted">
            <span>From</span>
            <input
              type="date"
              aria-label="Start date"
              aria-invalid={Boolean(mergedErrors.dateFrom || mergedErrors.dateRange)}
              value={$filterStore.dateFrom ?? ""}
              oninput={(e) =>
                filterStore.setDateFrom((e.currentTarget as HTMLInputElement).value || null)}
              class="gp-field h-7 px-2 text-xs {mergedErrors.dateFrom || mergedErrors.dateRange ? 'border-danger/65' : ''}"
            />
          </label>
          <label class="flex items-center gap-1.5 text-meta text-textMuted">
            <span>To</span>
            <input
              type="date"
              aria-label="End date"
              aria-invalid={Boolean(mergedErrors.dateTo || mergedErrors.dateRange)}
              value={$filterStore.dateTo ?? ""}
              oninput={(e) =>
                filterStore.setDateTo((e.currentTarget as HTMLInputElement).value || null)}
              class="gp-field h-7 px-2 text-xs {mergedErrors.dateTo || mergedErrors.dateRange ? 'border-danger/65' : ''}"
            />
          </label>
          <div class="flex items-center gap-1" role="group" aria-label="Quick date presets">
            {#each DATE_PRESET_DAYS as days (days)}
              {@const active = isPresetActive(days)}
              <button
                type="button"
                onclick={() => filterStore.applyDatePresetDays(days)}
                aria-pressed={active}
                data-active={active ? "true" : "false"}
                class="gp-btn h-6 px-2 text-micro {active ? 'border-accent/65 text-accent bg-accent/10' : ''}"
                data-size="sm"
              >
                {days}d
              </button>
            {/each}
          </div>
        </div>
        {#if dateError}
          <p role="alert" class="flex items-center gap-1 text-micro text-danger">
            <AlertCircle size={12} class="shrink-0" />
            <span>{dateError}</span>
          </p>
        {/if}
      </div>

      <div class="flex items-center gap-2">
        <span class="text-meta font-medium text-textMuted">Topology</span>
        <SettingSegment
          ariaLabel="Commit topology"
          size="sm"
          options={TOPOLOGY_OPTIONS}
          value={$filterStore.topology}
          onselect={(next) => filterStore.setTopology(next)}
        />
      </div>
    </div>

    <!-- Row 2: Search scope, pattern + regex/case toggles, signature -->
    <div class="flex flex-wrap items-start justify-between gap-x-4 gap-y-2">
      <div class="flex flex-col gap-1 flex-1 min-w-[280px]">
        <div class="flex flex-wrap items-center gap-2">
          <span class="text-meta font-medium text-textMuted">Search</span>
          <SettingSegment
            ariaLabel="Search scope"
            size="sm"
            options={SEARCH_SCOPE_OPTIONS}
            value={$filterStore.searchScope}
            onselect={(next) => filterStore.setSearchScope(next)}
          />
          <input
            type="text"
            aria-label="Search pattern"
            aria-invalid={Boolean(textError)}
            placeholder={$filterStore.searchScope === "pickaxeRegex"
              ? "Diff regex pattern (-G)…"
              : $filterStore.searchScope === "pickaxeLiteral"
                ? "Added/removed string (-S)…"
                : "Pattern…"}
            value={$filterStore.text}
            oninput={(e) =>
              filterStore.setText((e.currentTarget as HTMLInputElement).value)}
            class="gp-field h-7 px-2 text-xs flex-1 min-w-[140px] {textError ? 'border-danger/65' : ''}"
          />
          <button
            type="button"
            onclick={() => filterStore.setRegex(!$filterStore.regex)}
            aria-pressed={$filterStore.regex}
            data-active={$filterStore.regex ? "true" : "false"}
            title="Use extended regular expression"
            class="gp-btn h-7 px-2 font-mono text-micro {$filterStore.regex ? 'border-accent/65 text-accent bg-accent/10' : ''}"
            data-size="sm"
          >
            .*
          </button>
          <button
            type="button"
            onclick={() => filterStore.setCaseSensitive(!$filterStore.caseSensitive)}
            aria-pressed={$filterStore.caseSensitive}
            data-active={$filterStore.caseSensitive ? "true" : "false"}
            title="Match case"
            class="gp-btn h-7 px-2 font-mono text-micro {$filterStore.caseSensitive ? 'border-accent/65 text-accent bg-accent/10' : ''}"
            data-size="sm"
          >
            Aa
          </button>
        </div>
        {#if textError}
          <p role="alert" class="flex items-center gap-1 text-micro text-danger">
            <AlertCircle size={12} class="shrink-0" />
            <span>{textError}</span>
          </p>
        {/if}
      </div>

      <label class="flex items-center gap-2 text-meta text-textMuted">
        <span class="font-medium">Signature</span>
        <select
          aria-label="Signature status"
          value={$filterStore.signature}
          onchange={handleSignatureChange}
          class="gp-select h-7 pl-2.5 pr-7 text-xs"
        >
          {#each SIGNATURE_OPTIONS as opt (opt.value)}
            <option value={opt.value}>{opt.label}</option>
          {/each}
        </select>
      </label>
    </div>

    <!-- Row 3: Authors & Paths chip inputs -->
    <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
      <div class="flex flex-col gap-1.5 min-w-0">
        <div class="flex items-center gap-1.5">
          <span class="text-meta font-medium text-textMuted shrink-0">Authors</span>
          <input
            type="text"
            aria-label="Add author filter"
            placeholder="Name or email (spaces supported)…"
            bind:value={authorDraft}
            onkeydown={handleAuthorKeydown}
            class="gp-field h-7 px-2 text-xs flex-1 min-w-0"
          />
          <button
            type="button"
            onclick={commitAuthor}
            disabled={!authorDraft.trim()}
            class="gp-btn h-7 px-2 shrink-0"
            data-size="sm"
            aria-label="Add author"
          >
            <Plus size={12} />
            <span>Add</span>
          </button>
        </div>
        {#if $filterStore.authors.length > 0}
          <div class="flex flex-wrap gap-1">
            {#each $filterStore.authors as author (author)}
              <span class="inline-flex items-center gap-1 rounded-full border border-edgeSoft bg-surfaceHover px-2 py-0.5 text-micro text-textPrimary">
                <span class="truncate max-w-[200px]">{author}</span>
                <button
                  type="button"
                  onclick={() => filterStore.removeAuthor(author)}
                  aria-label="Remove author {author}"
                  class="text-textMuted hover:text-textPrimary cursor-pointer"
                >
                  <X size={11} />
                </button>
              </span>
            {/each}
          </div>
        {/if}
      </div>

      <div class="flex flex-col gap-1.5 min-w-0">
        <div class="flex items-center gap-1.5">
          <span class="text-meta font-medium text-textMuted shrink-0">Paths</span>
          <input
            type="text"
            aria-label="Add path filter"
            placeholder="File or directory path (spaces supported)…"
            bind:value={pathDraft}
            onkeydown={handlePathKeydown}
            class="gp-field h-7 px-2 text-xs flex-1 min-w-0"
          />
          <button
            type="button"
            onclick={commitPath}
            disabled={!pathDraft.trim()}
            class="gp-btn h-7 px-2 shrink-0"
            data-size="sm"
            aria-label="Add path"
          >
            <Plus size={12} />
            <span>Add</span>
          </button>
        </div>
        {#if $filterStore.paths.length > 0}
          <div class="flex flex-wrap gap-1">
            {#each $filterStore.paths as pathItem (pathItem)}
              <span class="inline-flex items-center gap-1 rounded-full border border-edgeSoft bg-surfaceHover px-2 py-0.5 text-micro font-mono text-textPrimary">
                <span class="truncate max-w-[220px]">{pathItem}</span>
                <button
                  type="button"
                  onclick={() => filterStore.removePath(pathItem)}
                  aria-label="Remove path {pathItem}"
                  class="text-textMuted hover:text-textPrimary cursor-pointer"
                >
                  <X size={11} />
                </button>
              </span>
            {/each}
          </div>
        {/if}
      </div>
    </div>

    {#if hasAnyFilter}
      <div class="flex items-center justify-end pt-1">
        <button
          type="button"
          onclick={() => filterStore.clear()}
          class="gp-btn h-6 px-2 text-micro"
          data-size="sm"
        >
          <RotateCcw size={11} />
          <span>Reset all</span>
        </button>
      </div>
    {/if}
  </section>
{/if}

{#if !open && (chips.length > 0 || firstError)}
  <div
    data-active-filter-chips
    class="shrink-0 mx-3 mb-1.5 flex flex-wrap items-center gap-1.5 text-micro"
  >
    {#each chips as chip (chip.id)}
      <span class="inline-flex items-center gap-1 rounded-full border border-edgeSoft bg-surface px-2 py-0.5 text-textPrimary">
        <span class="truncate max-w-[240px]">{chip.label}</span>
        <button
          type="button"
          onclick={() => removeChip(chip)}
          aria-label="Remove {chip.label}"
          class="text-textMuted hover:text-textPrimary cursor-pointer"
        >
          <X size={11} />
        </button>
      </span>
    {/each}
    {#if firstError}
      <span role="alert" class="inline-flex items-center gap-1 rounded-full border border-danger/65 bg-surface px-2 py-0.5 text-danger">
        <AlertCircle size={11} class="shrink-0" />
        <span>{firstError}</span>
      </span>
    {/if}
    {#if hasAnyFilter}
      <button
        type="button"
        onclick={() => filterStore.clear()}
        class="gp-btn h-6 px-2 text-micro ml-auto"
        data-size="sm"
      >
        <RotateCcw size={11} />
        <span>Reset all</span>
      </button>
    {/if}
  </div>
{/if}
