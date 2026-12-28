<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Floating trigger completion menu rendered above a Mavi composer when `/`,
   * `@`, or `&` is active at the caret. Keyboard navigation stays owned by the
   * parent textarea so typing is never interrupted.
   */
  import ArrowUpRight from "@lucide/svelte/icons/arrow-up-right";
  import CornerDownRight from "@lucide/svelte/icons/corner-down-right";
  import Eraser from "@lucide/svelte/icons/eraser";
  import FileCode2 from "@lucide/svelte/icons/file-code-2";
  import FileDiff from "@lucide/svelte/icons/file-diff";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import Minimize2 from "@lucide/svelte/icons/minimize-2";
  import Plug from "@lucide/svelte/icons/plug";
  import Plus from "@lucide/svelte/icons/plus";
  import Power from "@lucide/svelte/icons/power";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Shuffle from "@lucide/svelte/icons/shuffle";
  import SlidersHorizontal from "@lucide/svelte/icons/sliders-horizontal";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import Square from "@lucide/svelte/icons/square";
  import Terminal from "@lucide/svelte/icons/terminal";
  import Wrench from "@lucide/svelte/icons/wrench";
  import X from "@lucide/svelte/icons/x";
  import { LAYERS } from "../../ui/layers";
  import MaviProviderIcon from "./MaviProviderIcon.svelte";
  import {
    slashCommandGroupOf,
    triggerOptionId,
    type ActiveTrigger,
    type AgentModelOption,
    type SlashCommandGroup,
    type SlashCommandItem,
    type SlashCommandOrigin,
  } from "../../mavi/composerTriggers";

  let {
    trigger,
    listboxId,
    commands,
    commandsError = null,
    files,
    filesLoading = false,
    filesError = null,
    agentModels,
    modelsLoading = false,
    modelsError = null,
    selectedIndex,
    placement = "above",
    onSelectCommand,
    onSelectFile,
    onSelectAgentModel,
    onRetryFiles,
    onRetryModels,
    onHoverIndex,
    onClose,
  }: {
    trigger: ActiveTrigger | null;
    /** Names the list for the message box's `aria-controls`, and prefixes its options' ids. */
    listboxId: string;
    commands: readonly SlashCommandItem[];
    commandsError?: string | null;
    files: readonly string[];
    filesLoading?: boolean;
    filesError?: string | null;
    agentModels: readonly AgentModelOption[];
    modelsLoading?: boolean;
    modelsError?: string | null;
    selectedIndex: number;
    placement?: "above" | "below";
    onSelectCommand: (cmd: SlashCommandItem) => void;
    onSelectFile: (path: string) => void;
    onSelectAgentModel: (opt: AgentModelOption) => void;
    onRetryFiles?: () => void;
    onRetryModels?: () => void;
    onHoverIndex: (index: number) => void;
    onClose: () => void;
  } = $props();

  let listEl: HTMLDivElement | undefined = $state();

  const COMMAND_ICONS: Record<string, typeof Sparkles> = {
    new: Plus,
    changes: FileDiff,
    mcp: Plug,
    terminal: Terminal,
    handoff: ArrowUpRight,
    delegate: CornerDownRight,
    continue: Shuffle,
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

  const GROUP_LABEL: Record<SlashCommandGroup, string> = {
    actions: "Built-in Actions",
    commands: "Project Commands",
    skills: "Skills",
  };

  const ORIGIN_LABEL: Record<SlashCommandOrigin, string> = {
    repo: "Repo",
    user: "User",
    plugin: "Plugin",
    runtime: "Runtime",
  };

  let categoryTitle = $derived(
    trigger?.kind === "/" ? "Commands" : trigger?.kind === "@" ? "Files" : "Agents & models",
  );

  function splitPath(path: string): { dir: string; name: string } {
    const slash = path.lastIndexOf("/");
    if (slash < 0) return { dir: "", name: path };
    return { dir: path.slice(0, slash + 1), name: path.slice(slash + 1) };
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
        {#if (trigger.kind === "@" && filesLoading && files.length > 0) || (trigger.kind === "&" && modelsLoading && agentModels.length > 0)}
          <span class="text-micro text-textMuted shrink-0">Refreshing…</span>
        {/if}
        <span class="text-micro text-textMuted truncate">↑↓ navigate · ↵ select · Esc close</span>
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

    {#if trigger.kind === "/" && commandsError}
      <div class="rounded-lg bg-background/50 px-2.5 py-1.5 mb-1" role="alert" data-testid="mavi-trigger-commands-error">
        <span class="text-micro text-warn leading-snug">Couldn't read this repository's commands: {commandsError}</span>
      </div>
    {:else if trigger.kind === "@" && filesError}
      <div
        class="flex items-center justify-between gap-2 rounded-lg bg-background/50 px-2.5 py-1.5 mb-1"
        role="alert"
        data-testid="mavi-trigger-files-error"
      >
        <span class="text-micro text-warn leading-snug min-w-0 flex-1">{filesError}</span>
        {#if onRetryFiles}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-variant="ghost"
            data-size="sm"
            disabled={filesLoading}
            data-testid="mavi-trigger-retry-files"
            onmousedown={(e) => e.preventDefault()}
            onclick={onRetryFiles}
          >
            <RefreshCw size={11} class={filesLoading ? "animate-spin" : ""} aria-hidden="true" />
            <span>Try again</span>
          </button>
        {/if}
      </div>
    {:else if trigger.kind === "&" && modelsError}
      <div
        class="flex items-center justify-between gap-2 rounded-lg bg-background/50 px-2.5 py-1.5 mb-1"
        role="alert"
        data-testid="mavi-trigger-models-error"
      >
        <span class="text-micro text-warn leading-snug min-w-0 flex-1">{modelsError}</span>
        {#if onRetryModels}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-variant="ghost"
            data-size="sm"
            disabled={modelsLoading}
            data-testid="mavi-trigger-retry-models"
            onmousedown={(e) => e.preventDefault()}
            onclick={onRetryModels}
          >
            <RefreshCw size={11} class={modelsLoading ? "animate-spin" : ""} aria-hidden="true" />
            <span>Try again</span>
          </button>
        {/if}
      </div>
    {/if}

    <div
      bind:this={listEl}
      id={listboxId}
      class="mavi-trigger-list"
      role="listbox"
      aria-label={categoryTitle}
    >
      {#if trigger.kind === "/"}
        {#if commands.length === 0}
          <div class="px-2.5 py-2 text-meta text-textMuted">No matching commands</div>
        {:else}
          {#each commands as cmd, i (cmd.id)}
            {@const group = slashCommandGroupOf(cmd)}
            {@const showGroup = i === 0 || slashCommandGroupOf(commands[i - 1]!) !== group}
            {@const Icon = COMMAND_ICONS[cmd.id] ?? Sparkles}
            {#if showGroup}
              <div
                class="px-2.5 pt-1.5 pb-0.5 text-micro font-medium text-textMuted"
                role="presentation"
                data-testid={`mavi-trigger-group-${group}`}
              >
                {GROUP_LABEL[group]}
              </div>
            {/if}
            <button
              type="button"
              id={triggerOptionId(listboxId, i)}
              role="option"
              aria-selected={i === selectedIndex}
              data-trigger-index={i}
              class="gp-menu-item"
              class:bg-surfaceHover={i === selectedIndex}
              onmousedown={(e) => e.preventDefault()}
              onmouseenter={() => onHoverIndex(i)}
              onclick={() => onSelectCommand(cmd)}
            >
              <Icon size={13} class="text-textMuted shrink-0" aria-hidden="true" />
              <span class="font-mono text-xs font-medium text-accent shrink-0">{cmd.command}</span>
              {#if cmd.kind !== "agent"}
                <span class="text-xs font-medium text-textPrimary shrink-0">{cmd.label}</span>
              {/if}
              <span class="text-meta text-textMuted truncate flex-1 min-w-0">{cmd.description}</span>
              {#if cmd.kind === "agent" && cmd.origin}
                <span
                  class="gp-chip shrink-0"
                  data-kind="label"
                  data-tone="neutral"
                  data-origin={cmd.origin}
                >
                  {ORIGIN_LABEL[cmd.origin]}
                </span>
              {/if}
              <span
                class="gp-chip shrink-0"
                data-kind="label"
                data-tone={cmd.kind === "action" ? "neutral" : cmd.kind === "agent" ? "info" : "accent"}
              >
                {cmd.kind === "action" ? "Action" : cmd.kind === "agent" ? cmd.label : "Prompt"}
              </span>
            </button>
          {/each}
        {/if}
      {:else if trigger.kind === "@"}
        {#if filesLoading && files.length === 0}
          <div class="px-2.5 py-2 text-meta text-textMuted">Listing files…</div>
        {:else if files.length === 0}
          {#if !filesError}
            <div class="px-2.5 py-2 text-meta text-textMuted">No matching files</div>
          {/if}
        {:else}
          {#each files as path, i (path)}
            {@const parts = splitPath(path)}
            <button
              type="button"
              id={triggerOptionId(listboxId, i)}
              role="option"
              aria-selected={i === selectedIndex}
              data-trigger-index={i}
              class="gp-menu-item"
              class:bg-surfaceHover={i === selectedIndex}
              onmousedown={(e) => e.preventDefault()}
              onmouseenter={() => onHoverIndex(i)}
              onclick={() => onSelectFile(path)}
            >
              <FileCode2 size={13} class="text-textMuted shrink-0" aria-hidden="true" />
              <span class="flex items-baseline min-w-0 flex-1 font-mono">
                {#if parts.dir}
                  <span class="truncate min-w-0 text-meta text-textMuted">{parts.dir}</span>
                {/if}
                <span class="shrink-0 text-xs font-medium text-textPrimary">{parts.name}</span>
              </span>
            </button>
          {/each}
        {/if}
      {:else}
        {#if modelsLoading && agentModels.length === 0}
          <div class="px-2.5 py-2 text-meta text-textMuted">Loading models…</div>
        {:else if agentModels.length === 0}
          {#if !modelsError}
            <div class="px-2.5 py-2 text-meta text-textMuted">No matching agents or models</div>
          {/if}
        {:else}
          {#each agentModels as opt, i (opt.id)}
            <button
              type="button"
              id={triggerOptionId(listboxId, i)}
              role="option"
              aria-selected={i === selectedIndex}
              data-trigger-index={i}
              class="gp-menu-item"
              class:bg-surfaceHover={i === selectedIndex}
              onmousedown={(e) => e.preventDefault()}
              onmouseenter={() => onHoverIndex(i)}
              onclick={() => onSelectAgentModel(opt)}
            >
              <MaviProviderIcon backend={opt.agent} size={13} />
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
    max-height: 15rem;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
</style>
