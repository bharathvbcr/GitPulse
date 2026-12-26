<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The slim strip on the left of the code: change marks, or who last changed
   * each run of lines. It draws only what is near the window, at the heights
   * the code pane reports, so it follows folding, zoom and wrapped lines.
   *
   * It is one stop for Tab. Up and Down move between marks, Enter goes into
   * the card, Escape comes back.
   */
  import { tick, untrack } from "svelte";
  import { bandColor } from "../../metrics/blameTimeline";
  import type { DismissReason } from "../../ui/popover";
  import MarginCard from "./MarginCard.svelte";
  import {
    ageStrip,
    describeChange,
    describeRun,
    placeOnRows,
    rowOfSpan,
    shortAge,
    type BlameRun,
    type ChangeMark,
    type Placed,
  } from "./marginModel";
  import type { MarginSide } from "./marginPref";
  import type { MarginView } from "./marginView";

  let {
    view,
    side,
    marks,
    runs,
    visible,
    base,
    repo,
    now,
    zoomPercent,
    onStep,
    onOpenRevision,
    onFocusBack,
  }: {
    view: MarginView;
    side: Exclude<MarginSide, "off">;
    marks: readonly ChangeMark[];
    runs: readonly BlameRun[];
    /** The lines shown when some are folded, else null. */
    visible: readonly number[] | null;
    base: readonly string[];
    repo: string | null;
    now: number;
    zoomPercent: number;
    /** `from` is the place in `marks` to step from; without it, the caret's. */
    onStep: (delta: 1 | -1, from?: number) => void;
    /** `focusList`: the card had the keyboard, which goes with the version shown. */
    onOpenRevision?: (commitId: string, path: string, focusList?: boolean) => void;
    /** Hands the keyboard to the code. */
    onFocusBack: () => void;
  } = $props();

  /** Long enough to cross the strip without a card, short enough to feel direct. */
  const OPEN_MS = 150;
  /** Time to move the pointer from a mark onto its card. */
  const CLOSE_MS = 250;
  /** Half the height a deletion can be pointed at. */
  const EDGE = 5;

  const cardId = $props.id();
  let strip: HTMLDivElement | undefined = $state();
  let cardNode: HTMLElement | undefined = $state();
  let active = $state(0);
  let card = $state.raw<{ index: number; folded: boolean; x: number; y: number } | null>(null);
  let pinned = false;
  let timer: ReturnType<typeof setTimeout> | undefined;

  let changes = $derived(side === "changes");
  let items = $derived<readonly (ChangeMark | BlameRun)[]>(changes ? marks : runs);
  const changeOf = (item: ChangeMark | BlameRun) => ("kind" in item ? item : null);
  const runOf = (item: ChangeMark | BlameRun) => ("kind" in item ? null : item);

  interface Drawn extends Placed<ChangeMark | BlameRun> {
    top: number;
    height: number;
    /** Its first line is in view, not cut off by the top of the window. */
    startsHere: boolean;
  }
  let drawn = $derived.by(() => {
    const out: Drawn[] = [];
    for (const placed of placeOnRows(items, visible, view.first, view.last)) {
      const from = view.rowTop(placed.row) - view.scrollTop;
      const to = placed.rows === 0 ? from : view.rowTop(placed.row + placed.rows) - view.scrollTop;
      const top = Math.max(0, placed.rows === 0 ? from - EDGE : from);
      const bottom = Math.min(view.height, placed.rows === 0 ? from + EDGE : to);
      if (bottom > top) out.push({ ...placed, top, height: bottom - top, startsHere: from >= 0 });
    }
    return out;
  });
  let stop = $derived(drawn.some((mark) => mark.index === active) ? active : (drawn[0]?.index ?? -1));

  function nameOf(mark: Drawn): string {
    const change = changeOf(mark.item);
    const text = change ? describeChange(change) : describeRun(mark.item as BlameRun, now);
    return mark.folded ? `${text}, inside folded lines` : text;
  }

  // The marks moved or belong to another file: an open card would describe the wrong one.
  $effect(() => {
    void items;
    untrack(close);
  });
  $effect(() => () => clearTimeout(timer));

  function close(): void {
    clearTimeout(timer);
    pinned = false;
    if (card) card = null;
  }

  function open(mark: Drawn, target: HTMLElement, y?: number): void {
    clearTimeout(timer);
    const box = target.getBoundingClientRect();
    active = mark.index;
    card = { index: mark.index, folded: mark.folded, x: box.right + 6, y: Math.min(box.bottom, y ?? box.top + 20) };
  }

  function enter(mark: Drawn, event: PointerEvent): void {
    if (pinned) return;
    clearTimeout(timer);
    const target = event.currentTarget as HTMLElement;
    const y = event.clientY + 14;
    timer = setTimeout(() => open(mark, target, y), OPEN_MS);
  }

  function leaveSoon(): void {
    clearTimeout(timer);
    if (!pinned) timer = setTimeout(close, CLOSE_MS);
  }

  async function pin(mark: Drawn, event: MouseEvent): Promise<void> {
    const target = event.currentTarget as HTMLElement;
    // `detail` is 0 for a click made with the keyboard.
    const byKey = event.detail === 0;
    if (card?.index !== mark.index) open(mark, target, byKey ? undefined : event.clientY + 14);
    clearTimeout(timer);
    pinned = true;
    if (!byKey) return;
    await tick();
    (cardNode?.querySelector<HTMLElement>("button") ?? cardNode)?.focus();
  }

  function markNode(index: number): HTMLElement | null {
    return strip?.querySelector<HTMLElement>(`[data-margin-mark="${index}"]`) ?? null;
  }

  function dismiss(reason: DismissReason): void {
    const from = card?.index;
    close();
    if (reason !== "escape" || from === undefined || !cardNode?.contains(document.activeElement)) return;
    quiet = true;
    markNode(from)?.focus();
    quiet = false;
  }
  /**
   * Closes the card for something that goes on elsewhere. Its focus would go
   * with it to the top of the page, so the code gets it. True when it had it.
   */
  function leaveCard(): boolean {
    const held = cardNode?.contains(document.activeElement) ?? false;
    close();
    if (held) onFocusBack();
    return held;
  }

  /** Focus coming back from the card must not open it again. */
  let quiet = false;

  const frame = () => new Promise((resolve) => requestAnimationFrame(resolve));

  async function moveTo(index: number): Promise<void> {
    if (index < 0 || index >= items.length) return;
    close();
    if (!markNode(index)) {
      view.scrollToRow(Math.max(0, rowOfSpan(items[index], visible) - 3));
      // The scroll is reported a frame later, and closes any card open by then.
      for (let tries = 0; tries < 10 && !markNode(index); tries += 1) await frame();
      await frame();
      await frame();
    }
    active = index;
    markNode(index)?.focus();
  }

  function handleKey(event: KeyboardEvent): void {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const to =
      event.key === "ArrowDown" ? stop + 1
      : event.key === "ArrowUp" ? stop - 1
      : event.key === "Home" ? 0
      : event.key === "End" ? items.length - 1
      : null;
    if (to === null) return;
    event.preventDefault();
    event.stopPropagation();
    void moveTo(to);
  }
</script>

<div
  bind:this={strip}
  class="relative shrink-0 select-none overflow-hidden {side === 'blame-names' ? 'w-44' : 'w-2.5'}"
  role="toolbar"
  aria-orientation="vertical"
  aria-label={changes ? "Changes beside the code" : "Who last changed these lines"}
  tabindex="-1"
  data-testid="code-margin"
  data-margin-side={side}
  onkeydown={handleKey}
  onpointerdown={(event) => {
    // Keeps focus, and with it the caret, in the editor.
    event.preventDefault();
  }}
  onwheel={(event) => view.scrollBy(event.deltaY)}
>
  {#each drawn as mark (mark.index)}
    {@const change = changeOf(mark.item)}
    {@const run = runOf(mark.item)}
    <button
      type="button"
      class="absolute inset-x-0 flex cursor-pointer items-start text-left hover:bg-surfaceHover focus-visible:bg-surfaceHover"
      style="top: {mark.top}px; height: {mark.height}px;"
      tabindex={mark.index === stop ? 0 : -1}
      aria-label={nameOf(mark)}
      aria-haspopup="dialog"
      aria-expanded={card?.index === mark.index}
      aria-describedby={card?.index === mark.index ? cardId : undefined}
      data-margin-mark={mark.index}
      data-margin-kind={mark.folded ? "folded" : (change?.kind ?? (run?.line ? "commit" : "uncommitted"))}
      onpointerenter={(event) => enter(mark, event)}
      onpointerleave={leaveSoon}
      onclick={(event) => void pin(mark, event)}
      onfocus={(event) => {
        if (!quiet && event.currentTarget.matches(":focus-visible")) open(mark, event.currentTarget);
      }}
      onblur={(event) => {
        if (!pinned && !cardNode?.contains(event.relatedTarget as Node | null)) close();
      }}
    >
      {#if change}
        <span class="mark {mark.folded ? 'folded' : change.kind}" data-tone={change.kind}></span>
      {:else if run}
        {@const age = ageStrip(run, now)}
        <span
          class="age {run.line ? '' : 'uncommitted'}"
          style="width: {age.width}px; {age.band ? `background-color: ${bandColor(age.band, 'fill')}` : ''}"
        ></span>
        {#if mark.startsHere}<span class="first" aria-hidden="true"></span>{/if}
        {#if side === "blame-names"}
          <span
            class="flex min-w-0 flex-1 gap-2 pl-1.5 pr-2 font-sans text-textMuted"
            style="line-height: {Math.max(1, view.rowTop(mark.row + 1) - view.rowTop(mark.row))}px; font-size: calc(var(--text-micro) * {zoomPercent / 100});"
          >
            <span class="min-w-0 flex-1 truncate {run.line ? '' : 'italic'}">{run.line?.author_name ?? "Not committed"}</span>
            {#if run.line}<span class="shrink-0 tabular-nums">{shortAge(run.line.timestamp, now)}</span>{/if}
          </span>
        {/if}
      {/if}
    </button>
  {/each}
</div>

{#if card && items[card.index]}
  <MarginCard
    id={cardId}
    bind:node={cardNode}
    change={changeOf(items[card.index])}
    run={runOf(items[card.index])}
    folded={card.folded}
    {base}
    {repo}
    x={card.x}
    y={card.y}
    onStep={(delta) => {
      // From the change the card is about, wherever the caret is.
      const from = changes ? card?.index : undefined;
      leaveCard();
      onStep(delta, from);
    }}
    onOpenRevision={onOpenRevision && ((commitId, path) => onOpenRevision(commitId, path, leaveCard()))}
    onLeave={close}
    onDismiss={dismiss}
    onHover={(over) => (over ? clearTimeout(timer) : leaveSoon())}
  />
{/if}

<style>
  /* Each kind has its own shape as well as its own colour: a solid bar for
     added lines, a broken one for changed lines, a wedge where lines went. */
  .mark {
    position: absolute;
    inset-block: 0;
    left: 3px;
    width: 4px;
  }
  .added {
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-ok));
  }
  .modified {
    background: repeating-linear-gradient(rgb(var(--c-warn)) 0 4px, transparent 4px 6px);
  }
  .deleted {
    width: 7px;
    background: rgb(var(--c-danger));
    clip-path: polygon(0 0, 100% 50%, 0 100%);
  }
  .folded {
    inset-block: 35%;
    left: 2px;
    width: 6px;
    border-radius: var(--gp-r-full);
    background: rgb(var(--c-text-muted));
  }
  .age {
    flex: none;
    align-self: stretch;
  }
  .uncommitted {
    background: repeating-linear-gradient(rgb(var(--c-text-muted)) 0 2px, transparent 2px 5px);
  }
  .first {
    position: absolute;
    left: 0;
    top: 0;
    width: 10px;
    height: 1px;
    background: rgb(var(--c-text-muted));
  }
  @media (forced-colors: active) {
    .mark,
    .age,
    .first {
      forced-color-adjust: none;
    }
  }
</style>
