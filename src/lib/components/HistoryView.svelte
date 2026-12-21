<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { graphStore, type CoarsenMode } from "../stores/graphStore";
  import { activeSectionFor } from "../views/viewRegistry";
  import ViewContextBar from "./ViewContextBar.svelte";
  import ViewSectionPanel from "./ViewSectionPanel.svelte";

  /** Named once: the tab and its panel must agree on the id. */
  const view = "history" as const;
  import { filterStore } from "../stores/filterStore";
  import {
    getActivePickaxe,
    parseGraphFilterTokens,
    setPickaxeFilter,
    stripInertGrepFlags,
    toggleFilterFlag,
    type GraphFilterFlag,
    type PickaxeMode,
  } from "../filter/graphFilterTokens";
  import {
    providePageSearchScope,
    registerPageSearch,
    registerStandingFilter,
  } from "../search/pageSearch.svelte";
  import CommitTable from "./CommitTable.svelte";
  import GraphNotices from "./GraphNotices.svelte";
  import CommitDetails from "./CommitDetails.svelte";
  import CommitReconciler from "./CommitReconciler.svelte";
  import DiffViewer from "./DiffViewer.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import { suspectsQuery } from "../codeintel/suspectsQuery";
  // The lists Graph can draw above the commit details. "HEAD moves" is the
  // reflog and "Suspects" the regression ranking, each once its own section;
  // their titles keep those words findable.
  import { HISTORY_LISTS } from "../views/historyList";

  /**
   * History: everything that answers "what happened to this repository".
   *
   * Graph, Diff and Reflog were three top-level tabs. They were never three
   * destinations — they are three renderings of one subject, and the split
   * was expensive in a way the code admitted: the Diff view had to grow its
   * own commit picker and file rail purely so a user would not have to walk
   * back to Graph for the commit they had just been looking at.
   *
   * The sections share `selectedCommitId`, so switching keeps the subject.
   * Reflog then folded into Graph as its second list and Suspects as its
   * third (`historyList`): all three are lists of commits feeding the same
   * details pane, selecting through one path (`selectHistoryCommit`). The
   * context bar carries the commit filter for the first two and the suspects
   * question for the third, because a ranking is not a list text narrows.
   */

  let {
    /** Reflog's loader, declared at module scope by App so it is stable. */
    loadReflog,
    /** The Suspects list's loader, same contract: stable identity or LazyView remounts. */
    loadSuspects,
  }: {
    loadReflog: ViewLoader;
    loadSuspects: ViewLoader;
  } = $props();

  const section = $derived(activeSectionFor("history", $repoStore.viewSections));
  const list = $derived($repoStore.historyList);
  const asksSuspects = $derived(section === "graph" && list === "suspects");

  const COARSEN_MODES: readonly { value: CoarsenMode; label: string; title: string }[] = [
    {
      value: "auto",
      label: "Coarsen: Auto",
      title: "Automatically collapse long linear runs and merged side branches on deep histories",
    },
    {
      value: "off",
      label: "Full",
      title: "Show every commit without collapsing supernodes",
    },
  ];

  const PICKAXE_MODES: readonly { value: PickaxeMode; label: string; title: string }[] = [
    {
      value: "string",
      label: "-S",
      title: "String pickaxe (git log -S): commits that add or remove occurrences of exact text",
    },
    {
      value: "regex",
      label: "-G",
      title: "Regex pickaxe (git log -G): commits whose diff matches an extended regex",
    },
  ];

  const GREP_MODE_FLAGS: readonly { flag: GraphFilterFlag; label: string; title: string }[] = [
    {
      flag: "grep-regex",
      label: "Regex",
      title: "Use regular expressions for grep: (--extended-regexp) and free-text searches",
    },
    {
      flag: "grep-case",
      label: "Case",
      title: "Match case-sensitively for grep:, author:, and free-text searches",
    },
    {
      flag: "invert-grep",
      label: "Invert",
      title: "Show commits that do NOT match grep: (--invert-grep) or free-text searches",
    },
  ];

  const parsedTokens = $derived(parseGraphFilterTokens($filterStore.searchQuery));
  const activePickaxe = $derived(getActivePickaxe($filterStore.searchQuery));
  let pickaxeMode = $state<PickaxeMode>("string");
  let pickaxeDraft = $state("");

  $effect(() => {
    if (activePickaxe.value) {
      pickaxeMode = activePickaxe.mode;
    }
    pickaxeDraft = activePickaxe.value;
  });

  function isGrepFlagActive(flag: GraphFilterFlag): boolean {
    if (flag === "grep-regex") return parsedTokens.grepRegex;
    if (flag === "grep-case") return parsedTokens.grepCase;
    if (flag === "invert-grep") return parsedTokens.invertGrep;
    return false;
  }

  function toggleGrepFlag(flag: GraphFilterFlag) {
    filterStore.setSearch(toggleFilterFlag($filterStore.searchQuery, flag));
  }

  function applyPickaxe(mode: PickaxeMode, value: string) {
    filterStore.setSearch(setPickaxeFilter($filterStore.searchQuery, mode, value));
  }

  function selectPickaxeMode(mode: PickaxeMode) {
    pickaxeMode = mode;
    if (pickaxeDraft.length > 0 || activePickaxe.value.length > 0) {
      applyPickaxe(mode, pickaxeDraft);
    }
  }

  // The suspects answer belongs to one repository; a switch drops it before
  // any list or chip can draw it under another repository's name.
  $effect(() => {
    suspectsQuery.bindRepo($currentRepoPath);
  });

  // The view bar's search field. On Graph's Commits and HEAD moves lists it is
  // the commit filter; the Diff section's viewer (mounted inside this scope)
  // makes it a find instead. The Suspects list asks its question in its own
  // header (SuspectsQueryBar), so there the field has nothing of its own
  // and searches the repository; ⌘F goes to the symptom (findChordTarget).
  providePageSearchScope("history:diff");
  $effect(() => {
    if (asksSuspects) return;
    return registerPageSearch("history:graph", {
      kind: "filter",
      label: "Filter commits",
      placeholder: "Filter commits (author:alice, grep:auth, -S:token, -G:regex, path:src/, feat:)…",
      query: () => $filterStore.searchQuery,
      setQuery: (next) => filterStore.setSearch(next),
      chip: () =>
        $filterStore.selectedBranch
          ? { label: $filterStore.selectedBranch, title: "Clear branch filter", clear: () => filterStore.selectBranch(null) }
          : null,
    });
  });
  // The filter narrows every section's commits: the graph walk, the diff's
  // commit list and the reflog's loaded entries (the branch cannot apply to
  // HEAD's log). Where the field is a find, the applied filter stays in view.
  // It does not narrow the Suspects ranking, so no chip claims it does there.
  $effect(() =>
    registerStandingFilter("history", () => {
      if (asksSuspects) return null;
      const { searchQuery, selectedBranch } = $filterStore;
      const effectiveQuery = stripInertGrepFlags(searchQuery);
      if (!effectiveQuery && !selectedBranch) return null;
      const parts = [effectiveQuery && `“${effectiveQuery}”`, selectedBranch].filter(Boolean).join(" · ");
      return { label: `Commits: ${parts}`, title: "The commit filter applied in Graph. Clear it", clear: () => filterStore.clear() };
    }),
  );
</script>

<div class="flex-1 flex flex-col min-h-0">
  {#if section === "graph"}
    <!-- Graph's three lists. The commit filter that used to sit beside them is
         the view bar's search field now; the Suspects list's question lives in
         that list, so the bar holds exactly one search field. -->
    <ViewContextBar label="Graph list">
      <SettingSegment
        ariaLabel="Graph list"
        options={HISTORY_LISTS}
        value={list}
        onselect={(next) => repoStore.setHistoryList(next)}
      />
      {#if list === "commits"}
        <div class="flex min-w-0 items-center gap-2 ml-auto">
          <div
            class="gp-segmented"
            role="group"
            aria-label="Grep match options"
            data-size="sm"
          >
            {#each GREP_MODE_FLAGS as option (option.flag)}
              {@const active = isGrepFlagActive(option.flag)}
              <button
                type="button"
                onclick={() => toggleGrepFlag(option.flag)}
                aria-pressed={active}
                data-active={active ? "true" : "false"}
                class="gp-seg-btn"
                title={option.title}
              >
                {option.label}
              </button>
            {/each}
          </div>
          <div class="flex items-center gap-1" role="group" aria-label="Pickaxe diff search">
            <SettingSegment
              size="sm"
              ariaLabel="Pickaxe mode"
              options={PICKAXE_MODES}
              value={pickaxeMode}
              onselect={selectPickaxeMode}
            />
            <input
              type="search"
              aria-label="Pickaxe diff search query"
              placeholder={pickaxeMode === "regex" ? "Diff regex (-G)…" : "Diff text (-S)…"}
              title={pickaxeMode === "regex"
                ? "Search repository-wide diffs by regex (-G:). Press Enter to apply."
                : "Search repository-wide diffs by string (-S:). Press Enter to apply."}
              bind:value={pickaxeDraft}
              oninput={() => {
                if (pickaxeDraft === "" && activePickaxe.value !== "") {
                  applyPickaxe(pickaxeMode, "");
                }
              }}
              onchange={() => applyPickaxe(pickaxeMode, pickaxeDraft)}
              onkeydown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  applyPickaxe(pickaxeMode, pickaxeDraft);
                } else if (e.key === "Escape" && pickaxeDraft !== "") {
                  e.preventDefault();
                  pickaxeDraft = "";
                  applyPickaxe(pickaxeMode, "");
                }
              }}
              class="gp-field w-36"
              data-size="sm"
            />
          </div>
          <SettingSegment
            size="sm"
            ariaLabel="History coarsening"
            options={COARSEN_MODES}
            value={$graphStore.coarsenMode}
            onselect={(next) => {
              const path = $currentRepoPath;
              if (!path) return;
              void graphStore.setCoarsenMode(
                path,
                next,
                $filterStore.searchQuery,
                $filterStore.selectedBranch,
              );
            }}
          />
        </div>
      {/if}
    </ViewContextBar>
  {/if}
  <ViewSectionPanel {view} {section}>

    <!-- Sections swap by {#if}, never by {#key}: keying would rebuild the pane
         and replay the entrance fade on every switch, and CommitTable would
         re-hydrate its virtual window from scratch. -->
    {#if section === "diff"}
      <DiffViewer />
    {:else}
      <div class="flex-1 flex flex-col min-h-0">
        <!-- What this graph is NOT drawing, above the graph it is about.
             A repository fact, not a fault: faults go to diagnostics, and
             filing these there too is what turned a crash log into a list of
             true sentences. See `GraphNotes` in src-tauri/src/commands. -->
        {#if list === "moves"}
          <!-- Lazy: the reflog's chunk stays out of the entry bundle until
               someone opens it. -->
          <LazyView load={loadReflog} name="the reflog" />
        {:else if list === "suspects"}
          <!-- The list that reads the history backwards: from a symptom to
               the commits that could have caused it. Lazy like the reflog. -->
          <LazyView load={loadSuspects} name="regression suspects" />
        {:else}
          <GraphNotices notices={$graphStore.notices} />
          <CommitTable />
        {/if}
        <!-- Under every list: the diff follows the selection whichever one
             is on screen, including when History opens straight onto HEAD's
             moves or Suspects and the commit table never mounts. -->
        <CommitReconciler />
        <CommitDetails />
      </div>
    {/if}
  </ViewSectionPanel>
</div>
