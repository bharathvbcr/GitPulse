<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What one mark in the margin says: the lines a change replaced, or the
   * commit a line came from. `MarginStrip` opens and closes it.
   */
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import History from "@lucide/svelte/icons/history";
  import { createAsyncGuard } from "../../async/guard";
  import { portal } from "../../dom/portal";
  import { plural, shortHash } from "../../format";
  import { hostPlatform } from "../../stores/platformStore";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { popover, popoverExit, type DismissReason, type PopoverOptions } from "../../ui/popover";
  import { timestampFormat } from "../../ui/timestampFormat";
  import { describeChange, previousLines, type BlameRun, type ChangeMark } from "./marginModel";
  import { changeStepForKey, NEXT_CHANGE_KEYS, PREVIOUS_CHANGE_KEYS } from "./marginKeys";
  import { readCommitSummary, type Answer } from "./marginReads";

  let {
    id,
    change = null,
    run = null,
    folded = false,
    base = [],
    repo,
    x,
    y,
    node = $bindable(),
    onStep,
    onOpenRevision,
    onLeave,
    onDismiss,
    onHover,
  }: {
    id: string;
    /** Exactly one of `change` and `run` is set. */
    change?: ChangeMark | null;
    run?: BlameRun | null;
    folded?: boolean;
    /** The version `change` compares with. */
    base?: readonly string[];
    repo: string | null;
    x: number;
    y: number;
    node?: HTMLElement;
    onStep: (delta: 1 | -1) => void;
    onOpenRevision?: (commitId: string, path: string) => void;
    /** The History page is about to be shown. */
    onLeave: () => void;
    onDismiss: (reason: DismissReason) => void;
    /** The pointer is over the card, which keeps it open. */
    onHover: (over: boolean) => void;
  } = $props();

  let line = $derived(run?.line ?? null);
  let before = $derived(change ? previousLines(base, change) : null);
  let previous = $derived(line?.previous_commit && line.previous_path ? { commit: line.previous_commit, path: line.previous_path } : null);

  let summary = $state<Answer<string> | null>(null);
  $effect(() => {
    const commit = line?.commit_id;
    summary = null;
    if (!commit || !repo) return;
    const guard = createAsyncGuard();
    void readCommitSummary(repo, commit).then((answer) => {
      if (guard.isLive()) summary = answer;
    });
    return () => guard.cancel();
  });

  const options = $derived<PopoverOptions>({
    anchor: { kind: "point", x, y },
    estimate: { width: 320, height: 140 },
    inset: 8,
    // The size follows what is shown, so it is placed again when that changes.
    revision: `${summary?.value ?? summary?.note}|${change?.baseStart}|${change?.baseEnd}`,
    dismiss: { inside: "[data-margin-card], [data-margin-mark]", pointer: "pointerdown", escape: "capture", scroll: true, resize: true },
    onDismiss,
  });

  function openCommit(commitId: string) {
    onLeave();
    repoStore.inspectCommitInHistory(commitId);
  }

  /**
   * The card is drawn outside the editor, so the editor's keys don't reach it,
   * and the next Tab stop after its last button would be the top of the page.
   */
  function handleKey(event: KeyboardEvent) {
    const step = changeStepForKey(event);
    if (step !== null) {
      event.preventDefault();
      event.stopPropagation();
      onStep(step);
      return;
    }
    if (event.key !== "Tab" || event.altKey || event.ctrlKey || event.metaKey) return;
    const buttons = [...(node?.querySelectorAll<HTMLElement>("button") ?? [])];
    const edge = event.shiftKey ? buttons[0] : buttons[buttons.length - 1];
    if (edge !== undefined && document.activeElement !== edge && document.activeElement !== node) return;
    if (document.activeElement === node && buttons.length > 0 && !event.shiftKey) return;
    // Out of the card is back to its mark, as with Escape.
    event.preventDefault();
    event.stopPropagation();
    onDismiss("escape");
  }
</script>

<div
  bind:this={node}
  use:portal={"body"}
  use:popover={options} out:popoverExit
  {id}
  data-margin-card
  data-testid="margin-card"
  class="fixed gp-menu gp-pop flex w-max min-w-56 max-w-[min(32rem,calc(100vw-16px))] flex-col gap-1.5 p-2.5 font-sans text-meta"
  style="z-index: {LAYERS.MENU}"
  role="dialog"
  aria-label={change ? describeChange(change) : line ? `Last change to this line, by ${line.author_name}` : "Not committed yet"}
  tabindex="-1"
  onkeydown={handleKey}
  onpointerenter={() => onHover(true)}
  onpointerleave={() => onHover(false)}
>
  {#if change && before}
    <p class="font-semibold text-textPrimary">{describeChange(change)}{folded ? ", inside folded lines" : ""}</p>
    {#if before.lines.length > 0}
      <p class="text-textMuted">{change.kind === "deleted" ? "Deleted lines" : "Before"}</p>
      <pre class="max-h-48 overflow-auto gp-scroll rounded-lg bg-danger/10 px-2 py-1 font-mono text-textPrimary" data-testid="margin-previous">{before.lines.join("\n")}</pre>
      {#if before.omitted > 0}
        <p class="text-textMuted">And {plural(before.omitted, "more line")}.</p>
      {/if}
    {/if}
    <div class="flex gap-1.5">
      <button type="button" class="gp-btn" data-size="sm" onclick={() => onStep(-1)}>
        <ArrowUp size={11} /> Previous change
        <span class="gp-keycap text-micro!">{shortcutTextLabel(PREVIOUS_CHANGE_KEYS, $hostPlatform.os)}</span>
      </button>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => onStep(1)}>
        <ArrowDown size={11} /> Next change
        <span class="gp-keycap text-micro!">{shortcutTextLabel(NEXT_CHANGE_KEYS, $hostPlatform.os)}</span>
      </button>
    </div>
  {:else if line}
    <p class="flex items-baseline justify-between gap-4">
      <span class="truncate font-semibold text-textPrimary" title={line.author_email}>{line.author_name}</span>
      <span class="shrink-0 text-textMuted">{$timestampFormat.text(line.timestamp)} · {$timestampFormat.title(line.timestamp)}</span>
    </p>
    <p class="wrap-break-word text-textPrimary" data-testid="margin-summary">
      {#if !summary}
        <span class="text-textMuted">Reading the commit message…</span>
      {:else if summary.value === null}
        <span class="text-warn">{summary.note}</span>
      {:else}
        {summary.value || "(no message)"}
      {/if}
    </p>
    <p class="select-text font-mono text-textMuted" title={line.commit_id}>{shortHash(line.commit_id, 10)}</p>
    <div class="flex flex-wrap gap-1.5">
      <!-- History shows the open repository, so a file from another checkout has no commit to open there. -->
      {#if repo !== null && repo === $currentRepoPath}
        <button type="button" class="gp-btn" data-size="sm" onclick={() => openCommit(line.commit_id)}>
          <GitCommit size={11} /> Open commit
        </button>
      {/if}
      {#if onOpenRevision && previous}
        <button type="button" class="gp-btn" data-size="sm" onclick={() => onOpenRevision(previous.commit, previous.path)}>
          <History size={11} /> Show file before this change
        </button>
      {/if}
    </div>
  {:else}
    <p class="font-semibold text-textPrimary">Not committed yet</p>
    <p class="text-textMuted">These lines differ from the last commit.</p>
  {/if}
</div>
