<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  /** Queries that led somewhere, this session, shared by the dialog and the inline card. */
  const recentQueries: string[] = [];
  const MAX_RECENT_QUERIES = 20;
  function rememberQuery(query: string) {
    const text = query.trim();
    if (!text) return;
    const held = recentQueries.indexOf(text);
    if (held >= 0) recentQueries.splice(held, 1);
    recentQueries.unshift(text);
    recentQueries.length = Math.min(recentQueries.length, MAX_RECENT_QUERIES);
  }
</script>

<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { get } from "svelte/store";
  import { fade, scale } from "svelte/transition";
  import FolderGit2 from "@lucide/svelte/icons/folder-git-2";
  import Search from "@lucide/svelte/icons/search";
  import X from "@lucide/svelte/icons/x";
  import ArrowRight from "@lucide/svelte/icons/arrow-right";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import Info from "@lucide/svelte/icons/info";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { graphStore } from "../stores/graphStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { isPromptOpen } from "../stores/modalStore";
  import { displayName } from "../repos/paths";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { shellOwnsKey } from "../keyboard/terminalFocus";
  import { hostPlatform } from "../stores/platformStore";
  import { isMacOS } from "../platform";
  import { keymapStore } from "../stores/keymapStore";
  import { platformChord, shortcutTextLabel } from "../ui/platformCopy";
  import LanguageLogo from "./LanguageLogo.svelte";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import MissingToolNotice from "./MissingToolNotice.svelte";
  import { buildCommands, copyFromPalette, helpCommands, repoUnavailable, type PaletteHostActions } from "../palette/catalog";
  import { featureStore } from "../features/featureStore";
  import { buildModPaletteItems } from "../palette/actionRegistry";
  import { activeModPaletteCommands, modStore } from "../mods/modStore";
  import { PALETTE_MODES, PAGE_SIZE, MAX_QUERY_LENGTH, modeLandsOnRepositoryPage, parsePaletteQuery, rankItems, rankScored, readFrecency, recordFrecency, actionFailure, CHANGES_REPOSITORY, type PaletteItem, type PaletteMode, type Frecency, type PaletteStorage } from "../palette/model";
  import { isPullRequestNumberQuery, pullRequestItems, pullRequestNumberNote, pullRequestsNumbered, unlistedPullRequestItem, withPullRequests } from "../palette/pullRequests";
  import { currentPullRequests } from "../github/currentPullRequests";
  import { openPullRequest } from "../github/openPullRequest";
  import { branchNames, pullRequestForBranch } from "../github/pullRequestMatch";
  import { emptySearch, scheduleSearch, type SearchResult } from "../palette/search";
  import { createFileSearch, NO_FILES, type FileAnswer } from "../palette/files";
  import { LABEL_PREFIX, markedChunks, matchPositions } from "../palette/match";
  import { recentFiles } from "../palette/recentFiles";
  import { branchItems, commitItems, composeMixed, composeStart, fileItems, filesFromHistory, looksLikeSymbol, MIXED_LIMITS, namesSomething, parseFileTarget, symbolItems, textItems, workspaceItems } from "../palette/results";
  import { suggestionRows } from "../palette/suggest";
  import { consumePaletteOpenSignal } from "../palette/openRequest";

  /**
   * The view bar's search field shows this same palette inline, as a results
   * card under the field, instead of a dialog with its own input. The field
   * owns the text and the open state; the engine below (modes, prefixes,
   * remote searches, frecency, paging, running) is the dialog's, unchanged.
   */
  interface DropdownHost {
    /** The field's text box: the card lines up under its pill, and keys typed in it drive the list. */
    input: HTMLInputElement;
    anchor: HTMLElement;
    query: string;
    open: boolean;
    setQuery: (next: string) => void;
    onclose: () => void;
    /** The highlighted option's id, for the field's aria-activedescendant. */
    onactive?: (id: string | undefined) => void;
  }

  let {
    openSignal = 0,
    initialQuery = "",
    onClone,
    onRebase,
    dropdown = null,
  }: { openSignal?: number; initialQuery?: string; dropdown?: DropdownHost | null } & PaletteHostActions = $props();
  /** Ids differ per presentation: the inline card and the ⌘K dialog can both be on screen. */
  const idp = untrack(() => (dropdown ? "page-palette" : "palette"));
  const listboxId = untrack(() => (dropdown ? "page-palette-listbox" : "command-palette-listbox"));
  let servedSignal = 0;
  let openEpoch = 0;
  let dialogOpen = $state(false);
  let dialogQuery = $state("");
  const isOpen = $derived(dropdown ? dropdown.open : dialogOpen);
  const query = $derived(dropdown ? dropdown.query : dialogQuery);
  function setQuery(next: string) {
    if (dropdown) dropdown.setQuery(next);
    else dialogQuery = next;
  }
  let highlighted = $state(0);
  let page = $state(0);
  let pendingAction = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let actionNotice = $state<string | null>(null);
  let retrySignal = $state(0);
  /** The row the arrows or pointer moved to, if any. */
  let chosenId = $state<string | null>(null);
  /** A command that changes the repository, found by guessing at a misspelling: it takes a second Enter. */
  let armedId = $state<string | null>(null);
  /** An Enter waiting for the files, with the row it was pressed on. */
  let runWhenReady = $state<{ id: string | undefined } | null>(null);
  /** Earlier queries, newest first; ↑ in an empty field brings them back. */
  let recalled = -1;
  let searchResult = $state.raw(emptySearch());
  let history = $state.raw<Frecency>(readFrecency(storage()));
  let inputEl: HTMLInputElement | undefined = $state();
  let listEl: HTMLDivElement | undefined = $state();

  function storage(): PaletteStorage | null {
    try { return window.localStorage; } catch { return null; }
  }

  let parsed = $derived(parsePaletteQuery(query));
  let mode = $derived.by(() => parsed.mode);
  let effectiveSearchText = $derived(parsed.text);
  let currentMode = $derived(PALETTE_MODES.find(entry => entry.mode === mode) ?? PALETTE_MODES[0]);
  let repoPath = $derived($currentRepoPath);
  // Everything below is derived only while the palette is open. It stays
  // mounted once used, and the stores it reads publish all day.
  let commands = $derived(isOpen ? [
    ...buildCommands($repoStore, changeMode, { onClone, onRebase }),
    ...buildModPaletteItems(
      activeModPaletteCommands($modStore),
      $featureStore.disabled,
    ),
  ] : []);
  const mixed = $derived(mode === "everything");
  let isRemoteSearch = $derived(mode === "symbols" || mode === "workspace" || mode === "text");
  let symbolSearchNote = $derived(mode === "symbols" ? searchResult.note : null);
  let workspaceSearchNote = $derived(mode === "workspace" ? searchResult.note : null);

  const repoGeneration = $derived($repoStore.generation);
  const searchable = $derived(isOpen && repoPath && !repoUnavailable($repoStore) ? repoPath : null);

  // Files: asked at every keystroke, answered by the native index. The last
  // answer stays on screen until the next one, so the list never blinks.
  let fileAnswer = $state.raw<FileAnswer>(NO_FILES);
  const fileSearch = createFileSearch((answer) => { fileAnswer = answer; });
  const fileTarget = $derived(parseFileTarget(effectiveSearchText));
  const wantsFiles = $derived(mode === "files" || mixed);
  const fileLimit = $derived(mode === "files" ? PAGE_SIZE : MIXED_LIMITS.files);
  const filePage = $derived(mode === "files" ? page : 0);
  $effect(() => {
    const path = searchable;
    void repoGeneration; void retrySignal;
    const text = fileTarget.text;
    const offset = filePage * PAGE_SIZE;
    const limit = fileLimit;
    if (!path || !wantsFiles) {
      fileSearch.cancel();
      fileAnswer = NO_FILES;
      return;
    }
    untrack(() => {
      if (fileAnswer.request?.repoPath !== path) fileAnswer = NO_FILES;
      const { selectedFilePath, statuses } = get(repoStore);
      fileSearch.ask({
        repoPath: path, text, offset, limit,
        context: {
          open_file: selectedFilePath,
          recent: [...new Set([...recentFiles(path), ...filesFromHistory(history, path)])].slice(0, 40),
          changed: statuses.slice(0, 100).map((status) => status.path),
        },
      });
    });
  });
  $effect(() => () => fileSearch.cancel());
  /** The file rows on screen answer an older query. Enter waits rather than open the wrong file. */
  const filesPending = $derived(Boolean(searchable) && wantsFiles && !(
    fileAnswer.request?.repoPath === searchable && fileAnswer.request.text === fileTarget.text && fileAnswer.request.offset === filePage * PAGE_SIZE
      && fileAnswer.request.limit >= fileLimit));

  // The slower searches, each with its own lifecycle. The mixed list asks for
  // a few rows of each, once there is enough typed to be worth a process.
  $effect(() => {
    void repoGeneration; void retrySignal;
    const text = effectiveSearchText;
    if (!searchable || !isRemoteSearch || !text) {
      searchResult = emptySearch();
      return;
    }
    return scheduleSearch({ mode, repoPath: searchable, text, semantic: parsed.semantic }, result => { searchResult = result; });
  });
  let mixedSymbols = $state.raw<SearchResult>(emptySearch());
  let mixedText = $state.raw<SearchResult>(emptySearch());
  $effect(() => {
    void repoGeneration;
    const text = effectiveSearchText;
    mixedSymbols = emptySearch();
    if (!searchable || !mixed || !looksLikeSymbol(text)) return;
    return scheduleSearch({ mode: "symbols", repoPath: searchable, text, semantic: false }, result => { mixedSymbols = result; });
  });
  $effect(() => {
    void repoGeneration;
    const text = effectiveSearchText;
    mixedText = emptySearch();
    if (!searchable || !mixed || text.length < 3 || fileTarget.line !== null) return;
    return scheduleSearch({ mode: "text", repoPath: searchable, text, semantic: false, limit: MIXED_LIMITS.text }, result => { mixedText = result; });
  });

  /** Switches mode, keeping what was typed: the words are usually still the question. */
  function changeMode(next: PaletteMode, keep = "") {
    setQuery(`${PALETTE_MODES.find(entry => entry.mode === next)?.prefix ?? ""}${keep}`);
    actionError = null;
    actionNotice = null;
    focusInput();
  }

  const files = $derived(searchable ? fileItems(searchable, fileAnswer.report, fileTarget) : []);
  const pullRequests = $derived(isOpen && (mode === "branches" || mode === "commits")
    ? pullRequestItems($currentPullRequests.read, repoPath, pr => openPullRequest(pr.number, { repoPath, url: pr.url }))
    : []);
  const listsBranches = $derived(Boolean(searchable) && (mode === "branches" || mixed));
  const pullRequestScope = $derived(listsBranches ? {
    defaultBranch: $repoStore.defaultBranch,
    remote: $currentPullRequests.read?.remote,
    branchNames: branchNames($repoStore.branches),
  } : null);
  const branches = $derived(listsBranches && pullRequestScope
    ? branchItems($repoStore, branch => pullRequestForBranch($currentPullRequests.byHead, branch, pullRequestScope))
    : []);
  const commits = $derived(searchable && (mode === "commits" || mixed) && $graphStore.visiblePath === searchable ? commitItems(searchable, $graphStore.commits) : []);
  const NOTHING = { rows: [], corrected: null };
  // Ranked apart from the slow answers, which arrive without a new query.
  const rankedCommands = $derived(mode === "commands" || mode === "repositories" || (mixed && effectiveSearchText)
    ? rankScored(mode === "repositories" ? commands.filter(command => ["Repositories", "Open repositories", "Recent repositories"].includes(command.category)) : commands, effectiveSearchText, history, { meaning: true })
    : NOTHING);
  const rankedBranches = $derived(mixed && effectiveSearchText.length > 1 ? rankScored(branches, effectiveSearchText, history, { scatter: false }) : NOTHING);
  const rankedCommits = $derived(mixed && effectiveSearchText.length > 2 ? rankScored(commits, effectiveSearchText, history, { scatter: false }) : NOTHING);

  /** A repaired spelling is a guess, and counts for half beside what was typed. */
  const filesBest = $derived((fileAnswer.report?.hits[0]?.score ?? -1) / (fileAnswer.report?.corrected ? 2 : 1));
  const named = $derived(namesSomething({ files: { best: filesBest }, branches: rankedBranches, commits: rankedCommits }));

  // Remote providers own relevance (including TF-IDF); do not refilter their
  // results by the literal query or reorder them by local usage counts.
  const distinct = (items: PaletteItem[]) => {
    const seen = new Set<string>();
    return items.filter(({ id }) => !seen.has(id) && seen.add(id));
  };
  let matchedItems = $derived.by<PaletteItem[]>(() => {
    switch (mode) {
      case "help": return rankItems(helpCommands(changeMode), effectiveSearchText, history);
      case "commands":
      case "repositories": return rankedCommands.rows.map(({ item }) => item);
      case "files": return files;
      case "branches": return withPullRequests(rankItems(branches, effectiveSearchText, history), rankItems(pullRequests, effectiveSearchText, history), effectiveSearchText);
      case "commits": return [...pullRequestsNumbered(pullRequests, effectiveSearchText), ...rankItems(commits, effectiveSearchText, history),
        ...unlistedPullRequestItem($currentPullRequests.read, repoPath, effectiveSearchText, (number, url) => openPullRequest(number, { repoPath, url }))];
      case "symbols": return searchable ? distinct(symbolItems(searchable, searchResult.symbols)) : [];
      case "text": return searchable ? distinct(textItems(searchable, searchResult.text)) : [];
      case "workspace": return distinct(workspaceItems(searchResult));
      case "everything":
        if (!effectiveSearchText) return composeStart(suggestionRows(commands, $repoStore), files.filter(({ category }) => category !== "File"), commands, history);
        return composeMixed({
          text: effectiveSearchText,
          commands: rankedCommands,
          files: { items: files, total: fileAnswer.report?.total ?? 0, best: filesBest },
          branches: rankedBranches,
          commits: rankedCommits,
          symbols: searchable ? distinct(symbolItems(searchable, mixedSymbols.symbols)) : [],
          matches: searchable ? distinct(textItems(searchable, mixedText.text)) : [],
          more: (next) => changeMode(next, effectiveSearchText),
        });
    }
  });
  // Files arrive a page at a time; every other list is whole and paged here.
  let resultCount = $derived(mode === "files" ? (fileAnswer.report?.total ?? 0) : matchedItems.length);
  let pageCount = $derived(Math.max(1, Math.ceil(resultCount / PAGE_SIZE)));
  let filteredCommands = $derived(mode === "files" ? matchedItems : matchedItems.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE));
  let activeCommand = $derived(filteredCommands[highlighted]);
  const corrected = $derived(mode === "files" ? fileAnswer.report?.corrected : mode === "commands" || mode === "repositories" ? rankedCommands.corrected
    : mixed && !named ? rankedCommands.corrected ?? (rankedCommands.rows.length ? null : fileAnswer.report?.corrected) : null);
  /** Why part of the mixed list is missing. Said quietly: the rest of it is still an answer. */
  const missingSources = $derived(!mixed || !effectiveSearchText ? null : [
    fileAnswer.error,
    mixedSymbols.failed ? `Symbols weren't searched: ${mixedSymbols.note}` : null,
    mixedText.failed ? `Text in files wasn't searched: ${mixedText.note}` : null,
  ].filter(Boolean).join(" · ") || null);
  /** Nothing found so far, and a newer listing is still to be looked in. */
  const filesUnsettled = $derived(filesPending || (fileAnswer.refreshing && !fileAnswer.report?.total));
  const stillSearching = $derived(mode === "files" ? filesUnsettled : mixed ? filesUnsettled || mixedSymbols.loading || mixedText.loading : searchResult.loading);
  let requiresRepo = $derived(!["everything", "commands", "help", "repositories"].includes(mode));
  let unavailable = $derived(requiresRepo ? repoUnavailable($repoStore) : undefined);
  let searchNote = $derived(symbolSearchNote ?? workspaceSearchNote ?? (mode === "files" ? fileAnswer.error : mode === "text" ? searchResult.note : null));
  let numberNote = $derived(mode === "commits" && repoPath && isPullRequestNumberQuery(effectiveSearchText)
    ? pullRequestNumberNote($currentPullRequests.read) : null);
  let historyNote = $derived(mode === "commits" ?
    ($graphStore.visiblePath !== repoPath ? "History has not loaded for this repository. Open History to load commits." :
      $graphStore.error ? `History unavailable: ${$graphStore.error}` :
      `${$graphStore.commits.length} loaded commits${$graphStore.hasMore ? "; older commits are available in History" : ""}. ${$graphStore.notices.join(" ")}`) : null);
  const searchFailed = $derived(mode === "files" ? Boolean(fileAnswer.error && !fileAnswer.report) : searchResult.failed);
  let resultSummary = $derived(stillSearching && !matchedItems.length ? "Searching…" :
    mixed ? `${matchedItems.length} results${stillSearching ? ", still searching…" : ""}` :
    `${resultCount ? (page * PAGE_SIZE + 1).toLocaleString("en-US") : 0}–${Math.min((page + 1) * PAGE_SIZE, resultCount).toLocaleString("en-US")} of ${resultCount.toLocaleString("en-US")} results`);

  $effect(() => {
    void query; void repoPath;
    untrack(() => { page = 0; highlighted = 0; actionError = null; actionNotice = null; runWhenReady = null; chosenId = null; armedId = null; });
  });
  // Rows can be added above the one that was moved to; the highlight stays on
  // that row, not on its old place.
  $effect(() => {
    const at = chosenId ? filteredCommands.findIndex(({ id }) => id === chosenId) : -1;
    if (at >= 0) untrack(() => { highlighted = at; });
  });
  // The Enter pressed while the answer was on its way.
  $effect(() => {
    if (!runWhenReady || filesPending) return;
    // An older listing that has nothing may only be missing a new file.
    if (fileAnswer.refreshing && !fileAnswer.report?.total) return;
    untrack(() => {
      const pressed = runWhenReady;
      runWhenReady = null;
      const at = chosenId ? filteredCommands.findIndex(({ id }) => id === chosenId) : 0;
      const row = filteredCommands[at];
      // Enter ran ahead of the list, so it may open a file but never run a
      // command that was not under it when it was pressed.
      if (row && (row.source === "files" || row.id === pressed?.id)) void run(at);
      else actionNotice = chosenId ? "The result you chose no longer matches." : row ? `Press Enter again to run “${row.label}”.` : "No file matched.";
    });
  });
  $effect(() => {
    if (filesPending) return;
    if (page >= pageCount) untrack(() => { page = pageCount - 1; });
    if (highlighted >= filteredCommands.length) untrack(() => { highlighted = Math.max(0, filteredCommands.length - 1); });
  });
  $effect(() => {
    void highlighted; void filteredCommands;
    listEl?.querySelector('[data-highlighted="true"]')?.scrollIntoView({ block: "nearest" });
  });

  /**
   * A command that opens another dialog closes this one first, and the next
   * dialog mounts on the following tick. `trapFocus` hands focus back to what
   * held it when the palette opened, and only when the palette leaves the DOM,
   * so for that close the exit is skipped (a zero-length transition ends
   * synchronously). Otherwise the restore would land on top of the new dialog.
   */
  let handingOff = $state(false);
  function focusInput() { (dropdown ? dropdown.input : inputEl)?.focus(); }
  function close() { handingOff = false; if (dropdown) dropdown.onclose(); else dialogOpen = false; }
  function closeForHandoff() { handingOff = true; if (dropdown) dropdown.onclose(); else dialogOpen = false; }

  /** A file, branch, commit or symbol lives on the repository page: bring it back from Fleet, Agents or Tasks. */
  function showRepositoryPage() { interfaceStore.setGlobalSurface("repository"); }

  /** Whether the first row can be run before the files have answered: a command named outright. */
  function certain(index: number): boolean {
    const row = filteredCommands[index];
    return Boolean(row && mixed && row.source !== "files" && !rankedCommands.corrected && (chosenId || (rankedCommands.rows[0]?.item.id === row.id && rankedCommands.rows[0].score >= LABEL_PREFIX)));
  }

  /** Enter: runs the row, or waits for the answer to what was just typed. */
  function submit() {
    const row = filteredCommands[highlighted];
    if (row ? filesPending && (mode === "files" || effectiveSearchText) && !certain(highlighted) : filesUnsettled) {
      runWhenReady = { id: row?.source === "files" ? undefined : row?.id };
    }
    else void run(highlighted);
  }

  /** ⌘↵ and ⇧↵: the row's other uses. The palette closes only once one worked. */
  async function runOther(kind: "editor" | "copy") {
    const command = filteredCommands[highlighted];
    if (!command || pendingAction || filesPending) return;
    const other = kind === "copy" ? command.copy && (() => copyFromPalette(command.copy!.text, command.copy!.what)) : command.openInEditor;
    actionError = null;
    actionNotice = other ? null : kind === "copy" ? "This result has nothing to copy." : "Only files, symbols and text open in the editor.";
    if (!other) return;
    const epoch = openEpoch;
    pendingAction = command.id;
    try {
      const failure = actionFailure(await other());
      if (openEpoch !== epoch) { if (failure) repoStore.setError(failure); return; }
      if (failure) { actionError = failure; return; }
      if (command.source === "files") history = recordFrecency(history, command.id, storage());
      close();
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (isOpen && openEpoch === epoch) actionError = message;
      else repoStore.setError(message);
    } finally { pendingAction = null; }
  }

  async function run(index: number) {
    const command = filteredCommands[index];
    if (!command || pendingAction) return;
    if (command.disabledReason) {
      highlighted = index;
      actionError = null;
      actionNotice = command.disabledReason;
      focusInput();
      return;
    }
    if (rankedCommands.corrected && command.category === CHANGES_REPOSITORY && !command.closeBefore && !chosenId && armedId !== command.id) {
      armedId = command.id;
      actionNotice = `“${rankedCommands.corrected}” is a guess. Press Enter again to run “${command.label}”.`;
      return;
    }
    // The mode the result came from; typing during the action may change it.
    const lands = modeLandsOnRepositoryPage(command.source ?? mode);
    const epoch = openEpoch;
    const ranQuery = query;
    pendingAction = command.id;
    actionError = null;
    actionNotice = null;
    try {
      if (command.closeBefore) { closeForHandoff(); await tick(); }
      const result = await command.action();
      const failure = actionFailure(result);
      if (failure) {
        if (isOpen && openEpoch === epoch) actionError = failure;
        return;
      }
      if (lands) showRepositoryPage();
      if (!command.keepOpen) {
        history = recordFrecency(history, command.id, storage());
        rememberQuery(ranQuery);
      }
      if (!command.keepOpen && openEpoch === epoch) close();
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (isOpen && openEpoch === epoch) actionError = message;
      else repoStore.setError(message);
    } finally { pendingAction = null; }
  }

  function modalOccupied(): boolean {
    return isPromptOpen() || Boolean(document.querySelector('[aria-modal="true"]:not([data-command-palette])'));
  }

  function requestOpen(eventOrQuery?: Event | string) {
    if (modalOccupied()) return;
    openEpoch += 1;
    history = readFrecency(storage());
    const initial =
      typeof eventOrQuery === "string"
        ? eventOrQuery
        : typeof (eventOrQuery as CustomEvent<{ initialQuery?: string }> | undefined)?.detail?.initialQuery === "string"
          ? (eventOrQuery as CustomEvent<{ initialQuery?: string }>).detail.initialQuery!
          : "";
    dialogQuery = initial; page = 0; highlighted = 0; chosenId = null; recalled = -1; actionError = null; actionNotice = null;
    dialogOpen = true;
    inputEl?.focus();
  }

  function changePage(next: number) {
    page = Math.max(0, Math.min(next, pageCount - 1));
    highlighted = 0;
    chosenId = null;
    runWhenReady = null;
    actionNotice = null;
    focusInput();
  }

  function setHighlight(next: number) {
    chosenId = filteredCommands[next]?.id ?? null;
    runWhenReady = null;
    if (next !== highlighted) {
      highlighted = next;
      actionNotice = null;
    }
  }

  function handleKeyDown(event: KeyboardEvent) {
    if (isImeComposition(event)) return;
    // Inline, the card answers only keys typed in the field it hangs from;
    // ⌘K stays the dialog's, and every other key is the page's.
    if (dropdown && event.target !== dropdown.input) return;
    const paletteHit = !dropdown
      ? keymapStore.resolveGlobal(event, { isInput: false, mac: isMacOS() })
      : null;
    if (paletteHit?.kind === "action" && paletteHit.action === "palette.open") {
      // Ctrl+K typed into a terminal is readline's kill-line, not the palette.
      if (shellOwnsKey(event)) return;
      if (modalOccupied()) return;
      event.preventDefault(); event.stopImmediatePropagation();
      if (isOpen) close(); else requestOpen();
      return;
    }
    if (!isOpen) return;
    if (event.key === "Escape") {
      event.preventDefault(); event.stopImmediatePropagation(); close(); return;
    }
    // Buttons (mode chips, Retry, paging) keep native Enter/Space behavior.
    if (event.target !== (dropdown ? dropdown.input : inputEl) || event.altKey) return;
    if (event.key === "Enter" && (event.shiftKey || event.metaKey || event.ctrlKey)) {
      event.preventDefault(); event.stopImmediatePropagation();
      void runOther(event.shiftKey ? "copy" : "editor");
      return;
    }
    // Ctrl+N and Ctrl+P step the list, as they do in a shell or an editor.
    const step = event.ctrlKey && !event.metaKey && !event.shiftKey ? { n: 1, p: -1 }[event.key.toLowerCase()] : undefined;
    if (step) {
      event.preventDefault(); event.stopImmediatePropagation();
      setHighlight(Math.max(0, Math.min(highlighted + step, filteredCommands.length - 1)));
      return;
    }
    if (event.metaKey || event.ctrlKey) return;
    // Recalling goes on only while the field holds the query it brought back.
    const recalling = recalled >= 0 && query === recentQueries[recalled];
    const older = recalling ? recalled + 1 : 0;
    if (event.key === "ArrowUp" && highlighted === 0 && (!query || recalling) && recentQueries[older]) {
      event.preventDefault(); event.stopImmediatePropagation();
      recalled = older;
      setQuery(recentQueries[recalled]);
      return;
    }
    if (!["ArrowDown", "ArrowUp", "Home", "End", "PageDown", "PageUp", "Enter"].includes(event.key)) return;
    event.preventDefault(); event.stopImmediatePropagation();
    if (event.key === "ArrowDown") setHighlight(Math.min(highlighted + 1, Math.max(0, filteredCommands.length - 1)));
    else if (event.key === "ArrowUp") setHighlight(Math.max(0, highlighted - 1));
    else if (event.key === "Home") setHighlight(0);
    else if (event.key === "End") setHighlight(Math.max(0, filteredCommands.length - 1));
    else if (event.key === "PageDown") changePage(page + 1);
    else if (event.key === "PageUp") changePage(page - 1);
    else submit();
  }

  $effect(() => {
    const next = consumePaletteOpenSignal(openSignal, servedSignal, initialQuery);
    if (next.shouldOpen) {
      servedSignal = next.servedSignal;
      untrack(() => requestOpen(next.initialQuery));
    }
  });
  // Inline, each opening is a fresh session, as `requestOpen` is for the
  // dialog: a new epoch (a late action result from the last one is dropped),
  // the current frecency, the first page.
  const inlineOpen = $derived(Boolean(dropdown?.open));
  $effect(() => {
    if (!inlineOpen) return;
    untrack(() => {
      openEpoch += 1;
      history = readFrecency(storage());
      page = 0; highlighted = 0; chosenId = null; recalled = -1; actionError = null; actionNotice = null;
    });
  });
  // The field carries the combobox; it names the highlighted option.
  $effect(() => {
    dropdown?.onactive?.(isOpen && activeCommand ? `${idp}-option-${highlighted}` : undefined);
  });
  onMount(() => {
    window.addEventListener("keydown", handleKeyDown, true);
    if (!dropdown) window.addEventListener("gitpulse:palette", requestOpen);
    return () => {
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("gitpulse:palette", requestOpen);
    };
  });

  /** Inline, the card hangs from the field's pill, at least wide enough to read a result. */
  let cardBox = $state<{ top: number; left: number; width: number } | null>(null);
  function placeCard() {
    if (!dropdown) return;
    const box = dropdown.anchor.getBoundingClientRect();
    const width = Math.min(Math.max(box.width, 440), window.innerWidth - 16);
    const left = Math.max(8, Math.min(box.left, window.innerWidth - width - 8));
    cardBox = { top: box.bottom + 6, left, width };
  }
  $effect(() => {
    if (!dropdown?.open) return;
    untrack(placeCard);
    window.addEventListener("resize", placeCard);
    return () => window.removeEventListener("resize", placeCard);
  });
</script>

{#snippet marked(text: string, marks: readonly number[])}{#each markedChunks(text, marks) as part}{#if part.matched}<b>{part.text}</b>{:else}{part.text}{/if}{/each}{/snippet}

{#snippet modesNav()}
  <nav class="palette-modes" aria-label="Search mode">
    {#each PALETTE_MODES as entry}<button type="button" aria-pressed={mode === entry.mode} title={entry.hint} onclick={() => changeMode(entry.mode, mode === "help" ? "" : effectiveSearchText)}><span>{entry.label}</span>{#if entry.prefix}<kbd>{entry.prefix}</kbd>{/if}</button>{/each}
  </nav>
{/snippet}

<!-- Everything under the header, shared by the dialog and the inline card. -->
{#snippet cardBody()}
  <div class="palette-meta"><span>{#if corrected}Showing <b>{corrected}</b> for “{effectiveSearchText}”{:else}{currentMode.label}{/if}</span><span id="{idp}-status" role="status" aria-live="polite">{resultSummary}</span></div>
  {#if unavailable}<div class="palette-notice" role="status">{unavailable}<button type="button" class="gp-btn" onclick={() => changeMode("repositories")}>Choose a repository</button></div>{/if}
  {#if mode === "symbols" && searchResult.failed}
    <!-- Only a missing CLI or index earns the Set up / Build button; a timeout
         or a failed read keeps the note and Try again alone. -->
    <!-- The notice prints the failure text itself (once): the install prompt
         for a missing CLI or index, otherwise the note with Try again. -->
    <MissingToolNotice repoPath={repoPath} reason={searchResult.note} otherText={searchNote} feature="symbol search" onBeforeSetup={async () => { closeForHandoff(); await tick(); }}>
      {#if isRemoteSearch}<button type="button" class="gp-btn" onclick={() => retrySignal += 1} disabled={searchResult.loading}>Try search again</button>{/if}
    </MissingToolNotice>
  {/if}
  {#if (searchNote || historyNote) && !(mode === "symbols" && searchResult.failed)}
    <div class="palette-notice" class:palette-warning={searchFailed} role="status">
      <p>{searchNote ?? historyNote}{#if numberNote}{" "}{numberNote}{/if}</p>
      {#if isRemoteSearch || mode === "files"}
        <button type="button" class="gp-btn" onclick={() => retrySignal += 1} disabled={searchResult.loading}>Try search again</button>
      {/if}
      {#if mode === "workspace" || mode === "commits"}<button type="button" class="gp-btn" disabled={!repoPath} onclick={() => { showRepositoryPage(); repoStore.setActiveTab(mode === "workspace" ? "code" : "history", mode === "workspace" ? "map" : "graph"); close(); }}>Open {mode === "workspace" ? "Map" : "History"}</button>{/if}
    </div>
  {/if}
  <div bind:this={listEl} id={listboxId} class="palette-results scroll-py-8" use:scrollEdgeFade role="listbox" aria-label={currentMode.label} aria-busy={stillSearching || Boolean(pendingAction)}>
    {#if stillSearching && !filteredCommands.length}
      <div class="palette-empty" role="status"><LoaderCircle size={22} class="palette-spinner" /><strong>Searching {currentMode.label.toLowerCase()}…</strong><span>Results will appear here.</span></div>
    {:else}
      {#each filteredCommands as cmd, i (cmd.id)}
        {#if cmd.group && cmd.group !== filteredCommands[i - 1]?.group}<div class="palette-group" role="presentation">{cmd.group}</div>{/if}
        <button id={`${idp}-option-${i}`} type="button" role="option" aria-selected={i === highlighted} aria-disabled={Boolean(cmd.disabledReason) || Boolean(pendingAction)} aria-label={cmd.label} aria-describedby={`${idp}-description-${i}`}
          tabindex="-1" data-highlighted={i === highlighted ? "true" : "false"} class="palette-option" class:palette-disabled={Boolean(cmd.disabledReason)}
          onclick={() => void run(i)} onpointermove={() => setHighlight(i)}>
          <span class="palette-icon">{#if pendingAction === cmd.id}<LoaderCircle size={17} class="palette-spinner" />{:else if cmd.filePath}<LanguageLogo filePath={cmd.filePath} size={17} />{:else}<cmd.icon size={17} />{/if}</span>
          <span class="palette-copy"><span class="palette-label">{@render marked(cmd.label, cmd.labelMarks ?? matchPositions(cmd.label, corrected ?? effectiveSearchText))}</span><span class="palette-description" id={`${idp}-description-${i}`}>{#if cmd.descriptionMarks && cmd.description}{@render marked(cmd.description, cmd.descriptionMarks)}{:else}{cmd.badge ? (cmd.description ?? cmd.disabledReason ?? cmd.category) : (cmd.disabledReason ?? cmd.description ?? cmd.category)}{/if}</span></span>
          <span class="palette-trailing">{#if cmd.badge}<span class="gp-chip shrink-0" data-kind="label" data-tone="accent" data-palette-badge="">{cmd.badge}</span>{/if}{#if cmd.shortcut}<kbd class="gp-keycap">{shortcutTextLabel(cmd.shortcut, $hostPlatform.os)}</kbd>{:else}<span class="palette-category">{cmd.category}</span>{/if}{#if i === highlighted && !cmd.disabledReason}<ArrowRight size={13} />{/if}</span>
        </button>
      {/each}
      {#if filteredCommands.length === 0}
        <div class="palette-empty"><Search size={24} /><strong>{unavailable ? "Choose a repository to start" : !effectiveSearchText && (mode === "symbols" || mode === "workspace") ? "Start with a symbol name" : !effectiveSearchText && mode === "text" ? "Type the text to find" : searchFailed ? "Search needs attention" : "No matching results"}</strong><span>{searchFailed ? "Use the recovery actions above to try again." : "Try another search or choose a mode above."}</span></div>
      {/if}
    {/if}
  </div>
  {#if missingSources}<div class="palette-missing" title={missingSources}>{missingSources}</div>{/if}
  {#if actionError}<div role="alert" class="palette-notice palette-warning">{actionError}</div>{/if}
  {#if actionNotice}
    <div class="palette-feedback">
      <div role="status" aria-live="polite" class="gp-notice items-center" data-tone="info" data-palette-notice="">
        <Info size={14} class="shrink-0" style="color: var(--gp-notice-ink)" aria-hidden="true" />
        <span class="min-w-0 flex-1">{actionNotice}</span>
      </div>
    </div>
  {/if}
  <div id="{idp}-detail" class="palette-detail" title={activeCommand?.description ?? ""}>{pendingAction ? "Action in progress…" : runWhenReady ? "Opening the best match when the files are listed…" : activeCommand?.disabledReason ?? activeCommand?.description ?? currentMode.hint}</div>
  <footer class="palette-footer"><span><kbd>↑↓</kbd> Navigate <kbd>↵</kbd> {activeCommand?.keepOpen ? "Explore" : activeCommand?.filePath ? "Open" : "Run"}{#if activeCommand?.openInEditor}<kbd>{platformChord("⌘↵", "Ctrl+Enter", $hostPlatform.os)}</kbd> Editor{/if}{#if activeCommand?.copy}<kbd>{platformChord("⇧↵", "Shift+Enter", $hostPlatform.os)}</kbd> Copy {activeCommand.copy.what}{/if} <kbd>Esc</kbd> Close</span>
    {#if pageCount > 1}<span class="palette-pages"><button type="button" aria-label="Previous results" disabled={page === 0} onclick={() => changePage(page - 1)}>←</button><span>{page + 1} / {pageCount}</span><button type="button" aria-label="Next results" disabled={page + 1 >= pageCount} onclick={() => changePage(page + 1)}>→</button></span>{:else}<kbd>{platformChord("⌘K", "Ctrl+K", $hostPlatform.os)}</kbd>{/if}
  </footer>
{/snippet}

{#if isOpen && dropdown}
  <!-- Inline: the results card under the view bar's field. No scrim, no
       input of its own and no focus trap: focus stays in the field, which
       carries the combobox. -->
  {#if cardBox}
    <!-- Pointer-down keeps focus in the field: the field closes the card when
         it loses focus, and a click on a result would otherwise blur it first. -->
    <div data-page-palette role="region" aria-label="Repository search results" in:scale={cardScale()} out:scale={cardScaleOut()}
      onpointerdown={(event) => event.preventDefault()}
      class="palette-card palette-inline gp-card bg-surface text-textPrimary border border-edgeStrong shadow-float"
      style="position: fixed; top: {cardBox.top}px; left: {cardBox.left}px; width: {cardBox.width}px; z-index: {LAYERS.MENU}">
      <div class="palette-header palette-header-inline">{@render modesNav()}</div>
      {@render cardBody()}
    </div>
  {/if}
{:else if isOpen}
  <div role="dialog" aria-modal="true" aria-labelledby="command-palette-title" data-command-palette tabindex="-1"
    onclick={event => { if (event.target === event.currentTarget) close(); }}
    onkeydown={event => event.stopPropagation()}
    in:fade={backdropFade()} out:fade={handingOff ? { duration: 0 } : backdropFadeOut()} class="gp-scrim palette-scrim bg-black/40" style="z-index: {LAYERS.MODAL}">
    <!-- Immediate teardown restores focus before a follow-on prompt mounts. -->
    <div use:trapFocus={{ initial: () => inputEl ?? null }} in:scale={cardScale()} out:scale={handingOff ? { duration: 0 } : cardScaleOut()} class="palette-card gp-card bg-surface text-textPrimary border border-edgeStrong shadow-float">
      <header class="palette-header">
        <div class="palette-heading"><span class="palette-brand"><Search size={14} /> <h2 id="command-palette-title">Command palette</h2></span>
          <span class="palette-repo" title={repoPath ?? "No repository open"}><FolderGit2 size={12} />{repoPath ? displayName(repoPath) : "Workspace"}</span>
          <button type="button" class="palette-close" onclick={close} aria-label="Close command palette"><X size={15} /></button>
        </div>
        <div class="palette-search"><Search size={20} class="text-accent shrink-0" />
          <input bind:this={inputEl} bind:value={dialogQuery} type="text" maxlength={MAX_QUERY_LENGTH} autocomplete="off" spellcheck="false"
            placeholder={currentMode.hint} aria-label="Search commands and repositories" role="combobox" aria-expanded="true" aria-autocomplete="list"
            aria-controls={listboxId} aria-describedby="{idp}-status {idp}-detail"
            aria-activedescendant={activeCommand ? `${idp}-option-${highlighted}` : undefined} />
          {#if query}<button type="button" class="palette-clear" onclick={() => { dialogQuery = ""; inputEl?.focus(); }} aria-label="Clear search"><X size={14} /></button>{/if}
        </div>
        {@render modesNav()}
      </header>
      {@render cardBody()}
    </div>
  </div>
{/if}

<style>
  .palette-scrim { display:flex; align-items:flex-start; justify-content:center; padding: min(12vh, 100px) 16px 20px; }
  .palette-card { width: min(680px, 100%); max-height: calc(100dvh - min(12vh, 100px) - 20px); display:flex; flex-direction:column; overflow:hidden; border-radius: var(--gp-r-xl); }
  .palette-header { padding:16px 18px 0; flex-shrink:0; }
  .palette-inline { max-height: min(560px, calc(100dvh - 120px)); }
  .palette-header-inline { padding:10px 12px 0; }
  .palette-heading,.palette-brand,.palette-repo,.palette-search,.palette-meta,.palette-footer,.palette-pages { display:flex; align-items:center; }
  .palette-heading { gap:12px; color:var(--color-textMuted); font-size:var(--text-meta); }
  .palette-brand { gap:7px; flex:1; }
  h2 { font-size:var(--text-meta); font-weight:600; margin:0; }
  .palette-repo { gap:5px; max-width:40%; overflow:hidden; white-space:nowrap; text-overflow:ellipsis; }
  .palette-close,.palette-clear { padding:5px; border-radius: var(--gp-r-full); color:var(--color-textMuted); }
  .palette-search { gap:12px; padding:19px 0 17px; }
  input { min-width:0; width:100%; background:transparent; border:0; border-radius: var(--gp-r-xs); font-size: var(--text-lg); color:var(--color-textPrimary); }
  input::placeholder { color:var(--color-textMuted); font-size: var(--text-sm); }
  .palette-modes { display:flex; gap:1px; overflow-x:auto; padding-bottom:12px; }
  .palette-modes button { display:flex; align-items:center; gap:4px; padding:5px 6px; font-size:var(--text-micro); white-space:nowrap; border-radius: var(--gp-r-full); color:var(--color-textMuted); }
  .palette-modes button[aria-pressed="true"] { background:var(--mac-fill-surface-hover, rgb(var(--c-surface-hover))); color:var(--color-accent); }
  .palette-modes kbd { opacity:.65; font-size:var(--text-micro); }
  .palette-meta { justify-content:space-between; padding:10px 18px 7px; border-top:1px solid var(--color-border); font-size:var(--text-micro); color:var(--color-textMuted); }
  .palette-results { min-height:130px; max-height:390px; overflow-y:auto; overscroll-behavior:contain; padding:0 8px 8px; }
  .palette-group { padding:9px 10px 4px; font-size:var(--text-micro); font-weight:600; color:var(--color-textMuted); }
  .palette-missing { padding:6px 18px; font-size:var(--text-micro); color:var(--color-textMuted); overflow:hidden; white-space:nowrap; text-overflow:ellipsis; flex-shrink:0; }
  .palette-meta b { color:var(--color-textPrimary); font-weight:600; }
  .palette-option { display:flex; align-items:center; gap:11px; text-align:left; width:100%; padding:7px 10px; border-radius: var(--gp-r-sm); color:var(--color-textPrimary); }
  .palette-option[data-highlighted="true"] { background:var(--mac-fill-surface-hover, rgb(var(--c-surface-hover))); box-shadow:inset 0 0 0 1px color-mix(in srgb,var(--color-accent) 24%, transparent); }
  .palette-icon { display:flex; align-items:center; justify-content:center; flex-shrink:0; width:29px; height:29px; border-radius: var(--gp-r-sm); background:var(--mac-fill-bg, rgb(var(--c-bg))); color:var(--color-textMuted); }
  .palette-option[data-highlighted="true"] .palette-icon { color:var(--color-accent); }
  .palette-copy { display:flex; flex:1; min-width:0; flex-direction:column; gap:2px; }
  .palette-label { font-size: var(--text-xs); overflow:hidden; white-space:nowrap; text-overflow:ellipsis; }
  .palette-label b,.palette-description b { color:var(--color-accent); font-weight:600; }
  .palette-description { font-size:var(--text-micro); color:var(--color-textMuted); overflow:hidden; white-space:nowrap; text-overflow:ellipsis; }
  .palette-disabled .palette-label,.palette-disabled .palette-icon { color:var(--color-textMuted); }
  .palette-trailing { display:flex; align-items:center; gap:10px; color:var(--color-textMuted); font-size:var(--text-micro); }
  .palette-empty { min-height:145px; display:flex; align-items:center; justify-content:center; flex-direction:column; gap:9px; color:var(--color-textMuted); font-size:var(--text-meta); text-align:center; padding:22px; }
  .palette-empty strong { color:var(--color-textPrimary); font-size: var(--text-sm); font-weight:500; }
  .palette-notice { padding:9px 18px; color:var(--color-textMuted); font-size:var(--text-meta); overflow-wrap:anywhere; max-height:110px; overflow-y:auto; flex-shrink:0; }
  .palette-notice p { margin:0 0 6px; }
  .palette-notice button { margin:2px 6px 0 0; font-size:var(--text-micro); }
  .palette-warning { color:var(--color-textPrimary); border-left:3px solid var(--color-accent); background:var(--mac-fill-bg, rgb(var(--c-bg))); }
  .palette-feedback { padding:4px 18px 8px; flex-shrink:0; }
  .palette-detail { padding:9px 18px; min-height:34px; font-size:var(--text-micro); color:var(--color-textMuted); border-top:1px solid var(--color-border); overflow-wrap:anywhere; max-height:75px; overflow-y:auto; flex-shrink:0; }
  .palette-footer { justify-content:space-between; flex-shrink:0; padding:10px 18px; font-size:var(--text-micro); color:var(--color-textMuted); gap:8px; }
  .palette-footer kbd { margin:0 3px 0 6px; font-size:var(--text-micro); }
  .palette-pages { gap:8px; }
  .palette-pages button { padding:0 6px; }
  button:focus-visible { outline:2px solid var(--color-accent); outline-offset:-2px; }
  button:disabled { opacity:.4; }
  .palette-card :global(.palette-spinner) { animation:palette-spin calc(var(--gp-dur-emphasis) * 2) linear infinite; }
  @keyframes palette-spin { to { transform:rotate(360deg); } }
  @media (prefers-reduced-motion:reduce) { .palette-card :global(.palette-spinner) { animation:none; } }
  @media (max-width:540px) { .palette-scrim { padding:16px 8px; } .palette-card { max-height:calc(100dvh - 32px); } .palette-category { display:none; } .palette-header { padding:12px 12px 0; } .palette-results { max-height:none; } }
</style>
