<script module lang="ts">
  import { createRepoPanelCache } from "../panels/repoPanelCache";
  import type { ContentSearchReport as RememberedReport } from "../search/types";

  /**
   * The last search per repository, kept past the panel's unmount: Explorer
   * remounts when Code switches to Map and back, and returning would
   * otherwise find the box empty. Only the query, its options and the answer
   * are kept — never the cancel token, and nothing re-runs on return.
   */
  interface SearchMemo {
    pattern: string;
    fixedStrings: boolean;
    ignoreCase: boolean;
    wordRegexp: boolean;
    includeGlobs: string;
    excludeGlobs: string;
    filtersOpen: boolean;
    maxMatches: number;
    revision: string;
    replaceOpen: boolean;
    replacement: string;
    report: RememberedReport | null;
    executedPattern: string;
    executedFixedStrings: boolean;
    executedIgnoreCase: boolean;
    executedWordRegexp: boolean;
  }
  const searchMemo = createRepoPanelCache<SearchMemo>();
</script>

<script lang="ts">
  import Checkbox from "./Checkbox.svelte";
  /**
   * Repository-wide content search, in Explorer's side column (Code →
   * Explorer → Search). A hit opens in the editor beside these results.
   *
   * One request at a time: a new search cancels the one in flight through
   * the shared query-cancel registry, and Cancel does the same. Whatever
   * comes back states what it covers — a capped, cut, timed-out or cancelled
   * answer says "partial" and why, never just a count.
   */
  import { ChevronDown, ChevronRight, Replace, ScanSearch, Search, SlidersHorizontal, X } from "@lucide/svelte";
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { invoke } from "../ipc/invoke";
  import { openInvestigation } from "../investigation/openInvestigation";
  import { formatError } from "../ui/formatError";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { cancelCodeintelQuery, newCodeintelCancelToken } from "../codeintel/client";
  import {
    buildReplaceTargets,
    DEFAULT_MAX_MATCHES,
    describeSearchReport,
    groupByFile,
    matchSelectionKey,
    MAX_MATCHES_CEILING,
    parseGlobList,
  } from "../search/contentSearch";
  import { requestReveal } from "../files/revealRequests";
  import { setEditorLens } from "../files/explorerLens";
  import {
    buildMatcher,
    matchesInLine,
    sliceTokensWithMatches,
    type LineMatch,
  } from "../text/lineSearch";
  import type {
    ContentMatch,
    ContentReplaceOptions,
    ContentReplaceReport,
    ContentSearchOptions,
    ContentSearchReport,
  } from "../search/types";
  import EmptyState from "./EmptyState.svelte";
  import ListRowButton from "./ListRowButton.svelte";

  let {
    repoPath = null,
    /**
     * How the host opens a file. Explorer passes its tree's own handler, so a
     * hit previews like a click in the tree and brings the editor forward on
     * a compact layout — even for the file already selected, which setting
     * the store's selection again would not announce. Without one, the
     * selection is set directly.
     */
    onOpen,
    onSelectMatch,
    pattern = $bindable(""),
  }: {
    repoPath?: string | null;
    onOpen?: (path: string) => void;
    onSelectMatch?: (path: string, line: number | null, column: number | null) => void;
    /**
     * The query. The field it is typed in belongs to the host — Explorer's one
     * search field in Contents mode — so this panel holds only its options,
     * the Search button and the results.
     */
    pattern?: string;
  } = $props();

  const effectiveRepoPath = $derived(repoPath ?? $currentRepoPath);

  let fixedStrings = $state(true);
  let ignoreCase = $state(true);
  let wordRegexp = $state(false);
  let includeGlobs = $state("");
  let excludeGlobs = $state("");
  let filtersOpen = $state(false);
  let maxMatches = $state(DEFAULT_MAX_MATCHES);
  let revision = $state("");
  let replaceOpen = $state(false);
  let replacement = $state("");
  let excludedLines = $state<Set<string>>(new Set());
  let replacePreview = $state.raw<ContentReplaceReport | null>(null);
  let replaceResult = $state.raw<ContentReplaceReport | null>(null);
  let replaceError = $state<string | null>(null);
  let replacing = $state(false);
  let previewingReplace = $state(false);
  // Replaced wholesale by each answer, never edited in place.
  let report = $state.raw<ContentSearchReport | null>(null);
  let executedPattern = $state("");
  let executedFixedStrings = $state(true);
  let executedIgnoreCase = $state(true);
  let executedWordRegexp = $state(false);
  let error = $state<string | null>(null);
  let running = $state(false);
  let inflight: AsyncGuard | null = null;
  let token: string | null = null;

  const groups = $derived(report ? groupByFile(report.matches) : []);
  const hasPathFilters = $derived(
    includeGlobs.trim().length > 0 || excludeGlobs.trim().length > 0,
  );
  const revisionActive = $derived(
    revision.trim().length > 0 || Boolean(report?.revision),
  );
  const canLoadMore = $derived(
    Boolean(
      report &&
        report.truncated &&
        report.truncated_reason === "match_limit" &&
        maxMatches < MAX_MATCHES_CEILING &&
        !running,
    ),
  );
  const selectedTargets = $derived(
    report && !report.revision
      ? buildReplaceTargets(report.matches, excludedLines)
      : [],
  );
  const selectedLineCount = $derived(
    selectedTargets.reduce((sum, item) => sum + (item.lines?.length ?? 0), 0),
  );
  const resultMatcher = $derived(
    executedPattern
      ? buildMatcher(executedPattern, {
          regex: !executedFixedStrings,
          caseSensitive: !executedIgnoreCase,
          wholeWord: executedWordRegexp,
        })
      : null,
  );

  function isMatchChecked(path: string, line: number): boolean {
    return !excludedLines.has(matchSelectionKey(path, line));
  }

  function isGroupChecked(group: { path: string; matches: ContentMatch[] }): boolean {
    return group.matches.some((m) => isMatchChecked(group.path, m.line));
  }

  function toggleMatchSelection(path: string, line: number, checked: boolean) {
    const next = new Set(excludedLines);
    const key = matchSelectionKey(path, line);
    if (checked) next.delete(key);
    else next.add(key);
    excludedLines = next;
    replacePreview = null;
  }

  function toggleGroupSelection(group: { path: string; matches: ContentMatch[] }, checked: boolean) {
    const next = new Set(excludedLines);
    for (const m of group.matches) {
      const key = matchSelectionKey(group.path, m.line);
      if (checked) next.delete(key);
      else next.add(key);
    }
    excludedLines = next;
    replacePreview = null;
  }

  function highlightResultLine(text: string): { text: string; match: "none" | "match" | "active" }[] | null {
    const matcher = resultMatcher;
    if (!matcher || !text) return null;
    const found: LineMatch[] = [];
    matchesInLine(text, matcher, 0, found, 32);
    if (found.length === 0) return null;
    return sliceTokensWithMatches(
      text,
      [{ text }],
      found.map((m) => ({ start: m.colStart, end: m.colStart + m.length, active: false })),
      (t) => ({ text: t }),
    );
  }

  function stop() {
    inflight?.cancel();
    if (token) void cancelCodeintelQuery(token).catch(() => false);
    token = null;
  }

  /** Runs the search for the current pattern; the host's field calls it on Enter. */
  export async function run(nextMaxMatches: number = DEFAULT_MAX_MATCHES) {
    const repo = effectiveRepoPath;
    if (!repo || !pattern) return;
    stop();
    const clampedLimit = Math.max(1, Math.min(MAX_MATCHES_CEILING, nextMaxMatches));
    maxMatches = clampedLimit;
    const guard = createAsyncGuard();
    inflight = guard;
    const mine = newCodeintelCancelToken();
    token = mine;
    running = true;
    error = null;
    replaceError = null;
    replacePreview = null;
    const submittedPattern = pattern;
    const submittedFixed = fixedStrings;
    const submittedIgnoreCase = ignoreCase;
    const submittedWordRegexp = wordRegexp;
    const parsedInclude = parseGlobList(includeGlobs);
    const parsedExclude = parseGlobList(excludeGlobs);
    const options: ContentSearchOptions = {
      fixed_strings: submittedFixed,
      ignore_case: submittedIgnoreCase,
      word_regexp: submittedWordRegexp,
      include_globs: parsedInclude,
      exclude_globs: parsedExclude,
      revision: revision.trim() || null,
      max_matches: clampedLimit,
    };
    try {
      const next = await invoke<ContentSearchReport>("cmd_search_content", {
        repoPath: repo,
        pattern: submittedPattern,
        options,
        cancelToken: mine,
      });
      if (guard.isLive()) {
        report = next;
        executedPattern = submittedPattern;
        executedFixedStrings = submittedFixed;
        executedIgnoreCase = submittedIgnoreCase;
        executedWordRegexp = submittedWordRegexp;
        excludedLines = new Set();
        if (next.revision) {
          replaceOpen = false;
        }
      }
    } catch (err) {
      if (guard.isLive()) {
        error = formatError(err);
        report = null;
      }
    } finally {
      if (token === mine) {
        token = null;
        running = false;
      }
    }
  }

  async function loadMore() {
    if (!canLoadMore) return;
    await run(MAX_MATCHES_CEILING);
  }

  async function previewStagedReplace() {
    const repo = effectiveRepoPath;
    if (!repo || !executedPattern || revisionActive || selectedTargets.length === 0 || previewingReplace || replacing) {
      return;
    }
    previewingReplace = true;
    replaceError = null;
    const options: ContentReplaceOptions = {
      fixed_strings: executedFixedStrings,
      ignore_case: executedIgnoreCase,
      word_regexp: executedWordRegexp,
      dry_run: true,
    };
    try {
      replacePreview = await invoke<ContentReplaceReport>("cmd_replace_content", {
        repoPath: repo,
        pattern: executedPattern,
        replacement,
        options,
        targets: selectedTargets,
      });
    } catch (err) {
      replaceError = formatError(err);
      replacePreview = null;
    } finally {
      previewingReplace = false;
    }
  }

  async function applyStagedReplace() {
    const repo = effectiveRepoPath;
    if (!repo || !executedPattern || revisionActive || selectedTargets.length === 0 || replacing) {
      return;
    }
    replacing = true;
    replaceError = null;
    replaceResult = null;
    const options: ContentReplaceOptions = {
      fixed_strings: executedFixedStrings,
      ignore_case: executedIgnoreCase,
      word_regexp: executedWordRegexp,
      dry_run: false,
    };
    try {
      const result = await invoke<ContentReplaceReport>("cmd_replace_content", {
        repoPath: repo,
        pattern: executedPattern,
        replacement,
        options,
        targets: selectedTargets,
      });
      replaceResult = result;
      replacePreview = null;
      await run(maxMatches);
      if (result.files_modified > 0) {
        void repoStore.refresh();
      }
    } catch (err) {
      replaceError = formatError(err);
    } finally {
      replacing = false;
    }
  }

  /**
   * Cancel keeps the request live so its partial answer — marked cancelled
   * by the backend — still lands; only a newer search discards it.
   */
  function cancel() {
    if (token) void cancelCodeintelQuery(token).catch(() => false);
  }

  /**
   * Opens a file, and a match's own line when one is named. The request is
   * recorded before the selection so it is already waiting when the viewer
   * mounts (the order the terminal's file links use). A search run at a
   * revision opens the working-tree file, whose lines need not match that
   * revision's, so it never carries a line. A line is only reachable in the
   * editor, so a hit that names one also turns Blame off.
   */
  function open(path: string, match: ContentMatch | null = null) {
    if (onSelectMatch) {
      const hasLine = Boolean(match && !report?.revision);
      onSelectMatch(path, hasLine ? (match?.line ?? null) : null, hasLine ? (match?.column ?? null) : null);
      return;
    }
    if (match && !report?.revision && requestReveal(match.path, match.line, match.column)) {
      setEditorLens("edit");
    }
    if (onOpen) onOpen(path);
    else repoStore.selectFilePath(path);
    repoStore.setActiveTab("code", "explorer");
  }

  // A different repository is a different subject: it shows what was last
  // searched there, or nothing.
  $effect(() => {
    const repo = effectiveRepoPath;
    untrack(() => {
      stop();
      running = false;
      error = null;
      const memo = repo ? searchMemo.get(repo) : undefined;
      pattern = memo?.pattern ?? "";
      fixedStrings = memo?.fixedStrings ?? true;
      ignoreCase = memo?.ignoreCase ?? true;
      wordRegexp = memo?.wordRegexp ?? false;
      includeGlobs = memo?.includeGlobs ?? "";
      excludeGlobs = memo?.excludeGlobs ?? "";
      filtersOpen = memo?.filtersOpen ?? false;
      maxMatches = memo?.maxMatches ?? DEFAULT_MAX_MATCHES;
      revision = memo?.revision ?? "";
      replaceOpen = memo?.replaceOpen ?? false;
      replacement = memo?.replacement ?? "";
      excludedLines = new Set();
      replacePreview = null;
      replaceResult = null;
      replaceError = null;
      report = memo?.report ?? null;
      executedPattern = memo?.executedPattern ?? "";
      executedFixedStrings = memo?.executedFixedStrings ?? true;
      executedIgnoreCase = memo?.executedIgnoreCase ?? true;
      executedWordRegexp = memo?.executedWordRegexp ?? false;
    });
  });

  $effect(() => {
    const repo = effectiveRepoPath;
    const memo: SearchMemo = {
      pattern,
      fixedStrings,
      ignoreCase,
      wordRegexp,
      includeGlobs,
      excludeGlobs,
      filtersOpen,
      maxMatches,
      revision,
      replaceOpen,
      replacement,
      report,
      executedPattern,
      executedFixedStrings,
      executedIgnoreCase,
      executedWordRegexp,
    };
    if (repo) untrack(() => searchMemo.set(repo, memo));
  });

  $effect(() => {
    // Runs when a revision becomes active. The toggle is disabled and the
    // replace row hidden while one is, so `replaceOpen` is only a guard here.
    if (revisionActive && untrack(() => replaceOpen)) {
      replaceOpen = false;
    }
  });

  $effect(() => () => stop());
</script>

<!-- Laid out for Explorer's rail (about 288px, resizable): the revision and
     Search button share a row, and the options wrap under it rather than
     squeezing the box. The query itself is typed in Explorer's field above. -->
<div class="flex-1 flex flex-col min-h-0 min-w-0 text-xs" data-content-search>
  <form
    class="px-2 pt-2 pb-1.5 gp-section-edge flex flex-col gap-1.5 shrink-0"
    onsubmit={(event) => { event.preventDefault(); void run(); }}
  >
    <div class="flex items-center gap-1.5 min-w-0">
      <input class="gp-field flex-1 min-w-0 font-mono" placeholder="Revision (optional)" aria-label="Revision to search" bind:value={revision} />
      {#if running}
        <button type="button" class="gp-btn shrink-0 px-2.5! text-meta! flex items-center gap-1" data-size="sm" onclick={cancel}><X size={12} /> Cancel</button>
      {:else}
        <button type="submit" class="gp-btn shrink-0 px-2.5! text-meta!" data-size="sm" disabled={!pattern}>Search</button>
      {/if}
    </div>
    <div class="flex flex-wrap items-center gap-x-2.5 gap-y-1 px-0.5 min-w-0">
      <label class="flex items-center gap-1 text-meta text-textMuted"><Checkbox ariaLabel="Regex" checked={!fixedStrings} onchange={(next) => (fixedStrings = !next)} /> regex</label>
      <label class="flex items-center gap-1 text-meta text-textMuted"><Checkbox ariaLabel="Match case" checked={!ignoreCase} onchange={(next) => (ignoreCase = !next)} /> match case</label>
      <label class="flex items-center gap-1 text-meta text-textMuted"><Checkbox ariaLabel="Whole word" checked={wordRegexp} onchange={(next) => (wordRegexp = next)} /> whole word</label>
      <button
        type="button"
        data-content-search-investigate
        class="ml-auto flex items-center gap-1 text-micro text-accent hover:underline"
        title="Search commit history with git log pickaxe (-S / -G) in the Investigation workbench"
        onclick={() =>
          openInvestigation(
            {
              mode: fixedStrings ? "pickaxe_s" : "pickaxe_g",
              query: pattern,
              revision: revision.trim() || null,
              ignoreCase,
              inspectorTab: "diff",
              autoRun: Boolean(pattern.trim()),
            },
            effectiveRepoPath,
          )}
      >
        <ScanSearch size={11} /> Investigate
      </button>
    </div>
    <div class="flex items-center justify-between gap-1 min-w-0">
      <button
        type="button"
        class="gp-btn px-2! py-0.5! text-meta! flex items-center gap-1 min-w-0 {filtersOpen || hasPathFilters ? 'text-accent border-accent/35' : 'text-textMuted'}"
        data-size="sm"
        aria-expanded={filtersOpen}
        onclick={() => (filtersOpen = !filtersOpen)}
        data-search-filters-toggle
      >
        {#if filtersOpen}<ChevronDown size={11} />{:else}<ChevronRight size={11} />{/if}
        <SlidersHorizontal size={11} />
        <span class="truncate">Files{hasPathFilters ? " •" : ""}</span>
      </button>
      <button
        type="button"
        class="gp-btn px-2! py-0.5! text-meta! flex items-center gap-1 shrink-0 {replaceOpen ? 'text-accent border-accent/35' : 'text-textMuted'}"
        data-size="sm"
        aria-pressed={replaceOpen}
        disabled={revisionActive}
        title={revisionActive ? "Replace is disabled when searching a historical revision" : "Toggle repository-wide replace"}
        onclick={() => {
          replaceOpen = !replaceOpen;
          replacePreview = null;
          replaceError = null;
        }}
        data-search-replace-toggle
      >
        <Replace size={11} />
        <span>Replace</span>
      </button>
    </div>
    {#if filtersOpen}
      <div class="flex flex-col gap-1.5 min-w-0 pt-0.5" data-search-path-filters>
        <input
          class="gp-field w-full min-w-0 font-mono text-meta!"
          placeholder="Files to include (e.g. src/**)"
          aria-label="Files to include"
          bind:value={includeGlobs}
          data-search-include-globs
        />
        <input
          class="gp-field w-full min-w-0 font-mono text-meta!"
          placeholder="Files to exclude (e.g. **/*.test.ts)"
          aria-label="Files to exclude"
          bind:value={excludeGlobs}
          data-search-exclude-globs
        />
      </div>
    {/if}
    {#if replaceOpen && !revisionActive}
      <div class="flex flex-col gap-1.5 min-w-0 pt-1" data-search-replace-panel>
        <input
          class="gp-field w-full min-w-0 font-mono text-meta!"
          placeholder="Replace with…"
          aria-label="Replacement text"
          bind:value={replacement}
          oninput={() => { replacePreview = null; }}
          data-search-replace-input
        />
        <div class="flex items-center gap-1.5 min-w-0">
          <button
            type="button"
            class="gp-btn px-2! text-meta! flex-1 min-w-0 truncate"
            data-size="sm"
            disabled={selectedTargets.length === 0 || previewingReplace || replacing || !executedPattern}
            onclick={() => void previewStagedReplace()}
            data-search-replace-preview
          >{previewingReplace ? "Counting…" : "Preview"}</button>
          <button
            type="button"
            class="gp-btn px-2! text-meta! flex-1 min-w-0 truncate border-accent/35 text-accent"
            data-size="sm"
            disabled={selectedTargets.length === 0 || replacing || !executedPattern}
            onclick={() => void applyStagedReplace()}
            data-search-replace-apply
          >{replacing ? "Replacing…" : `Replace (${selectedLineCount})`}</button>
        </div>
        {#if replacePreview}
          <p class="text-micro text-textMuted px-0.5" role="status" data-search-replace-preview-summary>
            Dry run: {replacePreview.replacements} replacement{replacePreview.replacements === 1 ? "" : "s"} across {replacePreview.files_matched} file{replacePreview.files_matched === 1 ? "" : "s"}{replacePreview.skipped.length > 0 ? ` (${replacePreview.skipped.length} skipped)` : ""}.
          </p>
        {/if}
        {#if replaceResult}
          <p class="text-micro text-textMuted px-0.5" role="status" data-search-replace-result>
            Replaced {replaceResult.replacements} match{replaceResult.replacements === 1 ? "" : "es"} in {replaceResult.files_modified} file{replaceResult.files_modified === 1 ? "" : "s"}{replaceResult.skipped.length > 0 ? ` (${replaceResult.skipped.length} skipped)` : ""}.
          </p>
        {/if}
        {#if (replacePreview?.skipped.length ?? 0) > 0 || (replaceResult?.skipped.length ?? 0) > 0}
          {@const skippedItems = replaceResult?.skipped ?? replacePreview?.skipped ?? []}
          <div class="text-micro text-warn px-0.5 flex flex-col gap-0.5" role="status" data-search-replace-skipped>
            {#each skippedItems.slice(0, 3) as item (item.path)}
              <span class="truncate" title="{item.path}: {item.reason}">{item.path}: {item.reason}</span>
            {/each}
            {#if skippedItems.length > 3}
              <span>+{skippedItems.length - 3} more skipped</span>
            {/if}
          </div>
        {/if}
        {#if replaceError}
          <p class="text-micro text-danger px-0.5" role="alert">{replaceError}</p>
        {/if}
      </div>
    {/if}
  </form>

  {#if report}
    <div
      data-search-summary
      role="status"
      class="px-2.5 py-1.5 text-meta shrink-0 flex items-center justify-between gap-2 min-w-0 {running ? 'opacity-60' : ''} {report.truncated ? 'bg-warn/10 text-warn' : 'text-textMuted'}"
    >
      <span class="min-w-0 flex-1">{describeSearchReport(report)}</span>
      {#if canLoadMore}
        <button
          type="button"
          class="gp-btn shrink-0 px-2! py-0.5! text-micro!"
          data-size="sm"
          onclick={() => void loadMore()}
          data-search-load-more
        >Load more</button>
      {/if}
    </div>
  {/if}

  <!-- While a newer search runs the previous answer stays up, dimmed and
       labelled, rather than reading as the current one. -->
  <div class="flex-1 min-h-0 overflow-auto px-1 py-1.5 {running && report ? 'opacity-60' : ''}" aria-busy={running}>
    {#if running && report}
      <p class="px-2 pb-1 text-meta text-textMuted" data-search-running>Searching… showing the previous results.</p>
    {/if}
    {#if report?.revision && report.matches.length > 0 && !error}
      <p class="px-2 pb-1 text-meta text-textMuted" data-search-revision-note>
        Searched at {report.revision.slice(0, 7)}. Opening a hit shows the working-tree file.
      </p>
    {/if}
    {#if error}
      <div class="p-3 text-danger" role="alert">{error}</div>
    {:else if running && !report}
      <div class="p-3 text-textMuted">Searching…</div>
    {:else if !report}
      <EmptyState icon={Search} title="Search this repository" hint="Searches tracked and untracked files (never ignored ones), or a revision's tree." />
    {:else if report.matches.length === 0}
      <EmptyState icon={Search} title={report.truncated ? "No matches before the search stopped" : "No matches"} hint={describeSearchReport(report)} />
    {:else}
      {#each groups as group (group.path)}
        <section class="mb-2 min-w-0">
          {#if replaceOpen && !revisionActive}
            <div class="flex items-center gap-1 px-1 min-w-0">
              <Checkbox
                ariaLabel={`Select all matches in ${group.path}`}
                checked={isGroupChecked(group)}
                onchange={(next) => toggleGroupSelection(group, next)}
              />
              <ListRowButton
                class="flex-1 min-w-0 gap-1! font-mono text-meta text-accent hover:underline"
                title="Open {group.path}"
                onclick={() => open(group.path)}
              >
                <span class="min-w-0 truncate">{group.path}</span>{" "}<span class="shrink-0 text-textMuted">({group.matches.length})</span>
              </ListRowButton>
            </div>
          {:else}
            <ListRowButton
              class="gap-1! font-mono text-meta text-accent hover:underline"
              title="Open {group.path}"
              onclick={() => open(group.path)}
            >
              <span class="min-w-0 truncate">{group.path}</span>{" "}<span class="shrink-0 text-textMuted">({group.matches.length})</span>
            </ListRowButton>
          {/if}
          {#each group.matches as match (`${match.line}:${match.column}`)}
            {@const lineSpans = highlightResultLine(match.text)}
            {@const checked = isMatchChecked(group.path, match.line)}
            <div class="flex items-center gap-1 min-w-0">
              {#if replaceOpen && !revisionActive}
                <Checkbox
                  ariaLabel={`Select match at ${group.path}:${match.line}`}
                  checked={checked}
                  onchange={(next) => toggleMatchSelection(group.path, match.line, next)}
                />
              {/if}
              <ListRowButton
                data-search-match
                class="flex-1 min-w-0 font-mono text-meta {replaceOpen && !checked ? 'opacity-45' : ''}"
                onclick={() => open(match.path, match)}
              >
                <span class="w-9 shrink-0 text-right text-faint tabular-nums">{match.line}</span>
                <span class="min-w-0 flex-1 whitespace-pre truncate text-textPrimary">{#if lineSpans}{#each lineSpans as span}<span class={span.match === 'match' ? 'rounded-sm bg-warn/30' : ''}>{span.text}</span>{/each}{:else}{match.text}{/if}{match.text_clipped ? " …" : ""}</span>
              </ListRowButton>
            </div>
          {/each}
        </section>
      {/each}
    {/if}
  </div>
</div>
