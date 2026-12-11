<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { get } from "svelte/store";
  import { fade, scale } from "svelte/transition";
  import { FileCode, FolderGit2, GitBranch, GitCommit, Search, X, ArrowRight, LoaderCircle, Info } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { graphStore } from "../stores/graphStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { isPromptOpen } from "../stores/modalStore";
  import { sameRepo, isCaseInsensitiveFs, displayName } from "../repos/paths";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { shellOwnsKey } from "../keyboard/terminalFocus";
  import { hostPlatform } from "../stores/platformStore";
  import { platformChord, shortcutTextLabel } from "../ui/platformCopy";
  import { checkoutNameFor, highlightMatches } from "../branches/groupBranches";
  import LanguageLogo from "./LanguageLogo.svelte";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import MissingToolNotice from "./MissingToolNotice.svelte";
  import { buildCommands, buildPopoutCommands, helpCommands, repoUnavailable, worktreeUnavailable, type PaletteHostActions, type PopoutPaletteScope } from "../palette/catalog";
  import { featureStore } from "../features/featureStore";
  import { buildModPaletteItems } from "../palette/actionRegistry";
  import { activeModPaletteCommands, modStore } from "../mods/modStore";
  import { PALETTE_MODES, PAGE_SIZE, MAX_QUERY_LENGTH, modeLandsOnRepositoryPage, parsePaletteQuery, rankItems, readFrecency, recordFrecency, actionFailure, type PaletteItem, type PaletteMode, type Frecency, type PaletteStorage } from "../palette/model";
  import { emptySearch, scheduleSearch, workspaceRoot } from "../palette/search";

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
    onClone,
    onRebase,
    openWindows,
    currentWindowLabel,
    onFocusWindow,
    onRedockWindow,
    onDetachPane,
    dropdown = null,
    popoutScope = null,
  }: {
    openSignal?: number;
    dropdown?: DropdownHost | null;
    popoutScope?: PopoutPaletteScope | null;
  } & PaletteHostActions = $props();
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
  let searchResult = $state(emptySearch());
  let history = $state<Frecency>(new Map());
  let inputEl: HTMLInputElement | undefined = $state();
  let listEl: HTMLDivElement | undefined = $state();

  function storage(): PaletteStorage | null {
    try { return window.localStorage; } catch { return null; }
  }

  let parsed = $derived(popoutScope ? { mode: "commands" as PaletteMode, text: query.trim(), semantic: false } : parsePaletteQuery(query));
  let mode = $derived.by(() => parsed.mode);
  let effectiveSearchText = $derived(parsed.text);
  let currentMode = $derived(PALETTE_MODES.find(entry => entry.mode === mode) ?? PALETTE_MODES[0]);
  let repoPath = $derived(popoutScope ? popoutScope.repoPath : $currentRepoPath);
  let commands = $derived(
    popoutScope
      ? buildPopoutCommands(popoutScope)
      : [
          ...buildCommands($repoStore, changeMode, {
            onClone,
            onRebase,
            openWindows,
            currentWindowLabel,
            onFocusWindow,
            onRedockWindow,
            onDetachPane,
          }),
          ...buildModPaletteItems(
            activeModPaletteCommands($modStore),
            $featureStore.disabled,
          ),
        ],
  );
  let isRemoteSearch = $derived(!popoutScope && (mode === "files" || mode === "symbols" || mode === "workspace"));
  let symbolSearchNote = $derived(mode === "symbols" ? searchResult.note : null);
  let workspaceSearchNote = $derived(mode === "workspace" ? searchResult.note : null);

  // Query text does not reload the file list; filtering operates on the current
  // snapshot. The opening epoch, repository generation and Retry refresh it.
  const repoGeneration = $derived($repoStore.generation);
  $effect(() => {
    const open = isOpen;
    const searchMode = mode;
    const path = repoPath;
    const generation = repoGeneration;
    const searchText = searchMode === "files" ? "" : effectiveSearchText;
    const semantic = searchMode === "workspace" ? parsed.semantic : false;
    void generation; void retrySignal;
    if (popoutScope || !open || !path || !(searchMode === "files" || searchMode === "symbols" || searchMode === "workspace") || (searchMode !== "files" && !searchText)) {
      searchResult = emptySearch();
      return;
    }
    return scheduleSearch({ mode: searchMode, repoPath: path, text: searchText, semantic }, result => { searchResult = result; });
  });

  function changeMode(next: PaletteMode) {
    setQuery(PALETTE_MODES.find(entry => entry.mode === next)?.prefix ?? ">");
    actionError = null;
    actionNotice = null;
    focusInput();
  }

  function selectFile(path: string) {
    repoStore.selectFilePath(path);
    repoStore.setActiveTab("code", "explorer");
  }

  async function openWorkspaceHit(root: string, filePath: string) {
    const opened = await repoStore.openRepo(root);
    const current = get(repoStore);
    if (!opened || !current.currentPath || !sameRepo(root, current.currentPath, { caseInsensitive: isCaseInsensitiveFs() })) {
      throw Error(current.error || "The target repository couldn't be opened. No file was selected.");
    }
    selectFile(filePath);
  }

  let allAvailableItems = $derived.by<PaletteItem[]>(() => {
    if (popoutScope) return commands;
    if (mode === "help") return helpCommands(changeMode);
    if (mode === "repositories") return commands.filter(command => ["Repositories", "Open repositories", "Recent repositories"].includes(command.category));
    if (mode === "files") return searchResult.files.map(path => ({ id: `file:${repoPath}:${path}`, label: path.split("/").pop() ?? path, description: path, filePath: path, category: "Repository files", icon: FileCode, action: () => selectFile(path) }));
    if (mode === "symbols") return searchResult.symbols.map(hit => ({ id: `symbol:${repoPath}:${hit.file_path}:${hit.symbol_name}:${hit.span_start_line}`, label: hit.symbol_name, description: `${hit.kind} · ${hit.file_path}:${hit.span_start_line}`, filePath: hit.file_path, category: "Code Intelligence", icon: FileCode, action: () => selectFile(hit.file_path) }));
    if (mode === "workspace") return searchResult.workspace.map(hit => {
      const root = workspaceRoot(hit.repo, searchResult.repos);
      return { id: `ws:${hit.repo}:${hit.file_path}:${hit.symbol_name}:${hit.span_start_line}`, label: hit.symbol_name, description: `${hit.repo} · ${hit.kind} · ${hit.file_path}:${hit.span_start_line}`, filePath: hit.file_path, category: "Cross-repo symbols", icon: FileCode, disabledReason: root ? undefined : `The workspace registry cannot uniquely resolve ${hit.repo}. Open Map to repair its registration.`, action: () => { if (root) return openWorkspaceHit(root, hit.file_path); } };
    });
    if (mode === "branches") return $repoStore.branches.map(branch => ({ id: `branch:${repoPath}:${branch.name}`, label: branch.name, description: branch.is_current ? "Current branch" : `${branch.last_author} · ${branch.last_summary}`, category: branch.is_remote ? "Remote branches" : "Local branches", icon: GitBranch, disabledReason: branch.is_current ? "This branch is already checked out." : worktreeUnavailable($repoStore), action: () => repoStore.checkoutBranch(checkoutNameFor(branch)) }));
    if (mode === "commits") {
      if ($graphStore.visiblePath !== repoPath) return [];
      return $graphStore.commits.map(commit => ({ id: `commit:${repoPath}:${commit.id}`, label: commit.summary, description: `${commit.id.slice(0, 8)} · ${commit.author_name}`, keywords: `${commit.id} ${commit.author_email}`, category: "Loaded commits", icon: GitCommit, action: async () => { await repoStore.selectCommitDiff(commit.id); repoStore.setActiveTab("history", "diff"); } }));
    }
    return commands;
  });

  // Remote providers own relevance (including TF-IDF); do not refilter their
  // results by the literal query or reorder them by local usage counts.
  let matchedItems = $derived(
    popoutScope
      ? (effectiveSearchText ? rankItems(allAvailableItems, effectiveSearchText, new Map()) : allAvailableItems)
      : mode === "symbols" || mode === "workspace"
        ? allAvailableItems.filter((item, index, items) => items.findIndex(other => other.id === item.id) === index)
        : rankItems(allAvailableItems, effectiveSearchText, history),
  );
  let pageCount = $derived(Math.max(1, Math.ceil(matchedItems.length / PAGE_SIZE)));
  let filteredCommands = $derived(matchedItems.slice(page * PAGE_SIZE, (page + 1) * PAGE_SIZE));
  let activeCommand = $derived(filteredCommands[highlighted]);
  let requiresRepo = $derived(!popoutScope && !["commands", "help", "repositories"].includes(mode));
  let unavailable = $derived(requiresRepo ? repoUnavailable($repoStore) : undefined);
  let searchNote = $derived(symbolSearchNote ?? workspaceSearchNote ?? (mode === "files" ? searchResult.note : null));
  let historyNote = $derived(mode === "commits" ?
    ($graphStore.visiblePath !== repoPath ? "History has not loaded for this repository. Open History to load commits." :
      $graphStore.error ? `History unavailable: ${$graphStore.error}` :
      `${$graphStore.commits.length} loaded commits${$graphStore.hasMore ? "; older commits are available in History" : ""}. ${$graphStore.notices.join(" ")}`) : null);
  let resultSummary = $derived(searchResult.loading && isRemoteSearch ? "Searching…" :
    `${matchedItems.length ? page * PAGE_SIZE + 1 : 0}–${Math.min((page + 1) * PAGE_SIZE, matchedItems.length)} of ${matchedItems.length} results`);

  $effect(() => {
    void query; void repoPath;
    untrack(() => { page = 0; highlighted = 0; actionError = null; actionNotice = null; });
  });
  $effect(() => {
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
    // The mode the result was listed under; typing during the action may change it.
    const lands = modeLandsOnRepositoryPage(mode);
    const epoch = openEpoch;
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
      if (lands && !popoutScope) showRepositoryPage();
      if (!command.keepOpen && !popoutScope) history = recordFrecency(history, command.id, storage());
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

  function requestOpen() {
    if (modalOccupied()) return;
    openEpoch += 1;
    history = popoutScope ? new Map() : readFrecency(storage());
    dialogQuery = ""; page = 0; highlighted = 0; actionError = null; actionNotice = null;
    dialogOpen = true;
    inputEl?.focus();
  }

  function changePage(next: number) {
    page = Math.max(0, Math.min(next, pageCount - 1));
    highlighted = 0;
    actionNotice = null;
    focusInput();
  }

  function setHighlight(next: number) {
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
    if (!dropdown && (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "k") {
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
    if (event.target !== (dropdown ? dropdown.input : inputEl) || event.metaKey || event.ctrlKey || event.altKey) return;
    if (!["ArrowDown", "ArrowUp", "Home", "End", "PageDown", "PageUp", "Enter"].includes(event.key)) return;
    event.preventDefault(); event.stopImmediatePropagation();
    if (event.key === "ArrowDown") setHighlight(Math.min(highlighted + 1, Math.max(0, filteredCommands.length - 1)));
    else if (event.key === "ArrowUp") setHighlight(Math.max(0, highlighted - 1));
    else if (event.key === "Home") setHighlight(0);
    else if (event.key === "End") setHighlight(Math.max(0, filteredCommands.length - 1));
    else if (event.key === "PageDown") changePage(page + 1);
    else if (event.key === "PageUp") changePage(page - 1);
    else void run(highlighted);
  }

  $effect(() => {
    if (openSignal > servedSignal) {
      servedSignal = openSignal;
      untrack(requestOpen);
    }
  });
  // Inline, each opening is a fresh session, as `requestOpen` is for the
  // dialog: a new epoch (a late action result from the last one is dropped),
  // the current frecency, the first page.
  $effect(() => {
    if (!dropdown?.open) return;
    untrack(() => {
      openEpoch += 1;
      history = readFrecency(storage());
      page = 0; highlighted = 0; actionError = null; actionNotice = null;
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

{#snippet modesNav()}
  <nav class="palette-modes" aria-label="Search mode">
    {#each PALETTE_MODES as entry}<button type="button" aria-pressed={mode === entry.mode} title={entry.hint} onclick={() => changeMode(entry.mode)}><span>{entry.label}</span><kbd>{entry.prefix}</kbd></button>{/each}
  </nav>
{/snippet}

<!-- Everything under the header, shared by the dialog and the inline card. -->
{#snippet cardBody()}
  <div class="palette-meta"><span>{mode === "commands" && !effectiveSearchText && history.size ? "Suggested & recent" : currentMode.label}</span><span id="{idp}-status" role="status" aria-live="polite">{resultSummary}</span></div>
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
    <div class="palette-notice" class:palette-warning={searchResult.failed} role="status">
      <p>{searchNote ?? historyNote}</p>
      {#if isRemoteSearch}
        <button type="button" class="gp-btn" onclick={() => retrySignal += 1} disabled={searchResult.loading}>Try search again</button>
      {/if}
      {#if mode === "workspace" || mode === "commits"}<button type="button" class="gp-btn" disabled={!repoPath} onclick={() => { showRepositoryPage(); repoStore.setActiveTab(mode === "workspace" ? "code" : "history", mode === "workspace" ? "map" : "graph"); close(); }}>Open {mode === "workspace" ? "Map" : "History"}</button>{/if}
    </div>
  {/if}
  <div bind:this={listEl} id={listboxId} class="palette-results scroll-py-8" use:scrollEdgeFade role="listbox" aria-label={currentMode.label} aria-busy={searchResult.loading || Boolean(pendingAction)}>
    {#if searchResult.loading && isRemoteSearch}
      <div class="palette-empty" role="status"><LoaderCircle size={22} class="palette-spinner" /><strong>Searching {currentMode.label.toLowerCase()}…</strong><span>Results will appear here.</span></div>
    {:else}
      {#each filteredCommands as cmd, i (cmd.id)}
        <button id={`${idp}-option-${i}`} type="button" role="option" aria-selected={i === highlighted} aria-disabled={Boolean(cmd.disabledReason) || Boolean(pendingAction)} aria-label={cmd.label} aria-describedby={`${idp}-description-${i}`}
          tabindex="-1" data-highlighted={i === highlighted ? "true" : "false"} class="palette-option" class:palette-disabled={Boolean(cmd.disabledReason)}
          onclick={() => void run(i)} onpointermove={() => setHighlight(i)}>
          <span class="palette-icon">{#if pendingAction === cmd.id}<LoaderCircle size={17} class="palette-spinner" />{:else if cmd.filePath}<LanguageLogo filePath={cmd.filePath} size={17} />{:else}<cmd.icon size={17} />{/if}</span>
          <span class="palette-copy"><span class="palette-label">{#each highlightMatches(cmd.label, effectiveSearchText) as part}{#if part.matched}<b>{part.text}</b>{:else}{part.text}{/if}{/each}</span><span class="palette-description" id={`${idp}-description-${i}`}>{cmd.badge ? (cmd.description ?? cmd.disabledReason ?? cmd.category) : (cmd.disabledReason ?? cmd.description ?? cmd.category)}</span></span>
          <span class="palette-trailing">{#if cmd.badge}<span class="gp-chip shrink-0" data-kind="label" data-tone="accent" data-palette-badge="">{cmd.badge}</span>{/if}{#if cmd.shortcut}<kbd class="gp-keycap">{shortcutTextLabel(cmd.shortcut, $hostPlatform.os)}</kbd>{:else}<span class="palette-category">{cmd.category}</span>{/if}{#if i === highlighted && !cmd.disabledReason}<ArrowRight size={13} />{/if}</span>
        </button>
      {/each}
      {#if filteredCommands.length === 0}
        <div class="palette-empty"><Search size={24} /><strong>{unavailable ? "Choose a repository to start" : !effectiveSearchText && (mode === "symbols" || mode === "workspace") ? "Start with a symbol name" : searchResult.failed ? "Search needs attention" : "No matching results"}</strong><span>{searchResult.failed ? "Use the recovery actions above to try again." : "Try another search or choose a mode above."}</span></div>
      {/if}
    {/if}
  </div>
  {#if actionError}<div role="alert" class="palette-notice palette-warning">{actionError}</div>{/if}
  {#if actionNotice}
    <div class="palette-feedback">
      <div role="status" aria-live="polite" class="gp-notice items-center" data-tone="info" data-palette-notice="">
        <Info size={14} class="shrink-0" style="color: var(--gp-notice-ink)" aria-hidden="true" />
        <span class="min-w-0 flex-1">{actionNotice}</span>
      </div>
    </div>
  {/if}
  <div id="{idp}-detail" class="palette-detail" title={activeCommand?.description ?? ""}>{pendingAction ? "Action in progress…" : activeCommand?.disabledReason ?? activeCommand?.description ?? currentMode.hint}</div>
  <footer class="palette-footer"><span><kbd>↑↓</kbd> Navigate <kbd>↵</kbd> {activeCommand?.keepOpen ? "Explore" : "Run"} <kbd>Esc</kbd> Close</span>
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
{:else if isOpen && popoutScope}
  <div role="dialog" aria-modal="true" aria-labelledby="command-palette-title" data-command-palette data-popout-palette tabindex="-1"
    onclick={event => { if (event.target === event.currentTarget) close(); }}
    onkeydown={event => event.stopPropagation()}
    in:fade={backdropFade()} out:fade={handingOff ? { duration: 0 } : backdropFadeOut()} class="gp-scrim palette-scrim bg-black/50" style="z-index: {LAYERS.MODAL}">
    <div use:trapFocus={{ initial: () => inputEl ?? null }} in:scale={cardScale()} out:scale={handingOff ? { duration: 0 } : cardScaleOut()} class="palette-card palette-popout-card gp-card bg-surface text-textPrimary border border-edgeStrong shadow-float">
      <h2 id="command-palette-title" class="sr-only">Window switcher and commands</h2>
      <div class="palette-popout-search">
        <Search size={18} class="text-textMuted shrink-0" />
        <input bind:this={inputEl} bind:value={dialogQuery} type="text" maxlength={MAX_QUERY_LENGTH} autocomplete="off" spellcheck="false"
          placeholder="Search open windows or window actions..." aria-label="Search open windows or window actions" role="combobox" aria-expanded="true" aria-autocomplete="list"
          aria-controls={listboxId} aria-activedescendant={activeCommand ? `${idp}-option-${highlighted}` : undefined} />
        {#if query}<button type="button" class="palette-clear" onclick={() => { dialogQuery = ""; inputEl?.focus(); }} aria-label="Clear search"><X size={14} /></button>{/if}
        <kbd class="gp-keycap shrink-0">Esc</kbd>
      </div>
      <div bind:this={listEl} id={listboxId} class="palette-results palette-popout-results scroll-py-6" use:scrollEdgeFade role="listbox" aria-label="Window commands" aria-busy={Boolean(pendingAction)}>
        {#each filteredCommands as cmd, i (cmd.id)}
          {#if i === 0 || filteredCommands[i - 1].category !== cmd.category}
            <div class="palette-group-heading" role="presentation">{cmd.category}</div>
          {/if}
          <button id={`${idp}-option-${i}`} type="button" role="option" aria-selected={i === highlighted} aria-disabled={Boolean(cmd.disabledReason) || Boolean(pendingAction)} aria-label={cmd.label} aria-describedby={`${idp}-description-${i}`}
            tabindex="-1" data-highlighted={i === highlighted ? "true" : "false"} class="palette-option" class:palette-disabled={Boolean(cmd.disabledReason)}
            onclick={() => void run(i)} onpointermove={() => setHighlight(i)}>
            <span class="palette-icon">{#if pendingAction === cmd.id}<LoaderCircle size={16} class="palette-spinner" />{:else}<cmd.icon size={16} />{/if}</span>
            <span class="palette-copy">
              <span class="palette-label">{#each highlightMatches(cmd.label, effectiveSearchText) as part}{#if part.matched}<b>{part.text}</b>{:else}{part.text}{/if}{/each}</span>
              {#if cmd.description && cmd.category === "Open Windows"}
                <span class="palette-description font-mono" id={`${idp}-description-${i}`}>{cmd.description}</span>
              {:else}
                <span class="sr-only" id={`${idp}-description-${i}`}>{cmd.disabledReason ?? cmd.description ?? cmd.category}</span>
              {/if}
            </span>
            <span class="palette-trailing">
              {#if cmd.badge}
                <span class="gp-chip shrink-0" data-kind="label" data-tone="accent" data-palette-badge="">{cmd.badge}</span>
              {:else if cmd.shortcut}
                <kbd class="gp-keycap">{shortcutTextLabel(cmd.shortcut, $hostPlatform.os)}</kbd>
              {:else if i === highlighted && !cmd.disabledReason}
                <kbd class="gp-keycap">Enter</kbd>
              {/if}
            </span>
          </button>
        {/each}
        {#if filteredCommands.length === 0}
          <div class="palette-empty"><Search size={22} /><strong>No matching windows or actions</strong><span>Try a different search query.</span></div>
        {/if}
      </div>
      {#if actionError}<div role="alert" class="palette-notice palette-warning">{actionError}</div>{/if}
      {#if actionNotice}
        <div class="palette-feedback">
          <div role="status" aria-live="polite" class="gp-notice items-center" data-tone="info" data-palette-notice="">
            <Info size={14} class="shrink-0" style="color: var(--gp-notice-ink)" aria-hidden="true" />
            <span class="min-w-0 flex-1">{actionNotice}</span>
          </div>
        </div>
      {/if}
      <footer class="palette-footer">
        <span><kbd>↑↓</kbd> Navigate <kbd>↵</kbd> Run <kbd>Esc</kbd> Close</span>
        <kbd>{platformChord("⌘K", "Ctrl+K", $hostPlatform.os)}</kbd>
      </footer>
    </div>
  </div>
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
  .palette-modes { display:flex; gap:3px; overflow-x:auto; padding-bottom:12px; }
  .palette-modes button { display:flex; align-items:center; gap:5px; padding:5px 7px; font-size:var(--text-micro); white-space:nowrap; border-radius: var(--gp-r-full); color:var(--color-textMuted); }
  .palette-modes button[aria-pressed="true"] { background:var(--mac-fill-surface-hover, rgb(var(--c-surface-hover))); color:var(--color-accent); }
  .palette-modes kbd { opacity:.65; font-size:var(--text-micro); }
  .palette-meta { justify-content:space-between; padding:10px 18px 7px; border-top:1px solid var(--color-border); font-size:var(--text-micro); color:var(--color-textMuted); }
  .palette-results { min-height:130px; max-height:390px; overflow-y:auto; overscroll-behavior:contain; padding:0 8px 8px; }
  .palette-option { display:flex; align-items:center; gap:11px; text-align:left; width:100%; padding:10px; border-radius: var(--gp-r-sm); color:var(--color-textPrimary); }
  .palette-option[data-highlighted="true"] { background:var(--mac-fill-surface-hover, rgb(var(--c-surface-hover))); box-shadow:inset 0 0 0 1px color-mix(in srgb,var(--color-accent) 24%, transparent); }
  .palette-icon { display:flex; align-items:center; justify-content:center; flex-shrink:0; width:29px; height:29px; border-radius: var(--gp-r-sm); background:var(--mac-fill-bg, rgb(var(--c-bg))); color:var(--color-textMuted); }
  .palette-option[data-highlighted="true"] .palette-icon { color:var(--color-accent); }
  .palette-copy { display:flex; flex:1; min-width:0; flex-direction:column; gap:3px; }
  .palette-label { font-size: var(--text-xs); overflow:hidden; white-space:nowrap; text-overflow:ellipsis; }
  .palette-label b { color:var(--color-accent); font-weight:600; }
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
  .palette-popout-card { width: min(560px, 100%); }
  .palette-popout-search { display:flex; align-items:center; gap:11px; padding:14px 16px; border-bottom:1px solid var(--color-border); }
  .palette-popout-search input { font-size: var(--text-sm); }
  .palette-popout-results { padding: 8px 10px 10px; max-height: 420px; }
  .palette-group-heading { padding: 10px 10px 5px; font-size: 11px; font-weight: 600; letter-spacing: 0.06em; text-transform: uppercase; color: var(--color-textMuted); }
  .palette-group-heading:first-child { padding-top: 4px; }
  .palette-card :global(.palette-spinner) { animation:palette-spin calc(var(--gp-dur-emphasis) * 2) linear infinite; }
  @keyframes palette-spin { to { transform:rotate(360deg); } }
  @media (prefers-reduced-motion:reduce) { .palette-card :global(.palette-spinner) { animation:none; } }
  @media (max-width:540px) { .palette-scrim { padding:16px 8px; } .palette-card { max-height:calc(100dvh - 32px); } .palette-category { display:none; } .palette-header { padding:12px 12px 0; } .palette-results { max-height:none; } }
</style>
