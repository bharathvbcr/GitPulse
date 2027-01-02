<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" module>
  // Module scope so LazyView and LazyMount see one stable loader. Blame is the
  // editor's other lens and the diff pane is another kind of tab; both stay out
  // of the Code chunk until they are used.
  const loadBlame = () => import("../BlameViewer.svelte");
  const loadDiffPane = () => import("./EditorDiffPane.svelte");
  const loadHistoryPanel = () => import("./FileHistoryPanel.svelte");

  /** The tab being dragged. A drop target may read this during `dragover`, when the transfer's own data is hidden. */
  let dragged = $state<{ groupId: string; key: string } | null>(null);
</script>

<script lang="ts">
  import { tick, untrack, type Snippet } from "svelte";
  import FileText from "@lucide/svelte/icons/file-text";
  import Copy from "@lucide/svelte/icons/copy";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import FileCode2 from "@lucide/svelte/icons/file-code-2";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Columns2 from "@lucide/svelte/icons/columns-2";
  import Ellipsis from "@lucide/svelte/icons/ellipsis";
  import GitCompare from "@lucide/svelte/icons/git-compare";
  import X from "@lucide/svelte/icons/x";
  import Layers from "@lucide/svelte/icons/layers";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import { explorerLens } from "../../files/explorerLens";
  import { documentConflict, documentIn, openDocuments } from "../../files/openDocuments";
  import { overwriteNote } from "../../files/overwriteNote";
  import { classifyFileChange, statusBadgeClass, statusBadgeLabel } from "../../files/fileStatus";
  import { activeEditorTab, editorTabKey, type EditorTab } from "../../files/editorTabs";
  import {
    canSplitEditor,
    editorGroupHolder,
    editorTabMenuItems,
    MAX_EDITOR_GROUPS,
    type EditorGroup,
    type EditorGroupActions,
    type EditorGroupsState,
    type EditorTabAction,
    type EditorTabMenuItem,
  } from "../../files/editorGroups";
  import { getFileHistory } from "../../files/history/client";
  import { historyPanels, setHistoryPanel } from "../../files/history/panels";
  import { createFileHistorySession, type FileHistorySession, type FileHistoryState } from "../../files/history/session";
  import { requestReveal, revealIsFor, revealRequest } from "../../files/revealRequests";
  import type { FileBlob } from "../../files/types";
  import { invoke } from "../../ipc/invoke";
  import type { FileStatus } from "../../repos/storeTypes";
  import { currentHeadTip } from "../../stores/headTip";
  import { currentRepoPath } from "../../stores/repoStore";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { restoreFocusTo, type PopoverAnchor } from "../../ui/popover";
  import { focusTabAt, handleTablistKeydown } from "../../dom/tablist";
  import { observeOverflow } from "../../dom/overflowHint";
  import { ownScroll } from "../../dom/ownedScroll";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import EmptyState from "../EmptyState.svelte";
  import LanguageLogo from "../LanguageLogo.svelte";
  import LazyMount from "../LazyMount.svelte";
  import LazyView from "../LazyView.svelte";
  import ScrollCue from "../ScrollCue.svelte";
  import EditorConflictBanner from "./EditorConflictBanner.svelte";
  import EditorGoneBanner from "./EditorGoneBanner.svelte";
  import EditorTabMenu from "./EditorTabMenu.svelte";
  import FileHistoryMenu from "./FileHistoryMenu.svelte";
  import MediaViewer from "./MediaViewer.svelte";

  /**
   * One editor group: its tab strip, the path bar of the tab it shows, and that
   * tab's content. It reads the open file from the shared store, so the same
   * file in two groups is one document with one draft; everything it changes
   * goes through `actions`, which the Code page owns.
   */
  let {
    group,
    groups,
    repoPath,
    isBrowseFolder,
    statusByPath,
    diffRevision,
    canReopen,
    hiddenGroups = 0,
    actions,
    leading,
    trailing,
  }: {
    group: EditorGroup;
    /** All groups, this one included: what the tab menu offers depends on them. */
    groups: EditorGroupsState;
    /** The checkout (or browsed folder) the tabs belong to. */
    repoPath: string | null;
    isBrowseFolder: boolean;
    statusByPath: ReadonlyMap<string, FileStatus>;
    /** Changes whenever an open diff should be read again. */
    diffRevision: unknown;
    canReopen: boolean;
    /** Groups the pane has no room for right now. */
    hiddenGroups?: number;
    actions: EditorGroupActions;
    /** The page's own controls at either end of the strip. */
    leading?: Snippet;
    trailing?: Snippet;
  } = $props();

  let root: HTMLDivElement | undefined = $state();
  let tabStrip: HTMLDivElement | undefined = $state();
  let pathStrip: HTMLElement | undefined = $state();
  let overflowing = $state(false);
  let menu = $state<{ kind: "tab" | "list"; key: string; anchor: PopoverAnchor; opener: HTMLElement | null } | null>(null);
  /** Where a dragged tab would land in this strip; `"body"` over the content. */
  let dropAt = $state<number | "body" | null>(null);

  const paneId = $derived(`gitpulse-editor-pane-${group.id}`);
  const isActiveGroup = $derived(groups.activeId === group.id);
  const position = $derived(groups.groups.findIndex((entry) => entry.id === group.id) + 1);
  const groupLabel = $derived(groups.groups.length > 1 ? `, group ${position} of ${groups.groups.length}` : "");
  const openTabs = $derived(group.tabs.tabs);
  const activeTab = $derived(activeEditorTab(group.tabs));
  const activePath = $derived(activeTab?.path ?? null);
  const showsDiff = $derived(activeTab?.kind === "diff");
  /** The open file's document: its text, its one draft, and a refused save's conflict. */
  const activeDoc = $derived(showsDiff ? undefined : documentIn($openDocuments, repoPath, activePath));
  /**
   * A reload of the open file (a status change, an agent edit, a refused save)
   * swaps the blob in place, so the viewer keeps its scroll, selection, find
   * bar and view mode; only a different file, or a different repository's file
   * of the same name (its own document), shows the placeholder.
   */
  const activeBlob = $derived(activeDoc?.blob ?? null);
  const activeDraft = $derived(activeDoc?.draft ?? undefined);
  /**
   * Set while the open file's draft was made from a version of it that is no
   * longer on disk: a save was refused, or the blob that reloaded carries a
   * different base than the draft. `actual` is the version Overwrite saves over.
   */
  const activeConflict = $derived(documentConflict(activeDoc));
  const pathSegments = $derived(activePath ? activePath.split("/") : []);
  const activeKind = $derived(kindOf(activePath));
  // Blame reads the page's one selected file, which is the active group's, so
  // the other groups keep showing their editor.
  const showsBlame = $derived(isActiveGroup && !showsDiff && $explorerLens.lens === "blame" && activePath !== null);
  /**
   * Go-to-line requests from outside mean the active group. Another group
   * showing the same file listens under its own name, so it cannot take them.
   */
  const revealScope = $derived(isActiveGroup ? null : editorGroupHolder(group.id));

  // --- the open file's history --------------------------------------------
  // The panel stays open from file to file; what it shows is one file's, and
  // goes with it. A browsed folder has no history, and a diff tab is not a file.
  const HISTORY_BESIDE_MIN_WIDTH = 760;
  let bodyWidth = $state(0);
  let currentHost: HTMLDivElement | undefined = $state();
  /** The history list takes the keyboard when it next can. */
  let historyTakesFocus = $state(false);
  let session = $state.raw<FileHistorySession | null>(null);
  let history = $state.raw<FileHistoryState | null>(null);
  let sessionFor = $state.raw<string | null>(null);
  /** Asked for before the panel had opened. */
  let queued: ((opened: FileHistorySession) => void) | null = null;
  const historyFile = $derived(!isBrowseFolder && !showsDiff && repoPath && activePath ? `${repoPath}\u0000${activePath}` : null);
  const historyOpen = $derived($historyPanels.has(group.id));
  const historyBelow = $derived(bodyWidth > 0 && bodyWidth < HISTORY_BESIDE_MIN_WIDTH);
  const showsVersion = $derived(session !== null && sessionFor === historyFile && history !== null && history.selected !== null);

  $effect(() => {
    const file = historyOpen ? historyFile : null;
    if (!file) return;
    const [repo, path] = untrack(() => [repoPath as string, activePath as string]);
    const opened = createFileHistorySession(
      path,
      {
        page: ({ path: at, ...options }) => getFileHistory(repo, at, options),
        blob: (filePath, commitId) => invoke<FileBlob>("cmd_get_file_blob", { repoPath: repo, filePath, commitId, withDigest: false }),
      },
      { head: untrack(() => $currentHeadTip) },
    );
    const stop = opened.subscribe((state) => { history = state; });
    sessionFor = file;
    session = opened;
    const ask = queued;
    queued = null;
    ask?.(opened);
    return () => {
      stop();
      opened.dispose();
      session = null;
      history = null;
      sessionFor = null;
    };
  });

  $effect(() => {
    const head = $currentHeadTip;
    session?.setHead(head);
  });

  // A line of the open file asked for from outside (a search hit, a terminal
  // link) is a line of the file as it is now.
  $effect(() => revealRequest.subscribe((request) => {
    if (untrack(() => showsVersion) && activePath && revealIsFor(request, activePath, revealScope)) session?.backToCurrent();
  }));

  function withHistory(ask: (opened: FileHistorySession) => void) {
    if (!historyFile) return;
    if (session && sessionFor === historyFile) return ask(session);
    queued = ask;
    setHistoryPanel(group.id, true);
  }

  function setHistoryOpen(open: boolean, byKeyboard = false) {
    historyTakesFocus = open && byKeyboard;
    queued = null;
    setHistoryPanel(group.id, open);
  }

  function closeHistory(refocus: boolean) {
    setHistoryOpen(false);
    if (refocus) void tick().then(() => restoreFocusTo(root?.querySelector<HTMLElement>("[data-file-history-toggle]")));
  }

  /** The page's shortcuts, which act on the active group. False when there is no file with a history here. */
  export function toggleHistory(): boolean {
    if (!historyFile) return false;
    if (historyOpen) closeHistory(true);
    else setHistoryOpen(true, true);
    return true;
  }

  export function stepHistory(delta: 1 | -1): boolean {
    if (!historyFile) return false;
    withHistory((opened) => void opened.step(delta));
    return true;
  }

  /** The margin's "Show file before this change". */
  function openRevision(commitId: string, path: string, focusList = false) {
    if (focusList) historyTakesFocus = true;
    withHistory((opened) => void opened.openAt(commitId, path));
  }

  function openCurrentLine(line: number | null) {
    session?.backToCurrent();
    if (line !== null && activePath) requestReveal(activePath, line, null, Date.now(), revealScope);
  }

  function kindOf(path: string | null) {
    return path === null || isBrowseFolder ? "clean" : classifyFileChange(statusByPath.get(path));
  }

  function isTabDirty(tab: EditorTab): boolean {
    return tab.kind !== "diff" && documentIn($openDocuments, repoPath, tab.path)?.draft != null;
  }

  const menuItems = $derived.by((): EditorTabMenuItem[] => {
    if (!menu) return [];
    if (menu.kind === "list") {
      return openTabs.map((tab) => ({
        id: editorTabKey(tab),
        label: tab.kind === "diff" ? `${tab.name} (changes)` : tab.name,
        hint: [isTabDirty(tab) ? "Unsaved" : "", tab.path.split("/").slice(0, -1).join("/")].filter(Boolean).join(" · "),
        checked: editorTabKey(tab) === group.tabs.active,
      }));
    }
    const key = menu.key;
    const path = openTabs.find((tab) => editorTabKey(tab) === key)?.path ?? null;
    return editorTabMenuItems({
      state: groups,
      groupId: group.id,
      key,
      isDirty: (candidate) => documentIn($openDocuments, repoPath, candidate)?.draft != null,
      hasChanges: kindOf(path) !== "clean",
      browsing: isBrowseFolder,
      canReopen,
      hints: {
        "split-right": shortcutTextLabel("⌘\\", $hostPlatform.os),
        reopen: shortcutTextLabel("⌥⇧T", $hostPlatform.os),
      },
    });
  });

  // A menu of a tab that has since closed names nothing.
  const menuIsStale = $derived(menu?.kind === "tab" && menuItems.length === 0);
  $effect(() => {
    if (menuIsStale) menu = null;
  });

  $effect(() => {
    const strip = tabStrip;
    if (!strip) {
      overflowing = false;
      return;
    }
    return observeOverflow(strip, "x", (hint) => {
      overflowing = hint.canScroll;
    });
  });

  // The shown tab is brought into the strip's view when it changes, not on
  // every update: the strip may have been scrolled to look at others.
  const activeKey = $derived(group.tabs.active);
  $effect(() => {
    if (activeKey === null) return;
    tabStrip?.querySelector('[role="tab"][aria-selected="true"]')?.scrollIntoView({ block: "nearest", inline: "nearest" });
  });

  function openTabMenu(event: MouseEvent | KeyboardEvent, key: string) {
    event.preventDefault();
    event.stopPropagation();
    const target = event.currentTarget as HTMLElement;
    const byPointer = event instanceof MouseEvent && event.type === "contextmenu" && event.clientX > 0;
    menu = {
      kind: "tab",
      key,
      anchor: byPointer
        ? { kind: "point", x: event.clientX, y: event.clientY }
        : { kind: "element", element: target, gap: 4 },
      opener: target,
    };
  }

  function toggleList(event: MouseEvent) {
    const target = event.currentTarget as HTMLElement;
    menu = menu?.kind === "list" ? null : { kind: "list", key: "", anchor: { kind: "element", element: target, gap: 4, align: "end" }, opener: target };
  }

  function runMenu(id: string) {
    const open = menu;
    menu = null;
    if (!open) return;
    if (open.kind === "list") actions.activate(group.id, id);
    else actions.run(group.id, id as EditorTabAction, open.key);
    // Onto the tab now shown, which a split or a move may have put in another
    // group. A close may ask first, so the page places focus after it.
    if (id.startsWith("close")) return;
    void tick().then(() =>
      restoreFocusTo(document.querySelector<HTMLElement>('[data-editor-group][data-active-group="true"] [role="tab"][aria-selected="true"]')),
    );
  }

  function handleTabKeydown(event: KeyboardEvent, tab: EditorTab, index: number) {
    const key = editorTabKey(tab);
    if (event.target !== event.currentTarget) return;
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      actions.activate(group.id, key);
    } else if (event.key === "Delete" && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey) {
      event.preventDefault();
      actions.run(group.id, "close", key);
    } else if (event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey)) {
      openTabMenu(event, key);
    } else if (event.altKey && event.shiftKey && (event.key === "ArrowLeft" || event.key === "ArrowRight")) {
      // The keyboard's drag: along the strip, and past its end into the next group.
      event.preventDefault();
      event.stopPropagation();
      moveByKey(key, index, event.key === "ArrowRight" ? 1 : -1);
    }
  }

  function moveByKey(key: string, index: number, delta: 1 | -1) {
    const target = index + delta;
    if (target >= 0 && target < openTabs.length) {
      actions.move(group.id, key, group.id, delta > 0 ? index + 2 : index - 1);
      return;
    }
    const neighbour = groups.groups[position - 1 + delta];
    if (neighbour) actions.move(group.id, key, neighbour.id, delta > 0 ? 0 : neighbour.tabs.tabs.length);
  }

  /**
   * Arrow keys walk the tab strip, as `role="tab"` implies, and selection
   * follows focus, as it does in the view and section switchers: the tab a
   * keyboard user has arrowed onto is the one that is open.
   */
  function handleTabStripKeydown(e: KeyboardEvent) {
    if (e.altKey || e.metaKey || e.ctrlKey) return;
    const current = openTabs.findIndex((tab) => editorTabKey(tab) === group.tabs.active);
    const move = handleTablistKeydown(e.key, current, openTabs.length);
    if (!move) return;
    e.preventDefault();
    const target = openTabs[move.index];
    if (!target) return;
    actions.activate(group.id, editorTabKey(target));
    focusTabAt(tabStrip, move.index);
  }

  function startDrag(event: DragEvent, tab: EditorTab) {
    const key = editorTabKey(tab);
    dragged = { groupId: group.id, key };
    if (!event.dataTransfer) return;
    event.dataTransfer.effectAllowed = "copyMove";
    // The payload the file tree drags, so a tab can be dropped on a terminal or a chat too.
    if (repoPath) event.dataTransfer.setData("application/x-waylode-filepath", `${repoPath.replace(/[/\\]$/, "")}/${tab.path}`);
    event.dataTransfer.setData("text/plain", tab.path);
  }

  function gapAt(clientX: number): number {
    const tabs = [...(tabStrip?.querySelectorAll<HTMLElement>('[role="tab"]') ?? [])];
    const after = tabs.findIndex((tab) => {
      const box = tab.getBoundingClientRect();
      return clientX < box.left + box.width / 2;
    });
    return after < 0 ? tabs.length : after;
  }

  function dragOverStrip(event: DragEvent) {
    if (!dragged) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
    dropAt = gapAt(event.clientX);
  }

  function dragOverBody(event: DragEvent) {
    // Dropping a tab on the content of its own group would do nothing.
    if (!dragged || dragged.groupId === group.id) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
    dropAt = "body";
  }

  function leaveDrop(event: DragEvent) {
    const into = event.relatedTarget;
    if (into instanceof Node && (event.currentTarget as HTMLElement).contains(into)) return;
    dropAt = null;
  }

  function drop(event: DragEvent) {
    const source = dragged;
    const at = dropAt;
    dragged = null;
    dropAt = null;
    if (!source || at === null) return;
    event.preventDefault();
    actions.move(source.groupId, source.key, group.id, at === "body" ? openTabs.length : at);
  }

  let pressedWhileActive: boolean | null = null;
</script>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<!-- Justified: the handlers only note which group the pointer or focus is in; every control inside is reachable itself. -->
<div
  bind:this={root}
  class="relative flex h-full min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background"
  data-editor-group={group.id}
  data-active-group={isActiveGroup}
  onpointerdown={() => actions.focus(group.id)}
  onfocusin={() => actions.focus(group.id)}
>
  <!--
    Tab strip. Tabs are one tab stop, not one per file: `tabindex` roves to the
    active tab and Left/Right/Home/End move between them, which is what
    `role="tab"` already promised a keyboard user. It sits on the page's
    ground, like the window's header rows: no band fill and no edge line.
  -->
  <div class="flex items-center px-1.5 shrink-0 h-9 gap-1.5" data-editor-group-bar>
    {@render leading?.()}

    {#if openTabs.length === 0}
      <span class="text-xs text-faint italic pl-1 flex-1">No open files</span>
    {:else}
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <!-- Justified: the strip only takes a dragged tab; Alt+Shift+Left and Right on a tab move it from the keyboard. -->
      <div class="relative min-w-0 flex-1 h-full" ondragover={dragOverStrip} ondragleave={leaveDrop} ondrop={drop}>
      <!-- The strip listens for the arrow keys but is not itself a tab stop:
           the roving tabindex on the tabs is what the user lands on. -->
      <div
        bind:this={tabStrip}
        {@attach (el: HTMLDivElement) => ownScroll(el, "x")}
        class="flex items-stretch gap-1 min-w-0 h-full overflow-x-auto gp-header-scroll py-1"
        role="tablist"
        aria-label="Open files{groupLabel}"
        tabindex="-1"
        onkeydown={handleTabStripKeydown}
      >
        {#each openTabs as tab, index (editorTabKey(tab))}
          {@const key = editorTabKey(tab)}
          {@const isActive = key === group.tabs.active}
          {@const isDiff = tab.kind === "diff"}
          {@const tabDirty = isTabDirty(tab)}
          {@const tabKind = kindOf(tab.path)}
          <!-- The Close beside the tab is the pointer's way, and Delete the keyboard's.
               It sits outside the tab, because a tab's content is announced as
               text and a button inside it is never reached. -->
          <div
            role="presentation"
            onmousedown={(e) => { if (e.button === 1) e.preventDefault(); }}
            onauxclick={(e) => {
              if (e.button !== 1) return;
              e.preventDefault();
              actions.run(group.id, "close", key);
            }}
            class="relative pr-2 flex items-stretch gap-1.5 rounded-lg text-xs transition-colors shrink-0 max-w-[190px] group {isActive
              ? isActiveGroup
                ? 'bg-background text-textPrimary font-semibold shadow-card'
                : 'bg-surfaceHover/60 text-textMuted'
              : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary'} {tab.preview ? 'italic' : ''}"
          >
            {#if dropAt === index}
              <span class="absolute inset-y-0 -left-0.5 w-0.5 rounded-full bg-accent" aria-hidden="true" data-editor-drop-mark></span>
            {:else if dropAt === openTabs.length && index === openTabs.length - 1}
              <span class="absolute inset-y-0 -right-0.5 w-0.5 rounded-full bg-accent" aria-hidden="true" data-editor-drop-mark></span>
            {/if}
            <button
              type="button"
              role="tab"
              data-editor-tab={tab.path}
              data-editor-tab-kind={isDiff ? "diff" : "file"}
              tabindex={isActive ? 0 : -1}
              aria-selected={isActive}
              aria-controls={paneId}
              aria-keyshortcuts="Delete"
              draggable="true"
              ondragstart={(e) => startDrag(e, tab)}
              ondragend={() => { dragged = null; dropAt = null; }}
              onclick={() => actions.activate(group.id, key)}
              ondblclick={() => actions.pin(group.id, key)}
              oncontextmenu={(e) => openTabMenu(e, key)}
              onkeydown={(e) => handleTabKeydown(e, tab, index)}
              class="pl-2 min-w-0 flex items-center gap-1.5 rounded-lg cursor-pointer"
              title={isDiff
                ? `Uncommitted changes to ${tab.path}`
                : tabDirty
                  ? `${tab.path} — Unsaved changes`
                  : tab.preview ? `${tab.path} (preview — double-click to pin)` : tab.path}
            >
              {#if isDiff}
                <GitCompare size={13} class="shrink-0 text-info" aria-hidden="true" />
              {:else}
                <LanguageLogo filePath={tab.path} size={13} class="shrink-0" />
              {/if}
              <span class="truncate">{tab.name}</span>
              {#if isDiff}
                <span class="shrink-0 text-micro font-normal text-faint">changes</span>
              {:else if tabDirty}
                <span
                  class="w-1.5 h-1.5 rounded-full bg-warn not-italic shrink-0"
                  title="Unsaved changes"
                  aria-label="Unsaved changes"
                ></span>
              {:else if tabKind !== "clean"}
                <span
                  class="w-1.5 h-1.5 rounded-full bg-accent not-italic shrink-0"
                  title={statusBadgeLabel(tabKind, true)}
                  aria-label={statusBadgeLabel(tabKind, true)}
                ></span>
              {/if}
            </button>
            <button
              type="button"
              tabindex="-1"
              onclick={() => actions.run(group.id, "close", key)}
              oncontextmenu={(e) => openTabMenu(e, key)}
              class="self-center opacity-0 group-hover:opacity-100 p-0.5 rounded hover:bg-surfaceHover text-textMuted hover:text-danger transition-opacity shrink-0"
              aria-label={`Close ${tab.name}${isDiff ? " changes" : ""}`}
              title="Close tab"
            >
              <X size={11} />
            </button>
          </div>
        {/each}
      </div>
      <ScrollCue target={tabStrip} axis="x" />
      </div>
    {/if}

    <div class="flex items-center gap-1 shrink-0">
      {#if hiddenGroups > 0}
        <button
          type="button"
          class="gp-btn px-1.5! text-micro"
          data-size="sm"
          data-editor-group-switch
          onclick={() => actions.focus(groups.groups[position % groups.groups.length].id)}
          title="There is no room for every group side by side. Show the next one"
          aria-label="Group {position} of {groups.groups.length}. Show the next group"
        >{position} of {groups.groups.length}</button>
      {/if}
      {#if openTabs.length > 0 && activeTab}
        {#if overflowing}
          <button
            type="button"
            class="gp-icon-btn text-textMuted hover:text-textPrimary"
            data-size="sm"
            data-editor-tab-menu-trigger
            data-editor-tab-list
            aria-haspopup="menu"
            aria-expanded={menu?.kind === "list"}
            aria-label="Show all open tabs"
            title="Show all {openTabs.length} open tabs"
            onclick={toggleList}
          ><ChevronDown size={13} /></button>
        {/if}
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          data-editor-split
          disabled={!canSplitEditor(groups)}
          aria-label="Split editor right"
          title={canSplitEditor(groups)
            ? `Split editor right (${shortcutTextLabel("⌘\\", $hostPlatform.os)})`
            : `The editor has ${MAX_EDITOR_GROUPS} groups, the most it can show`}
          onclick={() => actions.run(group.id, "split-right", editorTabKey(activeTab))}
        ><Columns2 size={13} /></button>
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          data-editor-tab-menu-trigger
          data-editor-tab-more
          aria-haspopup="menu"
          aria-expanded={menu?.kind === "tab"}
          aria-label="More actions for the open tab"
          title="Close, pin, move and send actions"
          onclick={(e) => { if (menu) menu = null; else openTabMenu(e, editorTabKey(activeTab)); }}
        ><Ellipsis size={13} /></button>
      {/if}
      {@render trailing?.()}
    </div>
  </div>

  {#if activePath}
    <!--
      Subject line. Each folder segment reveals that folder in the Explorer,
      which is the question a breadcrumb exists to answer: "where is this?".
    -->
    <div class="flex items-center justify-between gap-2 px-2.5 py-1 gp-section-edge shrink-0 text-xs" data-file-path-strip>
      <div class="relative min-w-0 flex-1">
      <nav
        bind:this={pathStrip}
        class="gp-header-scroll text-meta text-textMuted font-mono"
        aria-label="Path to the open file"
      >
        <div class="flex items-center gap-0.5 min-w-max py-0.5">
        {#each pathSegments as seg, idx}
          {#if idx > 0}
            <ChevronRight size={10} class="shrink-0 text-faint" aria-hidden="true" />
          {/if}
          {#if idx === pathSegments.length - 1}
            <span class="text-textPrimary font-semibold select-text">{seg}</span>
          {:else}
            {@const dir = pathSegments.slice(0, idx + 1).join("/")}
            <button
              type="button"
              onclick={() => actions.revealDirectory(dir)}
              title="Reveal {dir}/ in the Explorer"
              class="shrink-0 rounded px-1 py-0.5 hover:bg-surfaceHover hover:text-textPrimary transition-colors"
            >{seg}</button>
          {/if}
        {/each}

        {#if activeKind !== "clean"}
          <span class="ml-1.5 shrink-0 px-1.5 py-0.2 text-micro font-semibold rounded {statusBadgeClass(activeKind)}">
            {statusBadgeLabel(activeKind, true)}
          </span>
        {/if}
        {#if activeDraft}
          <span class="ml-1.5 shrink-0 text-micro font-semibold text-warn">Unsaved</span>
        {/if}
        </div>
      </nav>
      <ScrollCue target={pathStrip} axis="x" />
      </div>

      <div class="flex items-center gap-1 shrink-0">
        <button
          type="button"
          onclick={() => actions.run(group.id, "copy-path", group.tabs.active ?? "")}
          class="gp-icon-btn text-textMuted hover:text-textPrimary" data-size="sm"
          aria-label="Copy relative path"
          title="Copy relative path"
        >
          <Copy size={12} />
        </button>

        {#if isBrowseFolder}
        {#if activeDoc?.readOnly ?? true}
        <span class="px-1.5 py-0.5 rounded bg-surface border border-edge text-micro text-textMuted" data-testid="file-viewer-readonly-badge">
          Read-only folder
        </span>
        {/if}
        {:else if !showsDiff}
        <button
          type="button"
          onclick={() => actions.openInEditor(activePath)}
          class="gp-btn px-1.5! text-micro flex items-center gap-1 text-textMuted hover:text-textPrimary"
          data-size="sm"
          data-testid="file-open-in-editor"
          aria-label="Open in preferred editor"
          title="Open in preferred editor (O)"
        >
          <FileCode2 size={11} />
          <span class="hidden md:inline">Editor</span>
        </button>

        <button
          type="button"
          onclick={() => actions.openInDefaultApp(activePath)}
          class="gp-icon-btn text-textMuted hover:text-textPrimary" data-size="sm"
          aria-label="Open in default application"
          title="Open in Default Application"
        >
          <ExternalLink size={12} />
        </button>

        <div class="h-3.5 w-1 rounded-full bg-border/50 shrink-0" aria-hidden="true"></div>

        {#if activeKind !== "clean"}
          <!-- The uncommitted change, in a tab beside this one. Diff is the History page's view of it. -->
          <button
            type="button"
            onclick={() => actions.run(group.id, "open-changes", activePath)}
            class="gp-icon-btn text-info" data-size="sm"
            data-editor-open-changes
            aria-label="Open changes"
            title="Open this file's uncommitted changes in a tab"
          >
            <GitCompare size={12} />
          </button>
        {/if}

        <button
          type="button"
          onclick={() => actions.inspectInDiff(activePath)}
          class="gp-btn px-1.5! text-micro flex items-center gap-1 text-info" data-size="sm"
          title="View in Diff Tab"
        >
          <Layers size={11} />
          <span>Diff</span>
        </button>

        <!-- Diff is this file's uncommitted change; History is the way back
             through the commits before it, beside the editor. -->
        <FileHistoryMenu
          repoPath={$currentRepoPath}
          path={activePath}
          open={historyOpen}
          onToggle={(byKeyboard) => setHistoryOpen(!historyOpen, byKeyboard)}
        />

        <!-- A toggle, not a destination: the open file reads as its blame
             in place, and the tabs, tree and selection stay where they are.
             Pressing it in another group makes that group active first, so
             what it was before the press decides what the press means. -->
        <button
          type="button"
          onpointerdown={() => { pressedWhileActive = isActiveGroup; }}
          onclick={() => {
            // Over an old version it means the blame of the file as it is now.
            const underneath = showsVersion && showsBlame;
            session?.backToCurrent();
            if (!underneath) actions.toggleBlame(group.id, pressedWhileActive ?? isActiveGroup);
            pressedWhileActive = null;
          }}
          aria-pressed={showsBlame && !showsVersion}
          data-blame-lens
          class="gp-btn px-1.5! text-micro flex items-center gap-1 {showsBlame && !showsVersion ? 'text-accent bg-accent/15 border-accent!' : 'text-accent'}" data-size="sm"
          title={showsBlame && !showsVersion ? "Back to the editor" : "Show Git blame for this file. For a slim strip beside the code instead, choose Margin in the status bar."}
        >
          <GitCommit size={11} />
          <span>Blame</span>
        </button>
        {/if}
      </div>
    </div>
  {/if}

  <!-- The panel the open-file tabs control. -->
  <div
    id={paneId}
    role="tabpanel"
    tabindex="-1"
    aria-label={activePath ? `${showsDiff ? "Changes to " : ""}${activePath}${groupLabel}` : `Editor${groupLabel}`}
    class="flex-1 flex flex-col min-w-0 min-h-0 bg-background overflow-hidden relative focus:outline-hidden"
    ondragover={dragOverBody}
    ondragleave={leaveDrop}
    ondrop={drop}
  >
    <div class="relative flex min-h-0 min-w-0 flex-1 {historyBelow ? 'flex-col' : ''}" bind:clientWidth={bodyWidth}>
    <!-- Kept mounted under an old version, so its draft, undo and place wait untouched. -->
    <div
      bind:this={currentHost}
      class="flex min-h-0 min-w-0 flex-col {showsVersion ? 'invisible absolute inset-0' : 'relative flex-1'}"
      inert={showsVersion}
      data-editor-current
    >
    {#if showsDiff && activePath && repoPath}
      <LazyMount
        load={loadDiffPane}
        name="The diff view"
        props={{
          repoPath,
          path: activePath,
          active: isActiveGroup,
          revision: diffRevision,
          onOpenLine: (line: number | null) => actions.openFileAt(activePath, line),
        }}
      />
    {:else if showsBlame}
      <!-- Blame reads the same selection the tabs drive, so it follows
           the active tab. It does not wait for the editor's read. -->
      <LazyView load={loadBlame} name="Blame" />
    {:else if activeDoc?.loading && !activeBlob}
      <div class="flex-1 flex flex-col items-center justify-center text-textMuted text-xs gap-2">
        <span>Loading file contents…</span>
      </div>
    {:else if activeDoc?.error && !(activeDraft && activeBlob)}
      <div role="alert" class="flex-1 flex flex-col items-center justify-center text-danger text-xs p-6 text-center">
        <ShieldAlert size={28} class="mb-2 text-danger" />
        <span class="font-semibold text-sm text-danger mb-1">Couldn't read this file.</span>
        <span class="max-w-md font-mono text-meta">{activeDoc.error}</span>
      </div>
    {:else if activeBlob && activePath}
      {#if activeDoc?.error && activeDraft && repoPath}
        <EditorGoneBanner
          repo={repoPath}
          path={activePath}
          error={activeDoc.error}
          draft={activeDraft.content}
          canSaveAs={!isBrowseFolder}
          onSaved={(as) => actions.openFileAt(as, null)}
        />
      {:else if activeConflict && activeDraft}
        <EditorConflictBanner
          path={activePath}
          unbased={activeConflict.actual === null}
          overwriteNote={overwriteNote(activeBlob)}
          disk={activeBlob.text ?? ""}
          draft={activeDraft.content}
          onReload={() => void actions.reloadFromDisk(activePath)}
          onOverwrite={() => void actions.overwrite(activePath)}
        />
      {/if}
      <MediaViewer
        filePath={activePath}
        blob={activeBlob}
        repoPath={repoPath}
        readOnly={isBrowseFolder && (activeDoc?.readOnly ?? true)}
        folderMode={isBrowseFolder}
        draftContent={activeDraft?.content ?? null}
        dirty={activeDraft !== undefined}
        {revealScope}
        onSave={(newContent) => actions.save(activePath, newContent)}
        onDraftChange={(newContent, sourceContent) =>
          actions.draftChange(activePath, newContent, sourceContent)}
        onRequestDiscard={() => actions.requestDiscard(activePath)}
        onSendSelectionToAgent={(text, checkout) => void sendToAgentFromPage(text, checkout)}
        onOpenLinkedFile={actions.openLinkedFile}
        onOpenRevision={isBrowseFolder ? undefined : openRevision}
      />
    {:else}
      <EmptyState
        icon={FileText}
        title="No file opened"
        hint={$explorerLens.lens === "blame"
          ? "Blame is on: the file you open shows its line authorship and code age."
          : "Single-click previews a file; double-click pins it. Filter the tree with globs, /regex/, or ~fuzzy."}
      />
    {/if}
    </div>
    {#if session && sessionFor === historyFile && activePath && repoPath}
      <LazyMount
        load={loadHistoryPanel}
        name="The file's history"
        props={{
          session,
          repoPath,
          path: activePath,
          active: isActiveGroup,
          narrow: historyBelow,
          uncommitted: activeKind !== "clean" || activeDraft !== undefined,
          unsaved: activeDraft !== undefined,
          currentText: activeDraft?.content ?? (activeBlob && !activeBlob.is_binary ? (activeBlob.text ?? null) : null),
          currentHost,
          revealScope: `${editorGroupHolder(group.id)}:history`,
          focusList: historyTakesFocus,
          onListFocused: () => (historyTakesFocus = false),
          onOpenChanges: () => actions.run(group.id, "open-changes", group.tabs.active ?? ""),
          onOpenCurrentLine: openCurrentLine,
          onClose: closeHistory,
        }}
      />
    {/if}
    </div>
    {#if dropAt === "body"}
      <div class="pointer-events-none absolute inset-1 rounded-lg bg-accent/10 ring-2 ring-inset ring-accent/60" aria-hidden="true" data-editor-drop-mark></div>
    {/if}
  </div>
</div>

{#if menu && menuItems.length > 0}
  <EditorTabMenu
    items={menuItems}
    anchor={menu.anchor}
    opener={menu.opener}
    label={menu.kind === "list" ? "Open tabs" : "Tab actions"}
    onAction={runMenu}
    onClose={() => { menu = null; }}
  />
{/if}
