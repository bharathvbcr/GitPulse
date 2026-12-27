<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" module>
  // Stable, so LazyMount keeps one pane; the diff view stays in its own chunk.
  const loadDiffPane = () => import("./EditorDiffPane.svelte");
</script>

<script lang="ts">
  /**
   * The open file's history, in place: the commits that changed it in a list
   * docked beside the editor (below it when the group is narrow), and the file
   * as of the chosen one where the editor was.
   *
   * It draws two siblings into the group's body: the version, when one is
   * shown, and the list. The editor itself stays mounted underneath, so its
   * draft, undo and place are untouched by a look at the past. Everything read
   * and every step lives in the session (`files/history/session.ts`); an old
   * version is read-only and has no way to save.
   */
  import { tick, untrack } from "svelte";
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import CornerDownRight from "@lucide/svelte/icons/corner-down-right";
  import Ellipsis from "@lucide/svelte/icons/ellipsis";
  import FileX2 from "@lucide/svelte/icons/file-x-2";
  import GitCompare from "@lucide/svelte/icons/git-compare";
  import History from "@lucide/svelte/icons/history";
  import PencilLine from "@lucide/svelte/icons/pencil-line";
  import X from "@lucide/svelte/icons/x";
  import { invoke } from "../../ipc/invoke";
  import { restoreFileFromCommitAction } from "../../branches/commitActions";
  import { copyText } from "../../desktop/clipboard";
  import { openExternal } from "../../desktop/openExternal";
  import { observeResize } from "../../dom/observeResize";
  import type { EditorTabMenuItem } from "../../files/editorGroups";
  import {
    buildHistoryRows,
    dateTimeLabel,
    entryKey,
    filterEntries,
    historyStep,
    indexOfEntry,
    nearestLine,
    previousVersion,
    shortId,
    versionLabel,
    type HistoryRow,
  } from "../../files/history/model";
  import { shownIndex, type FileHistorySession, type VersionView } from "../../files/history/session";
  import { compareTexts } from "../../files/history/textDiff";
  import type { FileHistoryEntry } from "../../files/history/types";
  import { filePageOf } from "../../files/history/webPage";
  import type { DiffPayload } from "../../repos/storeTypes";
  import { formatAge } from "../../storage/format";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { hostPlatform } from "../../stores/platformStore";
  import { repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { describeError } from "../../ui/copy/describeFailure";
  import { scaledRowHeight } from "../../ui/density";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { restoreFocusTo, type PopoverAnchor } from "../../ui/popover";
  import EmptyState from "../EmptyState.svelte";
  import LazyMount from "../LazyMount.svelte";
  import VirtualList from "../VirtualList.svelte";
  import type { DiffSource } from "./EditorDiffPane.svelte";
  import EditorTabMenu from "./EditorTabMenu.svelte";
  import MediaViewer from "./MediaViewer.svelte";

  let {
    session,
    repoPath,
    path,
    active = true,
    narrow = false,
    uncommitted = false,
    unsaved = false,
    currentText = null,
    currentHost = null,
    revealScope = "history",
    focusList = false,
    onListFocused,
    onOpenChanges,
    onOpenCurrentLine,
    onClose,
  }: {
    session: FileHistorySession;
    repoPath: string;
    /** The open file, under the name it has now. */
    path: string;
    /** Its group has the keyboard. */
    active?: boolean;
    /** No room beside the editor: the list goes below it. */
    narrow?: boolean;
    /** The file differs from the last commit. */
    uncommitted?: boolean;
    /** It also has edits that are not on disk. */
    unsaved?: boolean;
    /** The file as the editor has it, the draft included; null for a file that is not text. */
    currentText?: string | null;
    /** The editor underneath, read for the line it is on. */
    currentHost?: HTMLElement | null;
    revealScope?: string;
    /** Opened from the keyboard: the list takes focus, and says when it has. */
    focusList?: boolean;
    onListFocused?: () => void;
    onOpenChanges: () => void;
    /** Back to the current file, at a line of it. */
    onOpenCurrentLine: (line: number | null) => void;
    /** `refocus`: hand the keyboard back to the History control. */
    onClose: (refocus: boolean) => void;
  } = $props();

  const LIST_WIDTH = 304;
  /** Rows left below the view when the next page is asked for. */
  const LOAD_AHEAD_ROWS = 12;

  const history = $derived($session);
  // Of their own, so a page landing in the list does not look like a new version.
  const entries = $derived(history.entries);
  const view = $derived(history.view);
  const shown = $derived(history.shown);
  const name = $derived(path.split("/").pop() ?? path);
  const os = $derived($hostPlatform.os);

  // --- the list -------------------------------------------------------------
  let query = $state("");
  let listBox: HTMLDivElement | undefined = $state();
  let listHeight = $state(0);
  let scrollTop = $state(0);
  /** The commit the arrow keys are on; the list is one tab stop. */
  let cursor = $state<string | null>(null);
  let menu = $state.raw<{ entry: FileHistoryEntry; anchor: PopoverAnchor; opener: HTMLElement | null } | null>(null);
  let now = $state(Date.now());
  $effect(() => {
    void entries;
    now = Date.now();
  });

  const ROW = $derived(scaledRowHeight(44, Math.round(($interfaceStore.uiFontScale || 1) * 100)));
  const filtering = $derived(query.trim() !== "");
  const found = $derived(filterEntries(history.entries, query));
  const rows = $derived(buildHistoryRows(found, { uncommitted: uncommitted && !filtering, hasMore: history.hasMore, now }));
  /** What the arrow keys stop on. */
  const stops = $derived(rows.filter((row) => row.kind === "commit" || row.kind === "uncommitted"));
  const cursorKey = $derived(
    stops.some((row) => row.key === cursor)
      ? cursor
      : (stops.find((row) => row.kind === "commit" && history.selected && row.key === entryKey(history.selected))?.key ?? stops[0]?.key ?? null),
  );

  $effect(() => {
    const box = listBox;
    if (!box) return;
    return observeResize(box, (entries) => {
      const height = entries[0]?.contentRect.height ?? 0;
      listHeight = Number.isFinite(height) ? height : 0;
    });
  });

  // The next page is read before the end comes into view. Not while filtering
  // (a rare word would read the whole history unasked), nor after a failure.
  $effect(() => {
    if (!history.hasMore || history.loadingMore || history.moreError || history.status !== "ready" || filtering || listHeight === 0) return;
    if (scrollTop + listHeight < (rows.length - LOAD_AHEAD_ROWS) * ROW) return;
    untrack(() => void session.loadMore());
  });

  function reveal(key: string | null) {
    const at = rows.findIndex((row) => row.key === key);
    if (at < 0 || listHeight === 0) return;
    // The day above comes into view with its first commit.
    const top = (at > 0 && rows[at - 1].kind === "day" ? at - 1 : at) * ROW;
    if (top < scrollTop) scrollTop = top;
    else if ((at + 1) * ROW > scrollTop + listHeight) scrollTop = (at + 1) * ROW - listHeight;
  }

  // The list follows the version stepped to.
  const selectedKey = $derived(history.selected ? entryKey(history.selected) : null);
  $effect(() => {
    const key = selectedKey;
    if (!key || listHeight === 0) return;
    untrack(() => {
      // The row that has the keyboard may scroll out of the list.
      if (listBox?.contains(document.activeElement)) return void focusStop(key);
      cursor = key;
      reveal(key);
    });
  });

  async function focusStop(key: string | null) {
    if (key === null) return;
    cursor = key;
    reveal(key);
    await tick();
    for (const button of listBox?.querySelectorAll<HTMLElement>("[data-history-stop]") ?? []) {
      if (button.dataset.historyStop === key) button.focus();
    }
  }

  let closeButton: HTMLButtonElement | undefined = $state();
  let versionSection: HTMLElement | undefined = $state();
  const listReady = $derived(listHeight > 0 && cursorKey !== null);

  /** The list, or Close when there is no commit in it to stand on. */
  async function takeFocus() {
    if (listReady) await focusStop(cursorKey);
    else closeButton?.focus();
  }

  $effect(() => {
    const measuring = history.status === "ready" && cursorKey !== null && listHeight === 0;
    if (!focusList || history.status === "loading" || measuring) return;
    untrack(() => {
      onListFocused?.();
      void takeFocus();
    });
  });

  // Going back to the current file takes the version away, and with it whatever
  // in it had the keyboard: "Back to current" itself, or its text.
  $effect.pre(() => {
    if (history.selected !== null) return;
    untrack(() => {
      if (versionSection?.contains(document.activeElement)) void tick().then(takeFocus);
    });
  });

  function handleListKeydown(event: KeyboardEvent) {
    if (event.altKey || event.metaKey || event.ctrlKey || event.shiftKey) return;
    const at = stops.findIndex((row) => row.key === cursorKey);
    const page = Math.max(1, Math.floor(listHeight / ROW) - 1);
    const to: Record<string, number> = { ArrowDown: at + 1, ArrowUp: at - 1, PageDown: at + page, PageUp: at - page, Home: 0, End: stops.length - 1 };
    const next = to[event.key];
    if (next === undefined || stops.length === 0) return;
    event.preventDefault();
    void focusStop(stops[Math.min(stops.length - 1, Math.max(0, next))].key);
  }

  function handlePanelKeydown(event: KeyboardEvent) {
    if (event.key !== "Escape" || event.defaultPrevented) return;
    event.preventDefault();
    event.stopPropagation();
    onClose(true);
  }

  const canOlder = $derived(historyStep(history.entries, history.selected, 1, history.hasMore) !== null || history.status === "loading");
  const canNewer = $derived(history.selected !== null);

  // --- the version on screen --------------------------------------------------
  const shownAt = $derived(shownIndex(history));
  const before = $derived(shown ? previousVersion(shown.entry) : null);
  const label = $derived(versionLabel(shownAt, history.entries.length, history.hasMore));
  /** Another version was asked for and has not been read yet. */
  const opening = $derived(
    history.selected !== null && (shown === null || entryKey(shown.entry) !== entryKey(history.selected)) ? history.selected : null,
  );
  const openingLabel = $derived(
    opening ? versionLabel(indexOfEntry(history.entries, opening), history.entries.length, history.hasMore) : null,
  );
  const shownText = $derived(shown?.blob && !shown.blob.is_binary ? (shown.blob.text ?? null) : null);

  let versionBody: HTMLDivElement | undefined = $state();
  const shownKey = $derived(shown ? entryKey(shown.entry) : null);
  let askedLine = $state.raw<{ line: number; seq: number; version: string | null } | null>(null);
  /** A line asked for from the diff belongs to the version it was asked in. */
  const revealTarget = $derived(askedLine && askedLine.version === shownKey ? askedLine : null);

  const commitDiff = $derived.by((): DiffSource | null => {
    if (!shown) return null;
    const { entry } = shown;
    const id = shortId(entry.commit_id);
    return {
      key: `commit\u0000${entryKey(entry)}`,
      read: () =>
        invoke<DiffPayload>("cmd_get_commit_file_diff", {
          repoPath,
          commitId: entry.commit_id,
          filePath: entry.path,
          ignoreWhitespace: false,
        }),
      title: `Changes in ${id}`,
      sendAs: `change made in commit ${id}`,
      openTitle: "Show the file as of this commit",
      emptyTitle: "No line changes",
      emptyHint: "This commit changed the file's name or mode, or merged it, without changing a line.",
    };
  });

  const compareDiff = $derived.by((): DiffSource | null => {
    if (!shown || shownText === null || currentText === null) return null;
    const id = shortId(shown.entry.commit_id);
    // An unsaved draft has no line endings of its own: a text field keeps only LF.
    const { text, endingsIgnored } = compareTexts(shownText, currentText);
    return {
      key: `current\u0000${entryKey(shown.entry)}`,
      read: async () => ({ text, truncated: false, truncation_reason: null }),
      title: `${id} compared with the current file${unsaved ? ", unsaved edits included" : ""}${endingsIgnored ? ", line endings not compared" : ""}`,
      sendAs: `change from commit ${id} to the current file`,
      openTitle: "Go back to the current file at this change",
      emptyTitle: "No differences",
      emptyHint: endingsIgnored
        ? "Every line is the same. Line endings are not compared."
        : "The current file is the same as this version.",
    };
  });

  function showLine(line: number | null) {
    if (line !== null) askedLine = { line, seq: (askedLine?.seq ?? 0) + 1, version: shownKey };
    session.setView("file");
  }

  // The place: a version opens near the line the last one, or the editor, was
  // on. The offset is carried by line, since the versions differ in length.
  let place: { lines: string[]; line: number; within: number } | null = null;
  let drawn: string | null = null;
  let answered = 0;

  /** The code's own scroller: the tallest one, whichever viewer it is in. */
  function scrollerIn(host: HTMLElement | null | undefined): HTMLElement | null {
    let tallest: HTMLElement | null = null;
    for (const element of host?.querySelectorAll<HTMLElement>("textarea, .gp-scroll") ?? []) {
      if (element.scrollHeight - element.clientHeight > 1 && element.scrollHeight > (tallest?.scrollHeight ?? 0)) tallest = element;
    }
    return tallest;
  }

  function remember(host: HTMLElement | null | undefined, text: string | null) {
    const scroller = scrollerIn(host);
    if (!scroller || text === null) return;
    const lines = text.split("\n");
    const height = scroller.scrollHeight / lines.length;
    const line = Math.floor(scroller.scrollTop / height);
    place = { lines, line, within: scroller.scrollTop - line * height };
  }

  $effect.pre(() => {
    const version = shown;
    void view;
    untrack(() => {
      if (version === null) {
        place = null;
        drawn = null;
      } else if (drawn !== null) remember(versionBody, drawn);
      else if (place === null) remember(currentHost, currentText);
    });
  });

  $effect(() => {
    const text = view === "file" ? shownText : null;
    void shownKey;
    const jump = revealTarget;
    drawn = text;
    if (text === null) return;
    untrack(() => {
      const from = place;
      // A line asked for by name is the viewer's own to show.
      if (jump && jump.seq !== answered) {
        answered = jump.seq;
        return;
      }
      if (!from) return;
      void tick().then(() => {
        const scroller = scrollerIn(versionBody);
        if (!scroller || drawn !== text) return;
        const lines = text.split("\n");
        scroller.scrollTop = nearestLine(from.lines, lines, from.line) * (scroller.scrollHeight / lines.length) + from.within;
      });
    });
  });

  // --- what can be done with a commit -------------------------------------------
  const menuItems = $derived.by((): EditorTabMenuItem[] => {
    if (!menu) return [];
    const { entry } = menu;
    const gone = entry.change === "deleted";
    const renamed = entry.path !== path;
    return [
      { id: "file", label: "Show this version", disabled: gone },
      { id: "changes", label: "Show changes in this commit" },
      { id: "history", label: "Open commit on the History page", separatorBefore: true },
      { id: "copy", label: "Copy commit ID" },
      { id: "web", label: "Open this version on the web", disabled: gone, hint: "GitHub, GitLab…" },
      {
        id: "restore",
        label: "Restore file at this commit",
        separatorBefore: true,
        disabled: gone || renamed,
        hint: gone ? "Deleted here" : renamed ? "Had another name" : undefined,
      },
    ];
  });

  function openMenu(event: MouseEvent, entry: FileHistoryEntry) {
    event.preventDefault();
    event.stopPropagation();
    const target = event.currentTarget as HTMLElement;
    const byPointer = event.type === "contextmenu" && event.clientX > 0;
    menu = {
      entry,
      anchor: byPointer
        ? { kind: "point", x: event.clientX, y: event.clientY }
        : { kind: "element", element: target, gap: 4, align: "end" },
      opener: target,
    };
  }

  function toggleMenu(event: MouseEvent, entry: FileHistoryEntry) {
    if (menu) menu = null;
    else openMenu(event, entry);
  }

  function runMenu(id: string) {
    const target = menu;
    menu = null;
    if (!target) return;
    const { entry } = target;
    if (id === "file" || id === "changes") session.select(entry, id);
    else if (id === "history") openOnHistoryPage(entry);
    else if (id === "copy") void copyId(entry.commit_id);
    else if (id === "web") void openOnWeb(entry);
    else if (id === "restore") restoreAt(entry.commit_id);
    if (id !== "history") restoreFocusTo(target.opener);
  }

  function openOnHistoryPage(entry: FileHistoryEntry) {
    void repoStore.selectCommitFileDiff(entry.commit_id, entry.path);
  }

  async function copyId(commitId: string) {
    if (await copyText(commitId)) toastStore.success(`Copied ${shortId(commitId)}.`);
    else toastStore.error("Couldn't copy the commit ID to the clipboard.");
  }

  async function openOnWeb(entry: FileHistoryEntry) {
    try {
      const { remotes } = await repoStore.listRemotes();
      const page = filePageOf(remotes, entry.commit_id, entry.path);
      if (!page) {
        toastStore.info("No remote here has a web page for files that can be opened (GitHub, GitLab, Bitbucket or Codeberg).");
        return;
      }
      await openExternal(page);
    } catch (cause) {
      toastStore.error(`Couldn't open the web page: ${describeError(cause)}`);
    }
  }

  function restoreAt(commitId: string) {
    void restoreFileFromCommitAction(commitId, path, false);
  }

  const VIEWS: readonly { id: VersionView; label: string; title: string }[] = [
    { id: "file", label: "File", title: "The whole file as of this commit" },
    { id: "changes", label: "Changes in this commit", title: "What this commit changed, against the version before it" },
    { id: "compare", label: "Compare with current", title: "What changed between this version and the file as it is now" },
  ];

  const CHANGE_WORDS: Readonly<Record<string, string>> = { added: "Added", deleted: "Deleted", copied: "Copied", type_changed: "Type changed" };
</script>

{#if history.selected}
  <section
    bind:this={versionSection}
    class="flex min-h-0 min-w-0 flex-1 flex-col bg-background"
    aria-label="Old version of {name}"
    data-file-version={shown?.entry.commit_id ?? ""}
  >
    <!-- Tinted for its whole length, so an old version is never taken for the file. -->
    <div class="flex shrink-0 flex-wrap items-center gap-x-2 gap-y-1 bg-info/10 px-2.5 py-1.5 text-meta" data-version-banner>
      <History size={13} class="shrink-0 text-info" aria-hidden="true" />
      <p class="min-w-0 flex-1 basis-72 truncate text-textMuted" role="status">
        {#if opening}
          <span class="font-semibold text-textPrimary">Opening {openingLabel ? openingLabel.toLowerCase() : shortId(opening.commit_id)}…</span>
        {:else if shown}
          <span class="font-semibold text-textPrimary">{shownAt === 0 ? "Newest commit" : "Old version"}, read-only</span>
          <span title="{shown.entry.summary}&#10;{shown.entry.author}">
            · {dateTimeLabel(shown.entry.timestamp * 1000)} · <span class="font-mono">{shortId(shown.entry.commit_id)}</span> · {shown.entry.summary || "(no message)"}
          </span>
          {#if shownAt < 0 && !history.hasMore && !history.finding}<span class="text-warn"> · Not in the current history</span>{/if}
        {/if}
      </p>
      <button type="button" class="gp-btn shrink-0 text-meta" data-size="sm" data-version-back title="Go back to the file as it is now" onclick={() => session.backToCurrent()}>
        Back to current
      </button>
      <div class="gp-segmented max-w-full overflow-x-auto" role="group" aria-label="What to show of this version" data-size="sm">
        {#each VIEWS as choice (choice.id)}
          <button
            type="button"
            class="gp-seg-btn whitespace-nowrap"
            data-active={view === choice.id}
            aria-pressed={view === choice.id}
            data-version-view={choice.id}
            title={choice.title}
            onclick={() => session.setView(choice.id)}>{choice.label}</button
          >
        {/each}
      </div>
    </div>

    <div class="flex min-h-0 min-w-0 flex-1 flex-col" bind:this={versionBody} aria-busy={opening !== null}>
      {#if !shown}
        <p class="flex flex-1 items-center justify-center text-xs text-textMuted" role="status">Reading this version…</p>
      {:else if view === "changes" && commitDiff}
        <LazyMount
          load={loadDiffPane}
          name="The diff view"
          props={{ repoPath, path: shown.entry.path, active, source: commitDiff, onOpenLine: showLine }}
        />
      {:else if view === "compare" && compareDiff}
        <LazyMount
          load={loadDiffPane}
          name="The diff view"
          props={{ repoPath, path, active, source: compareDiff, onOpenLine: onOpenCurrentLine }}
        />
      {:else if shown.error}
        <div role="alert" class="flex flex-1 flex-col items-center justify-center gap-2 p-6 text-center text-xs text-danger">
          <span class="text-sm font-semibold">Couldn't read this version.</span>
          <span class="max-w-md font-mono text-meta">{shown.error}</span>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => session.retryVersion()}>Try again</button>
        </div>
      {:else if !shown.blob}
        <div class="flex flex-1 items-center justify-center">
          <EmptyState
            icon={FileX2}
            title="This commit deleted the file"
            hint="There is no version to show here. Its last lines are in the commit's changes."
            action={{ label: "Show changes in this commit", onClick: () => session.setView("changes"), variant: "secondary" }}
          />
        </div>
      {:else if view === "compare"}
        <div class="flex flex-1 items-center justify-center">
          <EmptyState icon={GitCompare} title="Nothing to compare line by line" hint="This version or the current file is not text." />
        </div>
      {:else}
        <MediaViewer
          filePath={shown.entry.path}
          blob={shown.blob}
          {repoPath}
          readOnly
          {revealTarget}
          {revealScope}
          revision={shown.entry.commit_id}
          previousRevision={before?.revision ?? null}
          previousPath={before?.path ?? null}
          onSave={async () => {
            throw new Error("An old version is read-only");
          }}
          onOpenRevision={(commitId, at) => void session.openAt(commitId, at)}
        />
      {/if}
    </div>
  </section>
{/if}

{#snippet commitRow(row: Extract<HistoryRow, { kind: "commit" }>)}
  {@const entry = row.entry}
  {@const isShown = row.key === selectedKey}
  <div class="group/row relative flex h-full items-center rounded-lg {isShown ? 'bg-accent/15' : 'hover:bg-surfaceHover'}">
    {#if isShown}<span class="absolute inset-y-2 left-0 w-0.5 rounded-full bg-accent" aria-hidden="true"></span>{/if}
    <button
      type="button"
      class="flex h-full min-w-0 flex-1 flex-col justify-center gap-0.5 rounded-lg pl-2.5 text-left focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent"
      tabindex={row.key === cursorKey ? 0 : -1}
      aria-current={isShown ? "true" : undefined}
      data-file-history-commit={entry.commit_id}
      data-history-stop={row.key}
      title="{entry.summary || '(no message)'}&#10;{entry.author}, {dateTimeLabel(entry.timestamp * 1000)}&#10;{shortId(entry.commit_id)}"
      onclick={() => {
        cursor = row.key;
        session.select(entry);
      }}
      oncontextmenu={(event) => openMenu(event, entry)}
    >
      <span class="w-full truncate text-meta text-textPrimary {isShown ? 'font-semibold' : ''}">{entry.summary || "(no message)"}</span>
      <span class="flex w-full items-center gap-1.5 text-micro text-textMuted">
        <span class="min-w-0 truncate">{entry.author}</span>
        <span class="shrink-0">{formatAge(entry.timestamp * 1000, now)}</span>
        {#if CHANGE_WORDS[entry.change]}<span class="shrink-0 font-semibold">{CHANGE_WORDS[entry.change]}</span>{/if}
        <span class="ml-auto shrink-0 pr-1 font-mono tabular-nums">
          {#if entry.additions === null || entry.deletions === null}
            binary
          {:else}
            <span class="text-ok"><span class="sr-only">lines added </span>+{entry.additions}</span>
            <span class="text-danger"><span class="sr-only">lines removed </span>−{entry.deletions}</span>
          {/if}
        </span>
      </span>
    </button>
    <button
      type="button"
      class="gp-icon-btn mr-1 shrink-0 text-textMuted hover:text-textPrimary"
      data-size="sm"
      tabindex={row.key === cursorKey ? 0 : -1}
      data-editor-tab-menu-trigger
      data-file-history-actions={entry.commit_id}
      aria-haspopup="menu"
      aria-expanded={menu?.entry === entry}
      aria-label="Actions for {shortId(entry.commit_id)}"
      title="Open, copy and restore actions"
      onclick={(event) => toggleMenu(event, entry)}><Ellipsis size={13} /></button
    >
  </div>
{/snippet}

{#snippet listRow(row: HistoryRow)}
  {#if row.kind === "commit"}
    {@render commitRow(row)}
  {:else if row.kind === "day"}
    <p class="flex h-full items-end px-2.5 pb-1 text-micro font-semibold text-textMuted" data-history-day>{row.label}</p>
  {:else if row.kind === "rename"}
    <p class="flex h-full items-center gap-1.5 px-2.5 text-micro text-info" title="{row.from} → {row.to}" data-history-rename>
      <CornerDownRight size={12} class="shrink-0" aria-hidden="true" />
      <span class="flex min-w-0 flex-col">
        <span class="font-semibold">{row.copied ? "Copied" : "Renamed"} from</span>
        <span class="truncate font-mono">{row.from}</span>
      </span>
    </p>
  {:else if row.kind === "uncommitted"}
    <div class="flex h-full items-center rounded-lg {history.selected ? 'hover:bg-surfaceHover' : 'bg-accent/15'}" data-history-uncommitted>
      <button
        type="button"
        class="flex h-full min-w-0 flex-1 items-center gap-1.5 rounded-lg px-2.5 text-left focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent"
        tabindex={row.key === cursorKey ? 0 : -1}
        aria-current={history.selected ? undefined : "true"}
        data-history-stop={row.key}
        title="The file as it is now"
        onclick={() => {
          cursor = row.key;
          session.backToCurrent();
        }}
      >
        <PencilLine size={12} class="shrink-0 text-warn" aria-hidden="true" />
        <span class="flex min-w-0 flex-col">
          <span class="truncate text-meta font-semibold text-textPrimary">Uncommitted changes</span>
          <span class="truncate text-micro text-textMuted">{unsaved ? "Includes edits not saved yet" : "The current file"}</span>
        </span>
      </button>
      <button
        type="button"
        class="gp-icon-btn mr-1 shrink-0 text-textMuted hover:text-textPrimary"
        data-size="sm"
        tabindex={row.key === cursorKey ? 0 : -1}
        aria-label="Open uncommitted changes in a tab"
        title="Open uncommitted changes in a tab"
        onclick={onOpenChanges}><GitCompare size={13} /></button
      >
    </div>
  {:else}
    <div class="flex h-full items-center gap-2 px-2.5 text-micro text-textMuted">
      {#if history.loadingMore}
        <span role="status">Reading older commits…</span>
      {:else}
        {#if history.moreError}<span role="alert" class="min-w-0 truncate text-danger" title={history.moreError}>Couldn't read older commits: {history.moreError}</span>{/if}
        <button type="button" class="gp-btn shrink-0 text-micro" data-size="sm" data-history-more onclick={() => void session.loadMore()}>
          {history.moreError ? "Try again" : "Load older commits"}
        </button>
      {/if}
    </div>
  {/if}
{/snippet}

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<!-- Justified: the panel only listens for Escape, which closes it; its close button does the same. -->
<aside
  class="flex min-h-0 shrink-0 flex-col bg-surface/40 {narrow ? 'w-full' : 'h-full'}"
  style={narrow ? "height: min(45%, 22rem)" : `width: ${LIST_WIDTH}px`}
  aria-label="History of {name}"
  data-testid="file-history-panel"
  data-docked={narrow ? "below" : "beside"}
  onkeydown={handlePanelKeydown}
>
  <!-- Older and Newer stay focusable at the ends of the list, so stepping there by key keeps its place. -->
  <div class="flex shrink-0 items-center gap-1 px-2 py-1">
    <button
      type="button"
      class="gp-btn px-2! text-micro aria-disabled:cursor-not-allowed aria-disabled:opacity-40"
      data-size="sm"
      data-history-older
      aria-disabled={!canOlder}
      aria-keyshortcuts="Alt+Shift+BracketLeft"
      title="Show the version before ({shortcutTextLabel('⌥⇧[', os)})"
      onclick={() => void session.step(1)}><ArrowDown size={11} /><span>Older</span></button
    >
    <button
      type="button"
      class="gp-btn px-2! text-micro aria-disabled:cursor-not-allowed aria-disabled:opacity-40"
      data-size="sm"
      data-history-newer
      aria-disabled={!canNewer}
      aria-keyshortcuts="Alt+Shift+BracketRight"
      title="Show the version after ({shortcutTextLabel('⌥⇧]', os)})"
      onclick={() => void session.step(-1)}><ArrowUp size={11} /><span>Newer</span></button
    >
    <span class="min-w-0 flex-1 truncate text-micro text-textMuted" data-version-label>
      {#if history.selected}{openingLabel ?? label ?? shortId(history.selected.commit_id)}{:else}Current file{/if}
    </span>
    <button
      type="button"
      bind:this={closeButton}
      class="gp-icon-btn text-textMuted hover:text-textPrimary"
      data-size="sm"
      aria-label="Close history"
      title="Close history ({shortcutTextLabel('⌥⇧H', os)})"
      onclick={() => onClose(true)}><X size={13} /></button
    >
  </div>

  {#if history.status === "ready" && history.entries.length > 0}
    <div class="flex shrink-0 flex-col gap-0.5 px-2 pb-1">
      <input
        type="search"
        class="gp-field w-full"
        data-size="sm"
        placeholder="Filter loaded commits"
        aria-label="Filter the loaded commits of {name}"
        aria-describedby="file-history-filter-{revealScope}"
        bind:value={query}
        onkeydown={(event) => {
          if (event.key === "Escape" && query) {
            event.preventDefault();
            query = "";
          } else if (event.key === "ArrowDown" && stops.length > 0) {
            event.preventDefault();
            void focusStop(cursorKey);
          }
        }}
      />
      <p id="file-history-filter-{revealScope}" class="px-1 text-micro text-textMuted" role="status" data-history-filter-note>
        {#if filtering}
          {found.length} of the {history.entries.length} loaded commits{history.hasMore ? ". Older ones are not searched." : "."}
        {:else}
          {history.entries.length}{history.hasMore ? "+" : ""} {history.entries.length === 1 && !history.hasMore ? "commit" : "commits"} changed this file
        {/if}
      </p>
    </div>
  {/if}

  {#if history.finding}
    <p class="shrink-0 px-3 pb-1 text-micro text-textMuted" role="status">Looking for that version in the list… {history.entries.length} read so far</p>
  {:else if history.note}
    <p class="gp-notice mx-2 mb-1 shrink-0 text-micro" data-tone="info" role="status" data-history-note>{history.note}</p>
  {/if}
  {#if history.staleError}
    <div class="gp-notice mx-2 mb-1 flex shrink-0 flex-col items-start gap-1 text-micro" data-tone="warn" role="alert">
      <span>The repository moved and this list couldn't be read again, so it may be out of date: {history.staleError}</span>
      <button type="button" class="gp-btn text-micro" data-size="sm" onclick={() => void session.reload()}>Try again</button>
    </div>
  {/if}

  {#if history.status === "loading"}
    <p class="px-3 py-2 text-meta text-textMuted" role="status">Reading this file's history…</p>
  {:else if history.status === "error"}
    <div class="flex flex-col items-start gap-2 px-3 py-2 text-meta">
      <p class="text-danger" role="alert">Couldn't read this file's history: {history.error}</p>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => void session.reload()}>Try again</button>
    </div>
  {:else}
    {#if history.entries.length === 0}
      <p class="shrink-0 px-3 py-2 text-meta text-textMuted" role="status">No commits have changed this file yet.</p>
    {:else if filtering && found.length === 0}
      <p class="shrink-0 px-3 py-2 text-meta text-textMuted" role="status">No loaded commit matches.</p>
    {/if}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <!-- Justified: the arrow keys only move focus between the commits inside, which are buttons. -->
    <div bind:this={listBox} class="flex min-h-0 flex-1 flex-col" onkeydown={handleListKeydown}>
      <VirtualList items={rows} rowHeight={ROW} key={(row) => row.key} bind:scrollTop class="min-h-0 flex-1">
        {#snippet row(item)}
          {#if item}<div class="px-1.5" style="height: {ROW}px">{@render listRow(item)}</div>{/if}
        {/snippet}
      </VirtualList>
    </div>
  {/if}
</aside>

{#if menu}
  <EditorTabMenu
    items={menuItems}
    anchor={menu.anchor}
    opener={menu.opener}
    label="Actions for {shortId(menu.entry.commit_id)}"
    onAction={runMenu}
    onClose={() => { menu = null; }}
  />
{/if}
