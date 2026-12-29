<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  import type { TerminalRunResult } from "../terminal/runResult";

  export interface ConsoleExecutionEntry {
    id: string;
    command: string;
    timestamp: number;
    running: boolean;
    result?: TerminalRunResult;
    error?: string;
  }
</script>

<script lang="ts">
  import { tick, untrack } from "svelte";
  import AlertCircle from "@lucide/svelte/icons/alert-circle";
  import ArrowUpRight from "@lucide/svelte/icons/arrow-up-right";
  import Check from "@lucide/svelte/icons/check";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Clipboard from "@lucide/svelte/icons/clipboard";
  import Clock from "@lucide/svelte/icons/clock";
  import Columns2 from "@lucide/svelte/icons/columns-2";
  import FileText from "@lucide/svelte/icons/file-text";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import MessagesSquare from "@lucide/svelte/icons/messages-square";
  import Pin from "@lucide/svelte/icons/pin";
  import PinOff from "@lucide/svelte/icons/pin-off";
  import Play from "@lucide/svelte/icons/play";
  import RotateCw from "@lucide/svelte/icons/rotate-cw";
  import Search from "@lucide/svelte/icons/search";
  import Shield from "@lucide/svelte/icons/shield";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import Terminal from "@lucide/svelte/icons/terminal";
  import X from "@lucide/svelte/icons/x";
  import {
    getConsoleContext,
    previewConsolePolicy,
    type ConsoleContext,
  } from "../terminal/consoleContext";
  import {
    buildConsoleSuggestions,
    filterConsoleSuggestions,
    isShellSyntaxError,
    loadPinnedCommands,
    matchConsoleAutocomplete,
    normalizeConsoleCommand,
    togglePinnedCommand,
    type ConsoleSuggestion,
    type ConsoleSuggestionCategory,
    type ConsoleSuggestionTone,
  } from "../terminal/consoleSuggestions";
  import {
    analyzeConsoleExecution,
    buildMaviDiagnosticPrompt,
  } from "../terminal/consoleDiagnostics";
  import { followsConsoleOutput } from "../terminal/consoleHistory";
  import { tokenizeCommand } from "../terminal/tokenize";
  import type { PolicyVerdict } from "../stores/harnessStore";
  import { overlapScanIncomplete, sharedScanIncomplete } from "../insights/collisionScan";
  import { dockStatus, dockStatusDetail } from "../terminal/dockSections";
  import type { CollisionRisk } from "../insights/types";
  import { LAYERS } from "../ui/layers";
  import { isImeComposition } from "../keyboard/imeGuard";

  interface Props {
    repoPath: string | null;
    visible?: boolean;
    executions: ConsoleExecutionEntry[];
    history: string[];
    running: boolean;
    discardedExecutions?: number;
    copiedId?: string | null;
    commandInput?: string;
    validationError?: string | null;
    collision?: CollisionRisk | null;
    conflictedCount?: number;
    inputEl?: HTMLInputElement | null;
    onExecute: (command?: string, timeoutSecs?: number) => Promise<void> | void;
    onCopyOutput: (entry: ConsoleExecutionEntry) => Promise<void> | void;
    onOpenInShell?: (command: string) => void;
    onOpenSnippetSplit?: (title: string, content: string) => boolean | void;
    onOpenInCodeView?: (path: string, line: number | null) => void;
    onAskMavi?: (prompt: string) => void;
  }

  let {
    repoPath,
    visible = true,
    executions,
    history,
    running,
    discardedExecutions = 0,
    copiedId = null,
    commandInput = $bindable(""),
    validationError = $bindable<string | null>(null),
    collision = null,
    conflictedCount = 0,
    inputEl = $bindable<HTMLInputElement | null>(null),
    onExecute,
    onCopyOutput,
    onOpenInShell,
    onOpenSnippetSplit,
    onOpenInCodeView,
    onAskMavi,
  }: Props = $props();

  const CATEGORY_OPTIONS: readonly { id: ConsoleSuggestionCategory; label: string }[] = [
    { id: "recommended", label: "Recommended" },
    { id: "scripts", label: "Scripts" },
    { id: "git", label: "Git" },
    { id: "verify", label: "Verify" },
    { id: "pinned", label: "Pinned" },
    { id: "history", label: "History" },
  ];

  const TIMEOUT_OPTIONS: readonly { value: number; label: string }[] = [
    { value: 60, label: "1m" },
    { value: 300, label: "5m" },
    { value: 600, label: "10m" },
    { value: 1800, label: "30m" },
  ];

  let context = $state<ConsoleContext | null>(null);
  let contextLoading = $state(false);
  let catalogOpen = $state(false);
  let activeCategory = $state<ConsoleSuggestionCategory>("recommended");
  let suggestionQuery = $state("");
  let pinnedCommands = $state<string[]>(
    untrack(() => (repoPath ? loadPinnedCommands(repoPath) : [])),
  );
  let selectedTimeoutSecs = $state(600);

  let historyIndex = $state(-1);
  let savedDraft = $state("");
  let consoleFollowing = $state(true);
  let scrollContainer = $state<HTMLDivElement | null>(null);

  let inputFocused = $state(false);
  let autocompleteDismissed = $state(false);
  let autocompleteIndex = $state(-1);

  let policyPreview = $state<PolicyVerdict | null>(null);
  let policyPreviewLoading = $state(false);

  let prevRepoPath: string | null | undefined = undefined;
  let prevVisible = false;
  let prevRunning = false;
  let contextFetchSeq = 0;

  async function refreshContext(targetPath: string | null = repoPath) {
    const seq = ++contextFetchSeq;
    if (!targetPath) {
      context = null;
      contextLoading = false;
      return;
    }
    contextLoading = true;
    try {
      const next = await getConsoleContext(targetPath);
      if (seq === contextFetchSeq && repoPath === targetPath) {
        context = next;
      }
    } catch {
      if (seq === contextFetchSeq) context = null;
    } finally {
      if (seq === contextFetchSeq) contextLoading = false;
    }
  }

  $effect(() => {
    const currentPath = repoPath;
    const isVisible = visible;
    const isRunning = running;

    untrack(() => {
      const repoChanged = currentPath !== prevRepoPath;
      const becameVisible = isVisible && !prevVisible;
      const finishedRun = prevRunning && !isRunning;

      prevRepoPath = currentPath;
      prevVisible = isVisible;
      prevRunning = isRunning;

      if (repoChanged) {
        pinnedCommands = currentPath ? loadPinnedCommands(currentPath) : [];
        policyPreview = null;
        if (!currentPath) {
          context = null;
          contextLoading = false;
          return;
        }
      }

      if (currentPath && (repoChanged || becameVisible || finishedRun)) {
        void refreshContext(currentPath);
      }
    });
  });

  /** Runs after `tick()`, outside the effect that schedules it, so the `bind:this` ref is read without becoming a dependency. */
  function scrollOutputToEnd() {
    if (scrollContainer && consoleFollowing) {
      scrollContainer.scrollTop = scrollContainer.scrollHeight;
    }
  }

  // Keep output scrolled to bottom while following and new output arrives.
  $effect(() => {
    const count = executions.length;
    const tail = executions.at(-1);
    const tailRunning = tail?.running ?? false;
    const isVisible = visible;
    if (!isVisible || !consoleFollowing || count === 0) return;
    void tailRunning;
    void tick().then(scrollOutputToEnd);
  });

  // Debounced (~250ms) read-only Manvi policy preview when typing a git command.
  $effect(() => {
    const currentPath = repoPath;
    const raw = commandInput.trim();
    if (!currentPath || !raw) {
      policyPreview = null;
      policyPreviewLoading = false;
      return;
    }
    const tokenized = tokenizeCommand(raw);
    if (
      !tokenized.ok ||
      tokenized.argv.length === 0 ||
      !/^(?:.*[/\\])?git(?:\.exe)?$/i.test(tokenized.argv[0])
    ) {
      policyPreview = null;
      policyPreviewLoading = false;
      return;
    }

    let cancelled = false;
    policyPreviewLoading = true;
    const timer = setTimeout(() => {
      void previewConsolePolicy(currentPath, tokenized.argv)
        .then((verdict) => {
          if (!cancelled) policyPreview = verdict;
        })
        .catch(() => {
          if (!cancelled) policyPreview = null;
        })
        .finally(() => {
          if (!cancelled) policyPreviewLoading = false;
        });
    }, 250);

    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  });

  const pinnedSet = $derived(new Set(pinnedCommands.map(normalizeConsoleCommand)));
  const lastExecution = $derived(executions.at(-1) ?? null);

  const allSuggestions = $derived(
    buildConsoleSuggestions({
      context,
      collision,
      conflictedCount,
      history,
      pinned: pinnedCommands,
      lastExecution,
    }),
  );

  const filteredSuggestions = $derived(
    filterConsoleSuggestions(allSuggestions, {
      category: activeCategory,
      query: suggestionQuery,
    }),
  );

  const showCatalog = $derived(executions.length === 0 || catalogOpen);

  const nextStripSuggestions = $derived.by(() => {
    if (executions.length === 0 || catalogOpen) return [];
    return allSuggestions
      .filter((item) => item.recommended || item.priority >= 55)
      .slice(0, 5);
  });

  const autocompleteMatches = $derived.by(() => {
    const trimmed = commandInput.trim();
    if (!inputFocused || autocompleteDismissed || historyIndex !== -1 || !trimmed) {
      return [];
    }
    const matches = matchConsoleAutocomplete(allSuggestions, history, commandInput, 6);
    if (
      matches.length === 1 &&
      normalizeConsoleCommand(matches[0].command) === normalizeConsoleCommand(trimmed)
    ) {
      return [];
    }
    return matches;
  });

  // Re-clamp when the match list shrinks. The index is an input the handlers
  // move within bounds, so the effect reads it untracked and only the list drives it.
  $effect(() => {
    const matchCount = autocompleteMatches.length;
    untrack(() => {
      if (autocompleteIndex >= matchCount) {
        autocompleteIndex = matchCount > 0 ? matchCount - 1 : -1;
      }
    });
  });

  const effectiveConflicts = $derived(
    Math.max(context?.git.conflicted ?? 0, conflictedCount),
  );
  const collisionCount = $derived(
    (collision?.overlapping_files ?? 0) + (collision?.shared_worktree_files ?? 0),
  );
  const collisionCountIsFloor = $derived(
    collision ? overlapScanIncomplete(collision) || sharedScanIncomplete(collision) : false,
  );
  /** The header's own rule, so the two never disagree about a scan that could not tell. */
  const collisionUnverified = $derived.by(() => {
    const { primary } = dockStatus({ conflictedCount: 0, collision });
    return primary?.kind === "unverified" ? { label: primary.label, detail: dockStatusDetail(primary, collision) } : null;
  });
  const dirtyCount = $derived(
    context?.git.ok
      ? context.git.staged + context.git.unstaged + context.git.untracked
      : 0,
  );
  const codeMapNeedsRebuild = $derived(
    Boolean(
      context?.code_map.available && (!context.code_map.ready || !context.code_map.fresh),
    ),
  );

  function chipTone(tone: ConsoleSuggestionTone): string {
    return tone;
  }

  function policyChipTone(status: string): "ok" | "danger" | "warn" {
    if (status === "allowed") return "ok";
    if (status === "blocked") return "danger";
    return "warn";
  }

  function formatDuration(ms: number): string {
    if (ms < 1000) return `${ms}ms`;
    return `${(ms / 1000).toFixed(2)}s`;
  }

  function formatSnippetContent(entry: ConsoleExecutionEntry): string {
    const lines = [`$ ${entry.command}`, ""];
    if (entry.result) {
      if (entry.result.stdout_tail) lines.push(entry.result.stdout_tail);
      if (entry.result.stderr_tail) {
        if (entry.result.stdout_tail) lines.push("");
        lines.push(entry.result.stderr_tail);
      }
      if (!entry.result.stdout_tail && !entry.result.stderr_tail) {
        lines.push("(No output produced)");
      }
      if (entry.result.truncated) {
        lines.push(
          `[Output is incomplete: ${entry.result.truncation_reason ?? "reason unavailable"}]`,
        );
      }
    } else if (entry.error) {
      lines.push(`Error: ${entry.error}`);
    }
    return lines.join("\n");
  }

  function loadIntoInput(command: string) {
    commandInput = command;
    historyIndex = -1;
    savedDraft = "";
    autocompleteDismissed = true;
    autocompleteIndex = -1;
    validationError = null;
    inputEl?.focus();
  }

  function handleTogglePin(command: string) {
    if (!repoPath) return;
    pinnedCommands = togglePinnedCommand(repoPath, command);
  }

  async function submitCommand(rawCommand?: string, timeoutSecs = selectedTimeoutSecs) {
    historyIndex = -1;
    savedDraft = "";
    autocompleteDismissed = true;
    autocompleteIndex = -1;
    consoleFollowing = true;
    await onExecute(rawCommand, timeoutSecs);
  }

  function triggerSuggestion(suggestion: ConsoleSuggestion) {
    if (suggestion.preferShell) {
      if (onOpenInShell) onOpenInShell(suggestion.command);
      else loadIntoInput(suggestion.command);
      return;
    }
    if (suggestion.mutates) {
      loadIntoInput(suggestion.command);
      return;
    }
    void submitCommand(suggestion.command, suggestion.timeoutSecs ?? selectedTimeoutSecs);
  }

  function applyAutocomplete(command: string) {
    commandInput = command;
    autocompleteDismissed = true;
    autocompleteIndex = -1;
    inputEl?.focus();
  }

  function handleInput() {
    historyIndex = -1;
    autocompleteDismissed = false;
    autocompleteIndex = -1;
  }

  function handleKeyDown(e: KeyboardEvent) {
    if (isImeComposition(e)) return;

    const acCount = autocompleteMatches.length;
    if (acCount > 0) {
      if (e.key === "Escape") {
        e.preventDefault();
        autocompleteDismissed = true;
        autocompleteIndex = -1;
        return;
      }
      if (e.key === "Tab") {
        e.preventDefault();
        const pick = autocompleteMatches[autocompleteIndex >= 0 ? autocompleteIndex : 0];
        if (pick) applyAutocomplete(pick.command);
        return;
      }
      if (e.key === "ArrowDown" && historyIndex === -1) {
        e.preventDefault();
        autocompleteIndex = (autocompleteIndex + 1) % acCount;
        return;
      }
      if (e.key === "ArrowUp" && autocompleteIndex >= 0) {
        e.preventDefault();
        autocompleteIndex = autocompleteIndex > 0 ? autocompleteIndex - 1 : -1;
        return;
      }
      if (e.key === "Enter" && !e.shiftKey && autocompleteIndex >= 0) {
        e.preventDefault();
        const pick = autocompleteMatches[autocompleteIndex];
        if (pick) applyAutocomplete(pick.command);
        return;
      }
    }

    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void submitCommand();
    } else if (e.key === "ArrowUp") {
      if (history.length === 0) return;
      e.preventDefault();
      if (historyIndex === -1) {
        savedDraft = commandInput;
        historyIndex = history.length - 1;
      } else if (historyIndex > 0) {
        historyIndex -= 1;
      }
      commandInput = history[historyIndex] ?? "";
    } else if (e.key === "ArrowDown") {
      if (historyIndex === -1) return;
      e.preventDefault();
      if (historyIndex < history.length - 1) {
        historyIndex += 1;
        commandInput = history[historyIndex] ?? "";
      } else {
        historyIndex = -1;
        commandInput = savedDraft;
      }
    }
  }
</script>

<!-- Top live context & toolbar strip -->
<div
  class="px-3 py-1.5 shrink-0 flex flex-wrap items-center gap-1.5 bg-surface/60 text-micro text-textMuted"
  data-testid="dock-console-context-bar"
>
  <span class="inline-flex items-center gap-1 shrink-0 text-textMuted">
    <Shield size={11} aria-hidden="true" />
    <span>Direct & bounded · git commands Manvi-gated</span>
  </span>

  {#if effectiveConflicts > 0}
    <span class="gp-chip shrink-0" data-tone="danger" data-kind="label" data-testid="dock-console-ctx-conflicts">
      {effectiveConflicts} conflicted{context?.git.operation ? ` · ${context.git.operation}` : ""}
    </span>
  {:else if context?.git.operation}
    <span class="gp-chip shrink-0" data-tone="warn" data-kind="label" data-testid="dock-console-ctx-operation">
      In {context.git.operation}
    </span>
  {/if}

  {#if collisionUnverified}
    <span
      class="gp-chip shrink-0"
      data-tone="neutral"
      data-kind="label"
      title={collisionUnverified.detail}
      data-testid="dock-console-ctx-collision-unverified"
    >
      {collisionUnverified.label}
    </span>
  {:else if collisionCount > 0}
    <span class="gp-chip shrink-0" data-tone="warn" data-kind="label" data-testid="dock-console-ctx-collision">
      {collisionCount}{collisionCountIsFloor ? "+" : ""} overlapping
    </span>
  {/if}

  {#if context?.git.ok}
    {#if context.git.branch}
      <span class="gp-chip shrink-0 inline-flex items-center gap-1" data-tone="neutral" data-kind="label" data-testid="dock-console-ctx-branch">
        <GitBranch size={10} aria-hidden="true" />
        <span class="truncate max-w-36">{context.git.branch}</span>
      </span>
    {/if}
    {#if dirtyCount > 0}
      <span class="gp-chip shrink-0 tabular-nums" data-tone="accent" data-kind="label" data-testid="dock-console-ctx-dirty">
        {dirtyCount} dirty
      </span>
    {:else}
      <span class="gp-chip shrink-0" data-tone="ok" data-kind="label" data-testid="dock-console-ctx-clean">
        Clean tree
      </span>
    {/if}
    {#if (context.git.ahead ?? 0) > 0 || (context.git.behind ?? 0) > 0}
      <span class="gp-chip shrink-0 inline-flex items-center gap-1 tabular-nums" data-tone={(context.git.behind ?? 0) > 0 ? "warn" : "accent"} data-kind="label" data-testid="dock-console-ctx-divergence">
        {#if (context.git.ahead ?? 0) > 0}<span>↑{context.git.ahead}</span>{/if}
        {#if (context.git.behind ?? 0) > 0}<span>↓{context.git.behind}</span>{/if}
      </span>
    {/if}
  {/if}

  {#if codeMapNeedsRebuild}
    <span class="gp-chip shrink-0" data-tone="warn" data-kind="label" data-testid="dock-console-ctx-codemap">
      Code map stale
    </span>
  {/if}

  {#if context}
    {#each context.stacks as stack (stack)}
      <span class="gp-chip shrink-0" data-tone="neutral" data-kind="label" data-testid="dock-console-ctx-stack">
        {stack}
      </span>
    {/each}
  {/if}

  <div class="ml-auto flex items-center gap-1.5 shrink-0">
    <button
      type="button"
      class="gp-btn {catalogOpen ? 'text-accent bg-accent/15' : ''}"
      data-size="sm"
      data-testid="dock-console-toggle-catalog"
      aria-pressed={catalogOpen}
      onclick={() => (catalogOpen = !catalogOpen)}
    >
      <Sparkles size={11} aria-hidden="true" />
      <span>Suggestions</span>
    </button>
    <button
      type="button"
      class="gp-icon-btn"
      data-size="sm"
      data-testid="dock-console-refresh-context"
      aria-label="Refresh console context"
      title="Refresh console context"
      disabled={!repoPath || contextLoading}
      onclick={() => void refreshContext()}
    >
      <RotateCw size={12} class={contextLoading ? "animate-spin" : ""} aria-hidden="true" />
    </button>
  </div>
</div>

<!-- Main Output & Proactive Suggestions Area -->
<div
  bind:this={scrollContainer}
  onscroll={() => {
    if (scrollContainer) {
      consoleFollowing = followsConsoleOutput(
        scrollContainer.scrollTop,
        scrollContainer.clientHeight,
        scrollContainer.scrollHeight,
      );
    }
  }}
  class="flex-1 min-h-0 overflow-auto p-3 space-y-3 font-mono text-meta leading-relaxed"
>
  {#if showCatalog}
    <section
      class="rounded-xl border border-edgeSoft bg-surface/60 p-3 space-y-2.5 font-sans"
      data-testid="dock-console-suggestions"
    >
      {#if executions.length === 0}
        <div class="flex items-start gap-2.5">
          <div class="p-2 rounded-xl bg-surface border border-border text-accent shrink-0">
            <Terminal size={18} aria-hidden="true" />
          </div>
          <div class="min-w-0">
            <h3 class="font-semibold text-textPrimary text-xs">Run one command, directly</h3>
            <p class="text-meta text-textMuted mt-0.5">
              Execute commands directly in your repository — no shell in between, so arguments stay
              literal. Git commands are judged by the Manvi gate before they run; other tools run
              with hard timeouts and capped output.
            </p>
          </div>
        </div>
      {/if}

      <div class="flex flex-wrap items-center gap-2">
        <div class="gp-segmented shrink-0 flex-wrap" data-size="sm" role="group" aria-label="Filter suggestions">
          {#each CATEGORY_OPTIONS as cat (cat.id)}
            <button
              type="button"
              class="gp-seg-btn"
              aria-pressed={activeCategory === cat.id}
              data-active={activeCategory === cat.id ? "true" : "false"}
              data-testid="dock-console-category-{cat.id}"
              onclick={() => (activeCategory = cat.id)}
            >
              {cat.label}
            </button>
          {/each}
        </div>

        <div class="relative min-w-36 flex-1">
          <Search
            size={12}
            class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted"
            aria-hidden="true"
          />
          <input
            type="text"
            class="gp-field w-full pl-7! pr-7!"
            data-size="sm"
            data-testid="dock-console-suggestions-search"
            aria-label="Search suggestions"
            placeholder="Search commands, scripts, or reasons…"
            bind:value={suggestionQuery}
          />
          {#if suggestionQuery}
            <button
              type="button"
              class="gp-icon-btn absolute right-1 top-1/2 h-5 w-5 -translate-y-1/2"
              aria-label="Clear suggestion search"
              data-testid="dock-console-suggestions-search-clear"
              onclick={() => (suggestionQuery = "")}
            >
              <X size={11} aria-hidden="true" />
            </button>
          {/if}
        </div>
      </div>

      {#if filteredSuggestions.length === 0}
        <div class="py-4 text-center space-y-1.5" data-testid="dock-console-suggestions-empty">
          <p class="text-meta text-textMuted">No matching suggestions in this category.</p>
          {#if suggestionQuery || activeCategory !== "recommended"}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              onclick={() => {
                suggestionQuery = "";
                activeCategory = "recommended";
              }}
            >
              Clear filter
            </button>
          {/if}
        </div>
      {:else}
        <div class="grid grid-cols-1 md:grid-cols-2 gap-2">
          {#each filteredSuggestions as suggestion (suggestion.id)}
            {@const isPinned = pinnedSet.has(normalizeConsoleCommand(suggestion.command))}
            <div
              class="rounded-lg border border-edgeSoft bg-background/70 p-2.5 flex flex-col gap-1.5"
              data-testid="dock-console-suggestion-card"
            >
              <div class="flex items-center gap-1.5 min-w-0">
                <span class="text-xs font-medium text-textPrimary truncate">{suggestion.label}</span>
                <span
                  class="gp-chip shrink-0"
                  data-tone={chipTone(suggestion.tone)}
                  data-kind="label"
                  data-size="inline"
                >
                  {suggestion.reason}
                </span>
                {#if suggestion.source}
                  <span
                    class="gp-chip shrink-0"
                    data-tone="neutral"
                    data-kind="label"
                    data-size="inline"
                  >
                    {suggestion.source}
                  </span>
                {/if}
                <button
                  type="button"
                  class="gp-icon-btn ml-auto shrink-0"
                  data-size="sm"
                  data-testid="dock-console-pin-btn"
                  aria-label={isPinned ? "Unpin command" : "Pin command"}
                  aria-pressed={isPinned}
                  title={isPinned ? "Unpin command" : "Pin command"}
                  onclick={() => handleTogglePin(suggestion.command)}
                >
                  {#if isPinned}
                    <PinOff size={11} class="text-accent" aria-hidden="true" />
                  {:else}
                    <Pin size={11} aria-hidden="true" />
                  {/if}
                </button>
              </div>

              <div class="font-mono text-meta text-textMuted truncate" title={suggestion.command}>
                $ {suggestion.command}
              </div>

              <div class="flex items-center gap-1.5 pt-0.5">
                {#if suggestion.preferShell}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="dock-console-suggestion-shell"
                    onclick={() => triggerSuggestion(suggestion)}
                  >
                    <SquareTerminal size={11} aria-hidden="true" />
                    <span>Open in Shell</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="ghost"
                    data-testid="dock-console-suggestion-load"
                    onclick={() => loadIntoInput(suggestion.command)}
                  >
                    <span>Load</span>
                  </button>
                {:else if suggestion.mutates}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="dock-console-suggestion-stage"
                    onclick={() => loadIntoInput(suggestion.command)}
                  >
                    <span>Stage</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="ghost"
                    data-testid="dock-console-suggestion-run"
                    disabled={running}
                    onclick={() => void submitCommand(suggestion.command, suggestion.timeoutSecs ?? selectedTimeoutSecs)}
                  >
                    <Play size={10} aria-hidden="true" />
                    <span>Run</span>
                  </button>
                {:else}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="dock-console-suggestion-run"
                    disabled={running}
                    onclick={() => triggerSuggestion(suggestion)}
                  >
                    <Play size={10} aria-hidden="true" />
                    <span>Run</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="ghost"
                    data-testid="dock-console-suggestion-load"
                    onclick={() => loadIntoInput(suggestion.command)}
                  >
                    <span>Load</span>
                  </button>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </section>
  {/if}

  {#if discardedExecutions > 0}
    <div role="status" class="text-textMuted">
      {discardedExecutions} older results removed · retains up to 100 results / 8 MiB.
    </div>
  {/if}

  {#each executions as entry (entry.id)}
    {@const isPinnedEntry = pinnedSet.has(normalizeConsoleCommand(entry.command))}
    {@const analysis = !entry.running ? analyzeConsoleExecution(entry, context) : null}
    <div
      class="rounded-xl border border-edgeSoft bg-surface/80 shadow-xs overflow-hidden font-mono"
      data-testid="dock-console-execution-card"
    >
      <!-- Command line header -->
      <div class="px-3 py-1.5 bg-surface flex items-center justify-between gap-2 text-xs">
        <div class="flex items-center gap-2 min-w-0">
          <span class="text-accent font-semibold">$</span>
          <span class="font-semibold text-textPrimary truncate">{entry.command}</span>
        </div>
        <div class="flex items-center gap-1.5 shrink-0 text-micro">
          {#if entry.running}
            <span class="flex items-center gap-1 text-accent">
              <LoaderCircle size={12} class="animate-spin" aria-hidden="true" />
              Running…
            </span>
          {:else if entry.result}
            <span class="text-textMuted flex items-center gap-1">
              <Clock size={10} aria-hidden="true" />
              {formatDuration(entry.result.duration_ms)}
            </span>
            {#if entry.result.policy}
              {@const p = entry.result.policy}
              <span
                class="gp-chip"
                data-tone={p.status === "allowed" ? "ok" : p.status === "blocked" ? "danger" : "warn"}
                title={p.reason || p.detail}
              >
                Manvi: {p.status}
              </span>
            {:else if !entry.result.gated}
              <span
                class="gp-chip"
                data-tone="neutral"
                title="Non-git commands are not judged by the Manvi gate; they run bounded (timeout, capped output) instead."
              >
                not gate-checked
              </span>
            {/if}
            {#if entry.result.timed_out}
              <span class="gp-chip" data-tone="warn">
                timed out
              </span>
            {:else if entry.result.exit_code === 0}
              <span class="gp-chip" data-tone="ok">
                exit 0
              </span>
            {:else}
              <span class="gp-chip" data-tone="danger">
                exit {entry.result.exit_code ?? "?"}
              </span>
            {/if}
          {:else if entry.error}
            <span class="gp-chip" data-tone="danger">
              failed
            </span>
          {/if}

          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            data-testid="dock-console-rerun"
            aria-label="Run command again"
            title="Run again"
            disabled={running}
            onclick={() => void submitCommand(entry.command, selectedTimeoutSecs)}
          >
            <Play size={11} aria-hidden="true" />
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            data-testid="dock-console-load-entry"
            aria-label="Load command into input"
            title="Load into input"
            onclick={() => loadIntoInput(entry.command)}
          >
            <ArrowUpRight size={11} aria-hidden="true" />
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            data-size="sm"
            data-testid="dock-console-pin-entry"
            aria-label={isPinnedEntry ? "Unpin command" : "Pin command"}
            aria-pressed={isPinnedEntry}
            title={isPinnedEntry ? "Unpin command" : "Pin command"}
            onclick={() => handleTogglePin(entry.command)}
          >
            {#if isPinnedEntry}
              <PinOff size={11} class="text-accent" aria-hidden="true" />
            {:else}
              <Pin size={11} aria-hidden="true" />
            {/if}
          </button>
          {#if onOpenInShell}
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              data-testid="dock-console-entry-shell"
              aria-label="Open in Shell"
              title="Open in Shell"
              onclick={() => onOpenInShell(entry.command)}
            >
              <SquareTerminal size={11} aria-hidden="true" />
            </button>
          {/if}
          {#if onOpenSnippetSplit && !entry.running && (entry.result || entry.error)}
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              data-testid="dock-console-entry-split"
              aria-label="Open output in split"
              title="Open output in split"
              onclick={() => onOpenSnippetSplit(entry.command, formatSnippetContent(entry))}
            >
              <Columns2 size={11} aria-hidden="true" />
            </button>
          {/if}
          <button
            type="button"
            onclick={() => void onCopyOutput(entry)}
            class="gp-icon-btn"
            data-size="sm"
            aria-label="Copy command and output"
            title="Copy command and output"
          >
            {#if copiedId === entry.id}
              <Check size={12} class="text-ok" aria-hidden="true" />
            {:else}
              <Clipboard size={12} aria-hidden="true" />
            {/if}
          </button>
        </div>
      </div>

      <!-- Output stream contents -->
      <div class="p-3 bg-background/50 space-y-2 overflow-x-auto select-text whitespace-pre-wrap leading-relaxed text-meta">
        {#if entry.running}
          <div class="text-textMuted italic">Executing command…</div>
        {:else if entry.result}
          {#if entry.result.stdout_tail}
            <div class="text-textPrimary">{entry.result.stdout_tail}</div>
          {/if}
          {#if entry.result.stderr_tail}
            <div class="text-danger">{entry.result.stderr_tail}</div>
          {/if}
          {#if !entry.result.stdout_tail && !entry.result.stderr_tail}
            <div class="text-textMuted italic">(No output produced)</div>
          {/if}
          {#if entry.result.truncated}
            <div class="text-warn text-micro pt-1">
              [Output is incomplete: {entry.result.truncation_reason ??
                "reason unavailable"}]
            </div>
          {/if}
        {:else if entry.error}
          <div role="alert" class="text-danger flex items-start gap-1.5">
            <AlertCircle size={14} class="shrink-0 mt-0.5" aria-hidden="true" />
            <span>{entry.error}</span>
          </div>
        {/if}
      </div>

      <!-- Diagnostic & Follow-up strip -->
      {#if analysis && (analysis.kind !== "ok" || analysis.fileRefs.length > 0 || analysis.followUps.length > 0 || analysis.canAskMavi || analysis.canRetryLonger)}
        <div
          class="px-3 py-2 bg-surface/50 flex flex-col gap-1.5 font-sans"
          data-testid="dock-console-diagnostics"
        >
          {#if analysis.kind !== "ok" && analysis.summary}
            <p class="text-meta text-textMuted">{analysis.summary}</p>
          {/if}

          <div class="flex flex-wrap items-center gap-1.5">
            {#if onOpenInCodeView}
              {#each analysis.fileRefs as ref (ref.display)}
                <button
                  type="button"
                  class="gp-btn font-mono"
                  data-size="sm"
                  data-testid="dock-console-file-ref"
                  title="Open {ref.display} in Code"
                  onclick={() => onOpenInCodeView(ref.path, ref.line)}
                >
                  <FileText size={10} aria-hidden="true" />
                  <span>{ref.display}</span>
                </button>
              {/each}
            {/if}

            {#if analysis.canRetryLonger}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="dock-console-retry-longer"
                disabled={running}
                onclick={() => void submitCommand(entry.command, analysis.retryTimeoutSecs ?? 900)}
              >
                <Clock size={10} aria-hidden="true" />
                <span>Try again (15m)</span>
              </button>
            {/if}

            {#if analysis.canAskMavi && onAskMavi}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="dock-console-ask-mavi"
                onclick={() => onAskMavi(buildMaviDiagnosticPrompt(entry, analysis))}
              >
                <MessagesSquare size={10} aria-hidden="true" />
                <span>Ask in Manvi chat</span>
              </button>
            {/if}

            {#each analysis.followUps as followUp (followUp.id)}
              <button
                type="button"
                class="gp-btn font-mono"
                data-size="sm"
                data-testid="dock-console-followup"
                title={followUp.reason}
                disabled={running && !followUp.preferShell && !followUp.mutates}
                onclick={() => {
                  if (followUp.preferShell) {
                    if (onOpenInShell) onOpenInShell(followUp.command);
                    else loadIntoInput(followUp.command);
                  } else if (followUp.mutates) {
                    loadIntoInput(followUp.command);
                  } else {
                    void submitCommand(followUp.command, followUp.timeoutSecs ?? selectedTimeoutSecs);
                  }
                }}
              >
                <ChevronRight size={10} aria-hidden="true" />
                <span>{followUp.label}</span>
              </button>
            {/each}
          </div>
        </div>
      {/if}
    </div>
  {/each}
</div>

<!-- Compact Post-Run Suggested-Next Strip -->
{#if nextStripSuggestions.length > 0}
  <div
    class="px-3 py-1.5 shrink-0 flex items-center gap-1.5 overflow-x-auto bg-surface/40"
    data-testid="dock-console-next-strip"
  >
    <span class="gp-label shrink-0">Next</span>
    {#each nextStripSuggestions as suggestion (suggestion.id)}
      <button
        type="button"
        class="gp-btn font-mono shrink-0"
        data-size="sm"
        data-testid="dock-console-next-chip"
        title={suggestion.reason}
        disabled={running && !suggestion.preferShell && !suggestion.mutates}
        onclick={() => triggerSuggestion(suggestion)}
      >
        <span>{suggestion.label}</span>
      </button>
    {/each}
  </div>
{/if}

<!-- Smart Input Bar -->
<div class="p-3 shrink-0 space-y-2 relative">
  {#if validationError}
    <div role="alert" class="gp-notice mx-0! mt-0! flex items-center gap-1.5" data-tone="danger">
      <AlertCircle size={13} class="shrink-0" aria-hidden="true" />
      <span class="flex-1">{validationError}</span>
      {#if isShellSyntaxError(validationError) && onOpenInShell}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          data-testid="dock-console-error-open-shell"
          onclick={() => {
            const cmd = commandInput.trim();
            validationError = null;
            if (cmd) onOpenInShell(cmd);
          }}
        >
          <SquareTerminal size={11} aria-hidden="true" />
          <span>Open in Shell</span>
        </button>
      {/if}
      <button
        type="button"
        onclick={() => (validationError = null)}
        class="gp-icon-btn"
        data-size="sm"
        aria-label="Dismiss"
      >
        ✕
      </button>
    </div>
  {/if}

  {#if autocompleteMatches.length > 0}
    <div
      class="gp-menu absolute bottom-full left-3 right-3 mb-1 max-h-56 overflow-y-auto"
      style:z-index={LAYERS.MENU}
      role="listbox"
      aria-label="Command suggestions"
      data-testid="dock-console-autocomplete"
    >
      {#each autocompleteMatches as item, i (item.id)}
        <button
          type="button"
          role="option"
          aria-selected={i === autocompleteIndex}
          data-testid="dock-console-autocomplete-item"
          class="gp-menu-item justify-between gap-2 text-xs {i === autocompleteIndex ? 'bg-surfaceHover' : ''}"
          onmousedown={(e) => e.preventDefault()}
          onclick={() => applyAutocomplete(item.command)}
        >
          <span class="font-mono text-textPrimary truncate">{item.command}</span>
          <span class="text-micro text-textMuted shrink-0 truncate max-w-44">{item.reason || item.label}</span>
        </button>
      {/each}
    </div>
  {/if}

  <div class="flex items-center gap-2">
    <div class="flex-1 flex items-center gap-2 px-3 py-1.5 rounded-xl bg-background border border-border focus-within:border-(--field-focus-edge) transition-colors font-mono min-w-0">
      <span class="text-accent font-semibold select-none">$</span>
      <input
        bind:this={inputEl}
        bind:value={commandInput}
        oninput={handleInput}
        onfocus={() => {
          inputFocused = true;
          autocompleteDismissed = false;
        }}
        onblur={() => {
          inputFocused = false;
        }}
        onkeydown={handleKeyDown}
        type="text"
        aria-label="Console command"
        placeholder="Enter command (e.g. git status, cargo check)…"
        disabled={running}
        class="flex-1 min-w-0 bg-transparent text-xs text-textPrimary placeholder:text-faint focus:outline-hidden disabled:opacity-50"
      />
      {#if policyPreview}
        <span
          class="gp-chip shrink-0 font-sans"
          data-tone={policyChipTone(policyPreview.status)}
          data-kind="label"
          data-size="inline"
          data-testid="dock-console-policy-preview"
          title={policyPreview.reason || policyPreview.detail || ""}
        >
          Manvi: {policyPreview.status}
        </span>
      {:else if policyPreviewLoading}
        <span
          class="gp-chip shrink-0 font-sans"
          data-tone="neutral"
          data-kind="label"
          data-size="inline"
          data-testid="dock-console-policy-loading"
        >
          Checking…
        </span>
      {/if}
    </div>

    <select
      aria-label="Command timeout"
      data-testid="dock-console-timeout"
      bind:value={selectedTimeoutSecs}
      disabled={running}
      class="gp-select shrink-0"
      data-size="sm"
    >
      {#each TIMEOUT_OPTIONS as opt (opt.value)}
        <option value={opt.value}>{opt.label}</option>
      {/each}
    </select>

    <button
      type="button"
      onclick={() => void submitCommand()}
      disabled={running || !commandInput.trim()}
      class="gp-btn shrink-0 px-4!"
      data-variant="primary"
      data-size="md"
    >
      {#if running}
        <LoaderCircle size={14} class="animate-spin" aria-hidden="true" />
      {:else}
        <Play size={13} aria-hidden="true" />
        <span>Run</span>
      {/if}
    </button>
  </div>
</div>
