<script lang="ts">
  import {
    Bot,
    Columns2,
    FileCode2,
    GitCompareArrows,
    Globe,
    KanbanSquare,
    ListChecks,
    Terminal,
    ExternalLink,
  } from "@lucide/svelte";
  import type { LayoutNode, PaneKind } from "../layouts/types";
  import SplitLayoutNode from "./SplitLayoutNode.svelte";

  let {
    node,
    onOpenPane,
  }: {
    node: LayoutNode;
    onOpenPane?: (kind: PaneKind, paneId: string) => void;
  } = $props();

  let ratio = $state(0.5);
  let containerEl: HTMLDivElement | undefined = $state();
  let dragging = $state(false);

  $effect(() => {
    if (node.type === "split") {
      ratio = Math.max(0.1, Math.min(0.9, node.ratio));
    }
  });

  function startDrag(event: PointerEvent) {
    if (node.type !== "split" || !containerEl) return;
    event.preventDefault();
    dragging = true;
    const dir = node.direction;
    const rect = containerEl.getBoundingClientRect();

    const onMove = (moveEvent: PointerEvent) => {
      const next =
        dir === "horizontal"
          ? (moveEvent.clientX - rect.left) / Math.max(1, rect.width)
          : (moveEvent.clientY - rect.top) / Math.max(1, rect.height);
      ratio = Math.max(0.1, Math.min(0.9, Math.round(next * 100) / 100));
    };

    const onUp = () => {
      dragging = false;
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  }

  function onDividerKeydown(event: KeyboardEvent) {
    if (node.type !== "split") return;
    const step = 0.05;
    if (
      (node.direction === "horizontal" && event.key === "ArrowLeft") ||
      (node.direction === "vertical" && event.key === "ArrowUp")
    ) {
      event.preventDefault();
      ratio = Math.max(0.1, Math.round((ratio - step) * 100) / 100);
    } else if (
      (node.direction === "horizontal" && event.key === "ArrowRight") ||
      (node.direction === "vertical" && event.key === "ArrowDown")
    ) {
      event.preventDefault();
      ratio = Math.min(0.9, Math.round((ratio + step) * 100) / 100);
    }
  }

  const PANE_META: Record<PaneKind, { label: string; summary: string }> = {
    terminal: { label: "Terminal", summary: "Interactive shell and command execution surface" },
    diff: { label: "Diff", summary: "Working tree and commit diff inspection surface" },
    code: { label: "Code", summary: "Repository file explorer and code viewer surface" },
    agents: { label: "Agents", summary: "Live agent sessions and orchestration surface" },
    kanban: { label: "Kanban", summary: "Worktree and agent task board surface" },
    tasks: { label: "Tasks", summary: "Structured task list and issue queue surface" },
    browser: { label: "Browser", summary: "Embedded local preview browser surface" },
  };
</script>

{#if node.type === "split"}
  <div
    bind:this={containerEl}
    class="flex flex-1 min-w-0 min-h-0 {node.direction === 'horizontal' ? 'flex-row' : 'flex-col'}"
    data-layout-split={node.direction}
  >
    <div class="flex min-w-0 min-h-0" style="flex: {ratio} 1 0%;">
      <SplitLayoutNode node={node.first} {onOpenPane} />
    </div>
    <button
      type="button"
      aria-label="Resize {node.direction} split"
      class="shrink-0 bg-edge hover:bg-accent/50 transition-colors {node.direction === 'horizontal'
        ? 'w-1 cursor-col-resize'
        : 'h-1 cursor-row-resize'} {dragging ? 'bg-accent' : ''}"
      onpointerdown={startDrag}
      onkeydown={onDividerKeydown}
    ></button>
    <div class="flex min-w-0 min-h-0" style="flex: {1 - ratio} 1 0%;">
      <SplitLayoutNode node={node.second} {onOpenPane} />
    </div>
  </div>
{:else}
  {@const meta = PANE_META[node.kind]}
  <section
    class="flex-1 flex flex-col min-w-0 min-h-0 rounded-xl border border-edge bg-surface/60 overflow-hidden m-1"
    data-layout-pane-id={node.id}
    data-layout-pane-kind={node.kind}
  >
    <header class="flex items-center justify-between gap-2 px-3 py-1.5 bg-background/60 shrink-0">
      <div class="flex items-center gap-1.5 min-w-0">
        {#if node.kind === "terminal"}
          <Terminal size={13} class="text-accent shrink-0" />
        {:else if node.kind === "diff"}
          <GitCompareArrows size={13} class="text-accent shrink-0" />
        {:else if node.kind === "code"}
          <FileCode2 size={13} class="text-accent shrink-0" />
        {:else if node.kind === "agents"}
          <Bot size={13} class="text-accent shrink-0" />
        {:else if node.kind === "kanban"}
          <KanbanSquare size={13} class="text-accent shrink-0" />
        {:else if node.kind === "tasks"}
          <ListChecks size={13} class="text-accent shrink-0" />
        {:else if node.kind === "browser"}
          <Globe size={13} class="text-accent shrink-0" />
        {:else}
          <Columns2 size={13} class="text-accent shrink-0" />
        {/if}
        <span class="text-xs font-semibold text-textPrimary truncate">{node.title ?? meta.label}</span>
        <span class="text-micro text-textMuted px-1.5 py-0.5 rounded-full border border-edge bg-background/50">
          {meta.label}
        </span>
      </div>
      {#if onOpenPane}
        <button
          type="button"
          class="gp-btn text-micro"
          data-size="xs"
          onclick={() => onOpenPane(node.kind, node.id)}
        >
          <ExternalLink size={11} />
          <span>Focus</span>
        </button>
      {/if}
    </header>
    <div class="flex-1 flex flex-col justify-center items-center gap-2 p-4 text-center min-h-0 overflow-auto">
      <p class="text-xs font-medium text-textPrimary">{node.title ?? meta.label}</p>
      <p class="text-micro text-textMuted max-w-xs">{meta.summary}</p>
      {#if node.agent}
        <div class="text-micro font-mono px-2 py-1 rounded-lg border border-edge bg-background/70 text-textPrimary">
          agent: {node.agent}
        </div>
      {/if}
      {#if node.command && node.command.length > 0}
        <div class="text-micro font-mono px-2 py-1 rounded-lg border border-edge bg-background/70 text-textPrimary">
          $ {node.command.join(" ")}
        </div>
      {/if}
      {#if node.cwd}
        <div class="text-micro font-mono text-textMuted">cwd: {node.cwd}</div>
      {/if}
    </div>
  </section>
{/if}
