<script lang="ts">
  /**
   * Floating trigger completion menu rendered above or below a Mavi composer
   * when `/`, `@`, or `&` is active at the caret. Keyboard navigation stays
   * owned by the parent textarea so typing is never interrupted.
   */
  import {
    ArrowUpRight,
    Eraser,
    FileCode2,
    FileDiff,
    GitBranch,
    Minimize2,
    Plus,
    Power,
    RefreshCw,
    SlidersHorizontal,
    Sparkles,
    Square,
    Terminal,
    Wrench,
    X,
  } from "@lucide/svelte";
  import { LAYERS } from "../../ui/layers";
  import LauncherIcon from "../LauncherIcon.svelte";
  import type {
    ActiveTrigger,
    AgentModelOption,
    FileMatchItem,
    SlashCategoryFilter,
    SlashCommandItem,
  } from "../../mavi/composerTriggers";

  let {
    trigger,
    commands,
    commandsLoading = false,
    selectedCategory = "all",
    onSelectCategory,
    files,
    filesLoading = false,
    agentModels,
    modelsLoading = false,
    selectedIndex,
    placement = "above",
    onSelectCommand,
    onSelectFile,
    onSelectAgentModel,
    onHoverIndex,
    onClose,
  }: {
    trigger: ActiveTrigger | null;
    commands: readonly SlashCommandItem[];
    commandsLoading?: boolean;
    selectedCategory?: SlashCategoryFilter;
    onSelectCategory?: (category: SlashCategoryFilter) => void;
    files: readonly FileMatchItem[];
    filesLoading?: boolean;
    agentModels: readonly AgentModelOption[];
    modelsLoading?: boolean;
    selectedIndex: number;
    placement?: "above" | "below";
    onSelectCommand: (cmd: SlashCommandItem) => void;
    onSelectFile: (path: string) => void;
    onSelectAgentModel: (opt: AgentModelOption) => void;
    onHoverIndex: (index: number) => void;
    onClose: () => void;
  } = $props();

  let listEl: HTMLDivElement | undefined = $state();

  const CATEGORY_TABS: readonly { id: SlashCategoryFilter; label: string }[] = [
    { id: "all", label: "All" },
    { id: "agent", label: "Agent" },
    { id: "skills", label: "Skills" },
    { id: "mavi", label: "Mavi" },
  ];

  const COMMAND_ICONS: Record<string, typeof Sparkles> = {
    new: Plus,
    changes: FileDiff,
    terminal: Terminal,
    handoff: ArrowUpRight,
    stop: Square,
    customize: SlidersHorizontal,
    clear: Eraser,
    end: Power,
    worktree: GitBranch,
    diff: FileDiff,
    fix: Wrench,
    refactor: RefreshCw,
    compact: Minimize2,
  };

  let categoryTitle = $derived(
    trigger?.kind === "/" ? "Commands" : trigger?.kind === "@" ? "Files" : "Agents & models",
  );

  interface HighlightSegment {
    text: string;
    matched: boolean;
  }

  function highlightSegments(
    text: string,
    indices: readonly number[] | undefined,
    offset = 0,
  ): HighlightSegment[] {
    if (!text) return [];
    if (!indices || indices.length === 0) return [{ text, matched: false }];
    const set = new Set<number>();
    for (const idx of indices) {
      const local = idx - offset;
      if (local >= 0 && local < text.length) set.add(local);
    }
    if (set.size === 0) return [{ text, matched: false }];

    const segments: HighlightSegment[] = [];
    let current = "";
    let currentMatched = set.has(0);
    for (let i = 0; i < text.length; i += 1) {
      const matched = set.has(i);
      if (matched !== currentMatched) {
        if (current) segments.push({ text: current, matched: currentMatched });
        current = text[i];
        currentMatched = matched;
      } else {
        current += text[i];
      }
    }
    if (current) segments.push({ text: current, matched: currentMatched });
    return segments;
  }

  function commandGroupTitle(cmd: SlashCommandItem): string {
    if (cmd.source === "Waylode") return "Waylode skills";
    if (cmd.source === "Mavi") return "Mavi actions";
    return "Workspace & session commands";
  }

  function sourceTone(source: SlashCommandItem["source"]): "accent" | "info" | "neutral" {
    if (source === "Waylode") return "accent";
    if (source === "Workspace" || source === "Session" || source === "Agent") return "info";
    return "neutral";
  }

  function splitPath(path: string): { dir: string; name: string; nameOffset: number } {
    const slash = path.lastIndexOf("/");
    if (slash < 0) return { dir: "", name: path, nameOffset: 0 };
    return { dir: path.slice(0, slash + 1), name: path.slice(slash + 1), nameOffset: slash + 1 };
  }

  $effect(() => {
    const idx = selectedIndex;
    if (!trigger || !listEl) return;
    const active = listEl.querySelector<HTMLElement>(`[data-trigger-index="${idx}"]`);
    active?.scrollIntoView({ block: "nearest" });
  });
</script>

{#if trigger}
  <div
    class="mavi-trigger-menu gp-menu shadow-float"
    class:mavi-trigger-below={placement === "below"}
    style:z-index={LAYERS.MENU}
    data-testid="mavi-trigger-menu"
    data-trigger-kind={trigger.kind}
  >
    <div class="flex items-center justify-between gap-2 rounded-lg bg-background/50 px-2.5 py-1.5 mb-1">
      <span class="text-meta font-semibold text-textPrimary shrink-0">{categoryTitle}</span>
      <div class="flex items-center gap-1.5 min-w-0">
        {#if (trigger.kind === "/" && commandsLoading && commands.length > 0) || (trigger.kind === "@" && filesLoading && files.length > 0) || (trigger.kind === "&" && modelsLoading && agentModels.length > 0)}
          <span class="text-micro text-textMuted shrink-0">Refreshing…</span>
        {/if}
        <span class="text-micro text-textMuted font-mono truncate">↑↓ navigate · ↵ select · Esc close</span>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          aria-label="Close trigger menu"
          title="Close menu"
          onmousedown={(e) => e.preventDefault()}
          onclick={onClose}
        >
          <X size={11} aria-hidden="true" />
        </button>
      </div>
    </div>

    {#if trigger.kind === "/" && onSelectCategory}
      <div class="px-1.5 pb-1.5 mb-1" role="tablist" aria-label="Command categories">
        <div class="inline-flex items-center gap-0.5 p-0.5 rounded-lg bg-background/60 border border-border/35">
          {#each CATEGORY_TABS as tab (tab.id)}
            <button
              type="button"
              role="tab"
              aria-selected={selectedCategory === tab.id}
              data-testid={`mavi-cmd-tab-${tab.id}`}
              class="mavi-cat-tab px-2.5 py-0.5 rounded-md text-micro font-medium transition-colors"
              class:mavi-cat-tab-active={selectedCategory === tab.id}
              onmousedown={(e) => e.preventDefault()}
              onclick={() => onSelectCategory(tab.id)}
            >
              {tab.label}
            </button>
          {/each}
        </div>
      </div>
    {/if}

    <div
      bind:this={listEl}
      class="mavi-trigger-list"
      role="listbox"
      aria-label={categoryTitle}
    >
      {#if trigger.kind === "/"}
        {#if commands.length === 0}
          <div class="px-2.5 py-2 text-meta text-textMuted">
            {commandsLoading ? "Loading commands…" : "No matching commands"}
          </div>
        {:else}
          {#each commands as cmd, i (cmd.id)}
            {@const Icon = COMMAND_ICONS[cmd.id] ?? Sparkles}
            {@const group = commandGroupTitle(cmd)}
            {@const prevGroup = i > 0 ? commandGroupTitle(commands[i - 1]) : null}
            {#if group !== prevGroup}
              <div
                class="px-2.5 pt-1.5 pb-0.5 text-micro font-medium text-textMuted"
                class:mavi-group-divider={i > 0}
              >
                {group}
              </div>
            {/if}
            <button
              type="button"
              role="option"
              aria-selected={i === selectedIndex}
              data-trigger-index={i}
              data-command-id={cmd.id}
              class="gp-menu-item mavi-cmd-row"
              class:mavi-cmd-row-selected={i === selectedIndex}
              class:bg-surfaceHover={i === selectedIndex}
              onmousedown={(e) => e.preventDefault()}
              onmouseenter={() => onHoverIndex(i)}
              onclick={() => onSelectCommand(cmd)}
            >
              <Icon size={13} class="text-textMuted shrink-0 mt-0.5" aria-hidden="true" />
              <div class="min-w-0 flex-1 text-left">
                <div class="flex items-baseline gap-2 flex-wrap">
                  <span class="font-mono text-xs font-medium text-textPrimary shrink-0">
                    {#each highlightSegments(cmd.command, cmd.matchIndices, 0) as seg}
                      {#if seg.matched}<span class="mavi-match">{seg.text}</span>{:else}{seg.text}{/if}
                    {/each}
                  </span>
                  {#if cmd.argumentHint}
                    <span class="font-mono text-micro text-textMuted truncate">{cmd.argumentHint}</span>
                  {/if}
                </div>
                <p class="text-meta text-textMuted truncate mt-0.5">{cmd.description}</p>
              </div>
              <span
                class="gp-chip shrink-0"
                data-kind="label"
                data-tone={sourceTone(cmd.source)}
              >
                {cmd.source}
              </span>
            </button>
          {/each}
        {/if}
      {:else if trigger.kind === "@"}
        {#if filesLoading && files.length === 0}
          <div class="px-2.5 py-2 text-meta text-textMuted">Listing files…</div>
        {:else if files.length === 0}
          <div class="px-2.5 py-2 text-meta text-textMuted">No matching files</div>
        {:else}
          {#each files as file, i (file.path)}
            {@const parts = splitPath(file.path)}
            <button
              type="button"
              role="option"
              aria-selected={i === selectedIndex}
              data-trigger-index={i}
              class="gp-menu-item"
              class:bg-surfaceHover={i === selectedIndex}
              onmousedown={(e) => e.preventDefault()}
              onmouseenter={() => onHoverIndex(i)}
              onclick={() => onSelectFile(file.path)}
            >
              <FileCode2 size={13} class="text-textMuted shrink-0" aria-hidden="true" />
              <span class="flex items-baseline min-w-0 flex-1 font-mono">
                {#if parts.dir}
                  <span class="truncate min-w-0 text-meta text-textMuted">
                    {#each highlightSegments(parts.dir, file.indices, 0) as seg}
                      {#if seg.matched}<span class="mavi-match">{seg.text}</span>{:else}{seg.text}{/if}
                    {/each}
                  </span>
                {/if}
                <span class="shrink-0 text-xs font-medium text-textPrimary">
                  {#each highlightSegments(parts.name, file.indices, parts.nameOffset) as seg}
                    {#if seg.matched}<span class="mavi-match">{seg.text}</span>{:else}{seg.text}{/if}
                  {/each}
                </span>
              </span>
            </button>
          {/each}
        {/if}
      {:else}
        {#if modelsLoading && agentModels.length === 0}
          <div class="px-2.5 py-2 text-meta text-textMuted">Loading models…</div>
        {:else if agentModels.length === 0}
          <div class="px-2.5 py-2 text-meta text-textMuted">No matching agents or models</div>
        {:else}
          {#each agentModels as opt, i (opt.id)}
            <button
              type="button"
              role="option"
              aria-selected={i === selectedIndex}
              data-trigger-index={i}
              class="gp-menu-item"
              class:bg-surfaceHover={i === selectedIndex}
              onmousedown={(e) => e.preventDefault()}
              onmouseenter={() => onHoverIndex(i)}
              onclick={() => onSelectAgentModel(opt)}
            >
              <LauncherIcon kind={opt.agent} size={13} />
              <span class="text-xs font-medium text-textPrimary shrink-0">{opt.label}</span>
              <span
                class="gp-chip shrink-0"
                data-kind="label"
                data-tone={opt.agent === "agy" ? "info" : "neutral"}
              >
                {opt.agentLabel}
              </span>
              <span class="text-meta text-textMuted truncate flex-1 min-w-0">{opt.detail}</span>
            </button>
          {/each}
        {/if}
      {/if}
    </div>
  </div>
{/if}

<style>
  .mavi-trigger-menu {
    position: absolute;
    bottom: 100%;
    left: 0;
    right: 0;
    margin-bottom: 6px;
  }

  .mavi-trigger-below {
    top: 100%;
    bottom: auto;
    margin-top: 6px;
    margin-bottom: 0;
  }

  .mavi-trigger-list {
    max-height: 18rem;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .mavi-cat-tab {
    color: rgb(var(--c-text-muted));
    border: 1px solid transparent;
  }

  .mavi-cat-tab:hover {
    color: rgb(var(--c-text));
  }

  .mavi-cat-tab-active {
    background: rgb(var(--c-accent) / 0.16);
    color: rgb(var(--c-accent));
    border-color: rgb(var(--c-accent) / 0.35);
    font-weight: 600;
  }

  .mavi-group-divider {
    border-top: 1px solid rgb(var(--c-border) / 0.35);
    margin-top: 4px;
    padding-top: 8px;
  }

  .mavi-cmd-row {
    align-items: flex-start;
    padding-top: 6px;
    padding-bottom: 6px;
    border: 1px solid transparent;
  }

  .mavi-cmd-row-selected {
    border-color: rgb(var(--c-accent) / 0.35);
  }

  .mavi-match {
    color: rgb(var(--c-accent));
    font-weight: 600;
  }
</style>
