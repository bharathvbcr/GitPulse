<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" module>
  /**
   * What a file's diff tab shows and sends: its uncommitted change. Exported
   * here rather than from `lib/files` so the Code page fetches it with this
   * pane, not at startup.
   */
  import type { DiffPayload } from "../../repos/storeTypes";
  import { parseUnifiedDiff, type AnnotatedDiffLine } from "../../diff/wordDiff";
  import { AGENT_MESSAGE_MAX_BYTES } from "../../workbench/sendToAgent";
  import { safeBlock, safeText } from "../../terminal/agentPromptText";
  import { formatSelectionRef } from "../../terminal/selectionContent";

  type InvokeFn = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

  export type ChangeSource = "staged" | "unstaged";

  export interface FileChange {
    /** HEAD to the index. */
    staged: DiffPayload;
    /** The index to the working tree; an untracked file reads as all new. */
    unstaged: DiffPayload;
  }

  export async function readFileChange(invokeFn: InvokeFn, repoPath: string, filePath: string): Promise<FileChange> {
    const read = (isStaged: boolean) =>
      invokeFn<DiffPayload>("cmd_get_file_diff", { repoPath, filePath, isStaged, ignoreWhitespace: false });
    const [staged, unstaged] = await Promise.all([read(true), read(false)]);
    return { staged, unstaged };
  }

  /**
   * A change other than the uncommitted one: a commit's, or one version of the
   * file against another. It has one side, and its new line numbers are that
   * version's own.
   */
  export interface DiffSource {
    /** Names the change; another key starts over, the same one keeps the place. */
    key: string;
    read: () => Promise<DiffPayload>;
    /** What the pane calls the change, in its bar. */
    title: string;
    /** What the text sent to an agent calls it. */
    sendAs: string;
    /** What Open file opens. */
    openTitle: string;
    emptyTitle: string;
    emptyHint: string;
  }

  const NO_CHANGE: DiffPayload = { text: "", truncated: false, truncation_reason: null };

  export interface ChangeSection {
    source: ChangeSource;
    /** Rows `[start, end)` of `ChangeModel.lines`, its title row included. */
    start: number;
    end: number;
  }

  export interface ChangeModel {
    lines: AnnotatedDiffLine[];
    sections: ChangeSection[];
  }

  const SECTION_TITLES: Record<ChangeSource, string> = { staged: "Staged changes", unstaged: "Unstaged changes" };
  /** Headers that only repeat the file's name; the tab already says it. */
  const REPEATED_HEADERS = /^(diff --git |index |--- |\+\+\+ )/;

  /**
   * One row list for the change against HEAD. With only one side changed that
   * side's patch is the whole change; with both, Git has two patches, one on
   * top of the other, and they are shown in that order under their own titles.
   */
  export function buildChange(change: FileChange): ChangeModel {
    const parts = (["staged", "unstaged"] as const)
      .map((source) => ({
        source,
        lines: parseUnifiedDiff(change[source].text).filter(
          (line) => (line.type !== "meta" && line.type !== "hdr") || !REPEATED_HEADERS.test(line.content),
        ),
      }))
      .filter((part) => part.lines.length > 0);
    const lines: AnnotatedDiffLine[] = [];
    const sections: ChangeSection[] = [];
    for (const part of parts) {
      const start = lines.length;
      if (parts.length > 1) lines.push({ type: "hdr", content: SECTION_TITLES[part.source] });
      // Not push(...lines): a long diff would overflow the call's arguments.
      for (const line of part.lines) lines.push(line);
      sections.push({ source: part.source, start, end: lines.length });
    }
    return { lines, sections };
  }

  export function sectionAt(model: ChangeModel, index: number): ChangeSection | undefined {
    return model.sections.find((section) => index >= section.start && index < section.end);
  }

  export function isHunkHeader(line: AnnotatedDiffLine | undefined): boolean {
    return line?.type === "hdr" && line.content.startsWith("@@");
  }

  /** Rows `[start, end)` of the hunk holding row `index`, header included; null outside any hunk. */
  export function hunkBounds(model: ChangeModel, index: number): [number, number] | null {
    const section = sectionAt(model, index);
    if (!section) return null;
    let start = index;
    while (start >= section.start && !isHunkHeader(model.lines[start])) start -= 1;
    if (start < section.start) return null;
    let end = start + 1;
    while (end < section.end && !isHunkHeader(model.lines[end])) end += 1;
    return [start, end];
  }

  /**
   * The working-tree line for a line of the index. A staged patch numbers the
   * index, and unstaged edits above a line move it in the file on disk. A line
   * those edits removed answers with the line now standing in its place.
   */
  export function worktreeLine(model: ChangeModel, indexLine: number): number {
    const section = model.sections.find((entry) => entry.source === "unstaged");
    if (!section) return indexLine;
    let offset = 0;
    for (let at = section.start; at < section.end; at += 1) {
      const line = model.lines[at];
      if (line.type === "add") offset += 1;
      else if (line.type === "del") {
        if (line.oldNo === indexLine) return Math.max(1, indexLine + offset);
        if ((line.oldNo ?? 0) < indexLine) offset -= 1;
      } else if (line.type === "ctx" && (line.oldNo ?? 0) >= indexLine) {
        break;
      } else if (isHunkHeader(line)) {
        const [, start, count] = /^@@\s+-(\d+)(?:,(\d+))?/.exec(line.content) ?? [];
        // `-a,0` adds lines after line a, so it first moves line a + 1.
        if (Number(start) + (count === "0" ? 1 : 0) > indexLine) break;
      }
    }
    return Math.max(1, indexLine + offset);
  }

  /** The working-tree line a row stands for: its own, or for a removed line the next one that is still there. */
  export function fileLineForRow(model: ChangeModel, index: number): number | null {
    const section = sectionAt(model, index);
    if (!section) return null;
    let line: number | undefined;
    for (let at = index; at < section.end && line === undefined; at += 1) line = model.lines[at].newNo;
    for (let at = index; at >= section.start && line === undefined; at -= 1) line = model.lines[at].newNo;
    if (line === undefined) return null;
    return section.source === "staged" ? worktreeLine(model, line) : line;
  }

  export interface ComposedDiff {
    text: string;
    /** Lines the message limit left out; the text says so too. */
    omittedLines: number;
  }

  /**
   * Rows `[start, end)` as text for an agent: a reference to the lines they
   * touch, then the patch in a fence. Bounded like a selection
   * (`composeSelectionContent`): whole leading lines, and what was left out is
   * stated outside the fence.
   */
  export function composeDiffForAgent(input: {
    path: string;
    checkoutName: string;
    model: ChangeModel;
    start: number;
    end: number;
    /** Why the diff on hand is itself only a prefix, if it is. */
    cut?: string | null;
    /** What the change is, when it is not the uncommitted one: its lines are then not the working tree's. */
    sendAs?: string | null;
  }): ComposedDiff {
    const { model, start, end } = input;
    const rows = model.lines.slice(start, end);
    if (rows.length === 0) return { text: "", omittedLines: 0 };
    const sources = new Set(model.sections.filter((s) => s.start < end && s.end > start).map((s) => s.source));
    const body = rows.map((line) => safeBlock(line.content.replace(/\r$/, "")));
    let first: number | null = null;
    let last: number | null = null;
    // Only lines a hunk covers: a whole file's diff is a reference to the file.
    if (!input.sendAs && sources.size === 1 && hunkBounds(model, start)?.[0] === start) {
      for (let at = start; at < end; at += 1) {
        const line = model.lines[at];
        if (line.newNo === undefined) continue;
        const inFile = sources.has("staged") ? worktreeLine(model, line.newNo) : line.newNo;
        first = first === null ? inFile : Math.min(first, inFile);
        last = last === null ? inFile : Math.max(last, inFile);
      }
    }
    const kind = input.sendAs ? safeText(input.sendAs) : `${[...sources].join(" and ")} change`;
    const header = `${formatSelectionRef(safeText(input.path), first, last)}${kind}, checkout ${safeText(input.checkoutName)}`;
    const cut = input.cut ? `\n[Waylode: the diff was cut before it reached here: ${safeText(input.cut)}]` : "";
    const longestRun = body.reduce((longest, line) => {
      for (const run of line.match(/`+/g) ?? []) longest = Math.max(longest, run.length);
      return longest;
    }, 0);
    const fence = "`".repeat(Math.max(3, longestRun + 1));
    const bytes = (text: string) => new TextEncoder().encode(text).length;
    const build = (count: number) => {
      const left = rows.length - count;
      const note = left > 0 ? `\n[Waylode: ${left} more diff ${left === 1 ? "line" : "lines"} not included; ${AGENT_MESSAGE_MAX_BYTES}-byte limit]` : "";
      return `${header}\n${fence}diff\n${body.slice(0, count).join("\n")}\n${fence}${note}${cut}`;
    };
    let count = 0;
    // The frame at its longest (every line left out), so what is added below always fits.
    let used = bytes(build(0));
    if (used > AGENT_MESSAGE_MAX_BYTES) return { text: "", omittedLines: rows.length };
    while (count < rows.length) {
      const next = bytes(body[count]) + 1;
      if (used + next > AGENT_MESSAGE_MAX_BYTES) break;
      used += next;
      count += 1;
    }
    return { text: build(count), omittedLines: rows.length - count };
  }

  /** Side by side needs this much width; below it the pane draws inline. */
  export const SPLIT_DIFF_MIN_WIDTH = 560;

  // Kept across tabs and remounts for the session: a reader picks a layout once.
  let rememberedLayout: "split" | "inline" = "split";
</script>

<script lang="ts">
  import { untrack } from "svelte";
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import Bot from "@lucide/svelte/icons/bot";
  import FileText from "@lucide/svelte/icons/file-text";
  import GitCompare from "@lucide/svelte/icons/git-compare";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import { invoke } from "../../ipc/invoke";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { composeLineSpans, type DiffSpan } from "../../diff/highlight";
  import { annotateAround } from "../../diff/wordDiff";
  import {
    buildSplitRows,
    lineForSplitRow,
    lineTones,
    nextChangeRow,
    splitRowForLine,
    splitTones,
    type SplitRow,
  } from "../../diff/rowModel";
  import { detectLanguageFromPath, tokenClass } from "../../files/syntaxHighlight";
  import { displayName } from "../../repos/paths";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { toastStore } from "../../stores/toastStore";
  import { densityStore } from "../../stores/densityStore";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { hostPlatform } from "../../stores/platformStore";
  import { rowHeight, scaledRowHeight } from "../../ui/density";
  import { describeError } from "../../ui/copy/describeFailure";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { LAYERS } from "../../ui/layers";
  import { isSurfaceShortcutVisible } from "../../ui/shortcutGuards";
  import EmptyState from "../EmptyState.svelte";
  import ScrollCue from "../ScrollCue.svelte";
  import VirtualList from "../VirtualList.svelte";

  let {
    repoPath,
    path,
    active = true,
    revision = null,
    source = null,
    onOpenLine,
  }: {
    repoPath: string;
    path: string;
    /** Its group has the keyboard: only then do the change keys act here. */
    active?: boolean;
    /** Read again whenever this is a different value: the repository's status, its HEAD, a save. */
    revision?: unknown;
    /** Shows this change instead of the uncommitted one. */
    source?: DiffSource | null;
    /** Opens the file itself at a line of the change's newer side: the working tree's, or `source`'s. */
    onOpenLine: (line: number | null) => void;
  } = $props();

  let root: HTMLDivElement | undefined = $state();
  let bar: HTMLDivElement | undefined = $state();
  let paneWidth = $state(0);
  let listHeight = $state(0);
  // Raw: thousands of row objects that are only ever replaced whole.
  let change = $state.raw<FileChange | null>(null);
  let error = $state<string | null>(null);
  let loading = $state(false);
  let layout = $state<"split" | "inline">(rememberedLayout);
  let scrollTop = $state(0);
  /** The row Next/Previous last landed on. */
  let currentRow = $state<number | null>(null);
  let guard: AsyncGuard | null = null;
  let shownFor = "";

  const ROW_HEIGHT = $derived(
    scaledRowHeight(rowHeight("diff", $densityStore), Math.round(($interfaceStore.uiFontScale || 1) * 100)),
  );
  const language = $derived(detectLanguageFromPath(path));
  const model = $derived<ChangeModel>(change ? buildChange(change) : { lines: [], sections: [] });
  const split = $derived(layout === "split" && (paneWidth === 0 || paneWidth >= SPLIT_DIFF_MIN_WIDTH));
  const splitModel = $derived(split ? buildSplitRows(model.lines) : null);
  const tones = $derived(splitModel ? splitTones(splitModel) : lineTones(model.lines));
  const rowCount = $derived(splitModel ? splitModel.rows.length : model.lines.length);
  const cuts = $derived(
    change
      ? (["staged", "unstaged"] as const)
          .filter((source) => change![source].truncated)
          .map((source) => ({ source, reason: change![source].truncation_reason ?? "it is larger than one read" }))
      : [],
  );
  const gutterDigits = $derived.by(() => {
    let max = 0;
    for (const line of model.lines) max = Math.max(max, line.oldNo ?? 0, line.newNo ?? 0);
    return Math.max(3, String(max).length);
  });
  /** Both columns are as wide as the longest line, so a long left line cannot run under the right column. */
  const columnChars = $derived.by(() => {
    let max = 0;
    if (!splitModel) return 0;
    for (const line of model.lines) {
      if (line.type === "hdr" || line.type === "meta" || line.type === "binary") continue;
      let width = line.content.length;
      if (line.content.includes("\t")) width += 7 * (line.content.split("\t").length - 1);
      if (/[^\u0000-\u024f]/.test(line.content)) width *= 2;
      max = Math.max(max, width);
    }
    return max;
  });
  const nextRow = $derived(nextChangeRow(tones, stepFrom(1), 1));
  const previousRow = $derived(nextChangeRow(tones, stepFrom(-1), -1));

  /** Where stepping starts: the change last landed on while it is in view, else the top of the view. */
  function stepFrom(delta: 1 | -1): number {
    const top = Math.floor(scrollTop / ROW_HEIGHT);
    const bottom = top + Math.ceil(listHeight / ROW_HEIGHT);
    if (currentRow !== null && currentRow >= top && currentRow <= bottom) return currentRow;
    return delta > 0 ? top - 1 : top;
  }

  async function load(repo: string, file: string, from: DiffSource | null) {
    guard?.cancel();
    const mine = createAsyncGuard();
    guard = mine;
    loading = true;
    try {
      const next = from ? { staged: NO_CHANGE, unstaged: await from.read() } : await readFileChange(invoke, repo, file);
      if (!mine.isLive()) return;
      error = null;
      const same =
        change !== null &&
        (["staged", "unstaged"] as const).every(
          (source) => change![source].text === next[source].text && change![source].truncated === next[source].truncated,
        );
      // An unchanged diff keeps its rows, and with them the place and the highlighting.
      if (!same) change = next;
    } catch (cause) {
      if (!mine.isLive()) return;
      error = describeError(cause, "repo");
      change = null;
    } finally {
      if (mine.isLive()) loading = false;
    }
  }

  $effect(() => {
    const repo = repoPath;
    const file = path;
    const from = source;
    void revision;
    untrack(() => {
      const key = `${repo}\u0000${file}\u0000${from?.key ?? ""}`;
      if (key !== shownFor) {
        shownFor = key;
        change = null;
        error = null;
        scrollTop = 0;
        currentRow = null;
      }
      void load(repo, file, from);
    });
  });

  $effect(() => () => guard?.cancel());

  const lineOfRow = (row: number) => (splitModel ? lineForSplitRow(splitModel, row) : row);

  function goToRow(row: number | null) {
    if (row === null) return;
    currentRow = row;
    scrollTop = Math.max(0, row * ROW_HEIGHT - Math.floor(listHeight / 3));
  }

  function setLayout(next: "split" | "inline") {
    // The same code stays at the top of the view in the other layout.
    const anchor = lineOfRow(Math.min(Math.max(0, rowCount - 1), Math.floor(scrollTop / ROW_HEIGHT)));
    layout = next;
    rememberedLayout = next;
    currentRow = null;
    scrollTop = (splitModel ? splitRowForLine(splitModel, anchor) : anchor) * ROW_HEIGHT;
  }

  function openAtCurrentChange() {
    const row = currentRow ?? nextRow ?? previousRow;
    onOpenLine(row === null ? null : fileLineForRow(model, lineOfRow(row)));
  }

  function openRow(index: number) {
    onOpenLine(fileLineForRow(model, index));
  }

  function send(start: number, end: number) {
    const cut = cuts.map((entry) => (source ? entry.reason : `${entry.source} changes, ${entry.reason}`)).join("; ") || null;
    const composed = composeDiffForAgent({ path, checkoutName: displayName(repoPath), model, start, end, cut, sendAs: source?.sendAs });
    if (!composed.text) {
      toastStore.error("There is no change to send.");
      return;
    }
    if (composed.omittedLines > 0) {
      toastStore.warning(`The diff is too long to send whole: ${composed.omittedLines} lines were left out, and the text says so.`);
    }
    void sendToAgentFromPage(composed.text, repoPath);
  }

  function sendHunk(index: number) {
    const bounds = hunkBounds(model, index);
    if (bounds) send(bounds[0], bounds[1]);
  }

  $effect(() => {
    const onKeydown = (event: KeyboardEvent) => {
      if (event.key !== "F7" || event.metaKey || event.ctrlKey || event.altKey) return;
      if (event.defaultPrevented || !active || !isSurfaceShortcutVisible(root)) return;
      if (event.target instanceof Element && event.target.closest("[data-terminal-dock]")) return;
      event.preventDefault();
      goToRow(event.shiftKey ? previousRow : nextRow);
    };
    window.addEventListener("keydown", onKeydown);
    return () => window.removeEventListener("keydown", onKeydown);
  });

  // Rows are drawn again on every scroll frame; line objects stay the same until the diff changes.
  const spanCache = new WeakMap<AnnotatedDiffLine, { annotated: boolean; spans: DiffSpan[] }>();
  function spansOf(line: AnnotatedDiffLine, index: number): DiffSpan[] {
    // The word diff is worked out for the rows in view only; it writes `segments` onto the line.
    if (line.type !== "ctx") annotateAround(model.lines, index);
    const annotated = line.segments !== undefined;
    const cached = spanCache.get(line);
    if (cached && cached.annotated === annotated) return cached.spans;
    const spans = composeLineSpans(
      line.content.slice(1),
      language,
      line.segments,
      line.type === "del" ? "Removed" : "Added",
    );
    spanCache.set(line, { annotated, spans });
    return spans;
  }
</script>

{#snippet code(line: AnnotatedDiffLine, index: number)}
  <span class="select-text whitespace-pre pr-3 text-textPrimary"
    >{#each spansOf(line, index) as span}<span
        class="{tokenClass(span.token)} {span.changed
          ? line.type === 'del'
            ? 'rounded-sm bg-danger/35 font-semibold'
            : 'rounded-sm bg-ok/35 font-semibold'
          : ''}">{span.text}</span
      >{/each}</span
  >
{/snippet}

{#snippet number(line: AnnotatedDiffLine | null, index: number, side: "old" | "new")}
  {@const value = side === "old" ? line?.oldNo : line?.newNo}
  {#if value !== undefined && side === "new"}
    <!-- Out of the tab order: one stop per line would bury the toolbar, whose
         "Open file" does the same for the change you are on. -->
    <button
      type="button"
      tabindex="-1"
      class="shrink-0 rounded text-right text-micro tabular-nums text-faint hover:text-accent hover:underline"
      style="width: {gutterDigits}ch"
      title="Open the file at this line"
      onclick={() => openRow(index)}>{value}</button
    >
  {:else}
    <span class="shrink-0 text-right text-micro tabular-nums text-faint" style="width: {gutterDigits}ch">{value ?? ""}</span>
  {/if}
{/snippet}

{#snippet spanRow(line: AnnotatedDiffLine, index: number)}
  <div
    class="flex w-full items-center gap-2 bg-surfaceHover/70 px-3"
    style="height: {ROW_HEIGHT}px"
    data-diff-section={line.type === "hdr" && !isHunkHeader(line) ? "" : undefined}
  >
    {#if isHunkHeader(line)}
      <!-- Pinned to the left so the button stays in reach under a long line. -->
      <span class="sticky left-3 flex min-w-0 items-center gap-2">
        <span class="whitespace-pre text-meta text-textMuted">{line.content}</span>
        <button
          type="button"
          class="gp-btn shrink-0 px-2! font-sans text-micro"
          data-size="sm"
          data-variant="ghost"
          data-diff-send-hunk
          title="Put this change in an agent's prompt, without sending it"
          onclick={() => sendHunk(index)}
        >
          <Bot size={11} />
          <span>Send to agent</span>
        </button>
      </span>
    {:else}
      <span
        class="sticky left-3 whitespace-pre text-meta {line.type === 'binary'
          ? 'text-warn'
          : line.type === 'hdr'
            ? 'font-sans font-semibold text-textPrimary'
            : 'text-textMuted'}">{line.content}</span
      >
    {/if}
  </div>
{/snippet}

{#snippet inlineRow(line: AnnotatedDiffLine, index: number)}
  {#if line.type === "add" || line.type === "del" || line.type === "ctx"}
    {@const tint = line.type === "add" ? "bg-ok/15" : line.type === "del" ? "bg-danger/15" : ""}
    <div
      class="flex w-full items-center {tint} {currentRow === index ? 'ring-1 ring-inset ring-accent/60' : ''}"
      style="height: {ROW_HEIGHT}px"
      data-diff-row={line.type}
    >
      <!-- Opaque under the tint, so code scrolling sideways does not show through the numbers. -->
      <span class="sticky left-0 flex shrink-0 self-stretch bg-background" style="z-index: {LAYERS.STICKY}">
        <span class="flex select-none items-center gap-1 self-stretch px-2 {tint}">
          {@render number(line, index, "old")}
          {@render number(line, index, "new")}
          <span class="w-2 text-center font-semibold {line.type === 'add' ? 'text-ok' : 'text-danger'}"
            >{line.type === "add" ? "+" : line.type === "del" ? "-" : ""}</span
          >
        </span>
      </span>
      {@render code(line, index)}
    </div>
  {:else}
    {@render spanRow(line, index)}
  {/if}
{/snippet}

{#snippet side(line: AnnotatedDiffLine | null, index: number, which: "old" | "new")}
  <div
    class="flex flex-1 basis-0 items-center self-stretch {!line
      ? 'bg-surfaceHover/25'
      : line.type === 'add'
        ? 'bg-ok/15'
        : line.type === 'del'
          ? 'bg-danger/15'
          : ''}"
    style="min-width: max(50%, {columnChars + gutterDigits + 6}ch)"
    data-diff-side={which}
  >
    <span class="flex shrink-0 select-none items-center gap-1 self-stretch bg-surfaceHover/30 px-2">
      {@render number(line, index, which)}
      <span class="w-2 text-center font-semibold {which === 'new' ? 'text-ok' : 'text-danger'}"
        >{line?.type === "add" ? "+" : line?.type === "del" ? "-" : ""}</span
      >
    </span>
    {#if line}<span class="pl-1">{@render code(line, index)}</span>{/if}
  </div>
{/snippet}

{#snippet splitRow(row: SplitRow, at: number)}
  {#if row.kind === "span"}
    {@render spanRow(row.line, row.index)}
  {:else}
    <div
      class="flex w-full items-center {currentRow === at ? 'ring-1 ring-inset ring-accent/60' : ''}"
      style="height: {ROW_HEIGHT}px"
      data-diff-row="split"
    >
      {@render side(row.left, row.leftIndex, "old")}
      {@render side(row.right, row.rightIndex, "new")}
    </div>
  {/if}
{/snippet}

<div
  bind:this={root}
  bind:clientWidth={paneWidth}
  class="flex min-h-0 min-w-0 flex-1 flex-col bg-background text-xs"
  data-editor-diff={path}
  data-diff-layout={split ? "split" : "inline"}
>
  <div class="relative shrink-0 gp-section-edge select-none" data-editor-diff-bar>
    <div bind:this={bar} class="gp-header-scroll">
      <div class="flex min-w-max items-center gap-1.5 px-2.5 py-1">
        <div class="gp-segmented" role="group" aria-label="Diff layout">
          <button
            type="button"
            class="gp-seg-btn"
            data-active={layout === "split"}
            aria-pressed={layout === "split"}
            title={layout === "split" && !split ? "Side by side needs a wider pane; showing inline for now" : "Old and new side by side"}
            onclick={() => setLayout("split")}>Side by side</button
          >
          <button
            type="button"
            class="gp-seg-btn"
            data-active={layout === "inline"}
            aria-pressed={layout === "inline"}
            title="One column, removed lines above added ones"
            onclick={() => setLayout("inline")}>Inline</button
          >
        </div>
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          disabled={previousRow === null}
          aria-label="Previous change"
          title="Previous change ({shortcutTextLabel('⇧F7', $hostPlatform.os)})"
          onclick={() => goToRow(previousRow)}><ArrowUp size={13} /></button
        >
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          disabled={nextRow === null}
          aria-label="Next change"
          title="Next change (F7)"
          onclick={() => goToRow(nextRow)}><ArrowDown size={13} /></button
        >
        {#if source}
          <span class="text-micro text-textMuted" data-diff-source>{source.title}</span>
        {:else if model.sections.length === 1}
          <span class="text-micro text-textMuted" data-diff-source>{SECTION_TITLES[model.sections[0].source]}</span>
        {/if}
        <span class="flex-1"></span>
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          aria-label="Read the changes again"
          title="Read the changes again"
          disabled={loading}
          onclick={() => void load(repoPath, path, source)}><RefreshCw size={12} /></button
        >
        <button type="button" class="gp-btn text-micro" data-size="sm" title={source?.openTitle ?? "Open the file at this change"} onclick={openAtCurrentChange}>
          <FileText size={11} />
          <span>Open file</span>
        </button>
        <button
          type="button"
          class="gp-btn text-micro"
          data-size="sm"
          disabled={model.lines.length === 0}
          title="Put the whole diff in an agent's prompt, without sending it"
          onclick={() => send(0, model.lines.length)}
        >
          <Bot size={11} />
          <span>Send diff to agent</span>
        </button>
      </div>
    </div>
    <ScrollCue target={bar} axis="x" />
  </div>

  {#each cuts as cut (cut.source)}
    <div class="gp-notice mx-2.5 mb-1.5 shrink-0 text-meta" data-tone="warn" role="status" data-diff-truncated>
      Only the first part of the {source ? "" : `${cut.source} `}changes is shown: {cut.reason}.
    </div>
  {/each}

  {#if error}
    <div role="alert" class="flex flex-1 flex-col items-center justify-center p-6 text-center text-xs text-danger">
      <span class="mb-1 text-sm font-semibold">Couldn't read this file's changes.</span>
      <span class="max-w-md font-mono text-meta">{error}</span>
    </div>
  {:else if !change}
    <div class="flex flex-1 items-center justify-center text-xs text-textMuted" role="status">Loading changes…</div>
  {:else if model.lines.length === 0}
    <div class="flex flex-1 items-center justify-center">
      <EmptyState
        icon={GitCompare}
        title={source?.emptyTitle ?? "No uncommitted changes"}
        hint={source?.emptyHint ?? "This file matches the last commit. New edits show up here."}
      />
    </div>
  {:else}
    <div class="flex min-h-0 flex-1 flex-col" bind:clientHeight={listHeight}>
      {#if splitModel}
        <VirtualList items={splitModel.rows} rowHeight={ROW_HEIGHT} contentWidth bind:scrollTop class="min-h-0 flex-1 font-mono">
          {#snippet row(item, index)}
            {#if item}{@render splitRow(item, index)}{/if}
          {/snippet}
        </VirtualList>
      {:else}
        <VirtualList items={model.lines} rowHeight={ROW_HEIGHT} contentWidth bind:scrollTop class="min-h-0 flex-1 font-mono">
          {#snippet row(item, index)}
            {#if item}{@render inlineRow(item, index)}{/if}
          {/snippet}
        </VirtualList>
      {/if}
    </div>
  {/if}
</div>
