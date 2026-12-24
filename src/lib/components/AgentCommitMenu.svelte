<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" module>
  /**
   * At most one Ask Agent panel is open across every mount. Outside-pointer
   * dismissal cannot guarantee that alone: its listener exists only once a
   * panel has mounted, so two opens inside one task stacked two panels.
   */
  let closeOpenMenu: (() => void) | null = null;
</script>

<script lang="ts">
  import { onDestroy, tick } from "svelte";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Bot from "@lucide/svelte/icons/bot";
  import Check from "@lucide/svelte/icons/check";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import Code from "@lucide/svelte/icons/code";
  import Copy from "@lucide/svelte/icons/copy";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import Terminal from "@lucide/svelte/icons/terminal";
  import X from "@lucide/svelte/icons/x";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { copyText } from "../desktop/clipboard";
  import { portal } from "../dom/portal";
  import { popover, restoreFocusTo, type DismissReason, type PopoverOptions, popoverExit } from "../ui/popover";
  import { LAYERS } from "../ui/layers";
  import { describeFailure } from "../ui/copy/describeFailure";
  import SettingSegment from "./SettingSegment.svelte";
  import { repoScope } from "../repos/repoScope.svelte";
  import {
    formatCommitAgentPrompt,
    getAgentCommitCliCommand,
    getAgentCommitSdkSnippet,
    launchAgentCommit,
    AGENT_COMMIT_CONFLICTS,
    AGENT_COMMIT_CLEAN,
    AGENT_COMMIT_NO_REPO,
  } from "../commit/agentCommit";
  import type { PromptLauncher } from "../terminal/launchRequests";

  let {
    compact = false,
    iconOnly = false,
    segment = false,
    align = "left",
    direction = "down",
  }: {
    compact?: boolean;
    /**
     * Icon-only trailing segment of a split button. The parent draws the pill
     * and the divider; this trigger only opens the dialog.
     */
    segment?: boolean;
    /**
     * Icon only, for the 44 px rail: the label moves to `aria-label` and the
     * tooltip, so nothing can spill past the column. Applies to `compact`.
     */
    iconOnly?: boolean;
    /** Which trigger edge the panel lines up with. */
    align?: "left" | "right";
    /** Preferred side; the panel flips when that side cannot hold it. */
    direction?: "up" | "down";
  } = $props();

  /**
   * One id per mount. Four surfaces mount this menu at once (the sidebar
   * header, the collapsed rail, the commit composer and the diff toolbar), so
   * a shared selector would count another instance's trigger as "inside" and
   * a fixed `id` would point every label at the first note field.
   */
  const uid = $props.id();
  const panelId = `agent-commit-panel-${uid}`;
  const noteId = `agent-commit-note-${uid}`;

  /** "Couldn't <verb> <object>. <Reason>." for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  /** How long the success confirmation stays before the panel closes itself. */
  const SUCCESS_CLOSE_MS = 1800;
  const COPIED_MS = 1800;

  let open = $state(false);
  let launcher = $state<PromptLauncher>("agy");
  /** The user's explicit pick; `null` until they make one. */
  let scopeChoice = $state<"staged" | "all" | null>(null);
  let userNote = $state("");
  let previewTab = $state<"prompt" | "cli" | "sdk">("prompt");
  let detailsOpen = $state(false);

  let launching = $state(false);
  let notice = $state<string | null>(null);
  let error = $state<string | null>(null);
  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  let closeTimer: ReturnType<typeof setTimeout> | undefined;
  let launchController: AbortController | undefined;
  let destroyed = false;

  let triggerEl = $state<HTMLButtonElement | null>(null);
  let noteEl = $state<HTMLInputElement | null>(null);

  const repoPath = $derived($currentRepoPath);
  const statuses = $derived($repoStore.statuses);
  const dirtyCount = $derived(statuses.length);
  const stagedCount = $derived($repoStore.stagedCount);
  const conflictedCount = $derived($repoStore.conflictedCount);

  /**
   * Scope is a choice only while some — not all — changes are staged. The
   * pick is derived rather than written by an effect, so a background status
   * refresh cannot overwrite what the user selected; it only decides whether
   * the choice still exists.
   */
  const scopeSelectable = $derived(stagedCount > 0 && stagedCount < dirtyCount);
  const scope = $derived<"staged" | "all">(scopeSelectable ? (scopeChoice ?? "staged") : "all");

  const activeFiles = $derived(
    scope === "staged" ? statuses.filter((s) => s.is_staged) : statuses,
  );

  const disabledReason = $derived(
    !repoPath
      ? AGENT_COMMIT_NO_REPO
      : conflictedCount > 0
        ? AGENT_COMMIT_CONFLICTS
        : dirtyCount === 0
          ? AGENT_COMMIT_CLEAN
          : null,
  );

  /**
   * The prompt, or why it could not be built. Kept apart so a failure is
   * shown as an error and never handed to an agent as if it were the prompt.
   */
  const prompt = $derived.by((): { text: string; error: string | null } => {
    if (!repoPath) return { text: "", error: AGENT_COMMIT_NO_REPO };
    try {
      return {
        text: formatCommitAgentPrompt({
          repoPath,
          files: activeFiles.map((f) => ({
            path: f.path,
            status: f.status_code,
            isStaged: f.is_staged,
          })),
          onlyStaged: scope === "staged",
          instruction: userNote.trim() || undefined,
        }),
        error: null,
      };
    } catch (err: unknown) {
      return { text: "", error: failure("build", "the prompt", err) };
    }
  });

  const cliCommand = $derived(
    prompt.text && repoPath ? getAgentCommitCliCommand(launcher, prompt.text, repoPath) : "",
  );
  const sdkSnippet = $derived(
    prompt.text && repoPath ? getAgentCommitSdkSnippet(launcher, prompt.text, repoPath) : "",
  );
  const previewText = $derived(
    previewTab === "prompt" ? prompt.text : previewTab === "cli" ? cliCommand : sdkSnippet,
  );

  /** Something stopping a launch right now, in the order the user must fix it. */
  const blockedReason = $derived(disabledReason ?? prompt.error);

  /**
   * Placement and dismissal. The panel is portaled to `<body>` and anchored
   * to its trigger, because every surface that mounts this menu clips its
   * overflow — the sidebar body scrolls, the collapsed rail is
   * `overflow-hidden` and only ~48px wide — and an `absolute` panel inside
   * them was cut off at their edges.
   *
   * `revision` names everything that changes the panel's height. An upward
   * panel is placed by its measured height, so a stale measurement would let
   * it grow down over its own trigger.
   */
  const dismissal = $derived<PopoverOptions>({
    anchor: {
      kind: "element",
      element: triggerEl,
      gap: 6,
      place: direction === "up" ? "above" : "below",
      align: align === "right" ? "end" : "start",
    },
    estimate: { width: 320, height: 280 },
    inset: 8,
    revision: [
      detailsOpen,
      previewTab,
      scopeSelectable,
      launching,
      notice,
      error,
      blockedReason,
    ].join("|"),
    dismiss: {
      inside: `[data-agent-commit-menu="${uid}"], [data-agent-commit-panel="${uid}"]`,
      pointer: "pointerdown",
      escape: "capture",
      scroll: true,
      resize: true,
    },
    onDismiss: (reason: DismissReason) => close({ restoreFocus: reason === "escape" }),
  });

  /** This mount's entry in the one-open-menu slot; compared by identity. */
  const closeThis = () => close();

  onDestroy(() => {
    destroyed = true;
    clearTimeout(copyTimer);
    clearTimeout(closeTimer);
    launchController?.abort();
    if (closeOpenMenu === closeThis) closeOpenMenu = null;
  });

  /**
   * Two of these stay mounted across a repository tab switch (the sidebar
   * header and the collapsed rail), so the switch has to do what a remount
   * did: the panel was opened over the previous repository's changes, the note
   * was written about them, and a launch in flight was started for them.
   * `launcher` is the person's preference, not the repository's, and stays.
   */
  const tabScope = repoScope(
    () => $currentRepoPath,
    () => {
      clearTimeout(copyTimer);
      clearTimeout(closeTimer);
      launchController?.abort();
      launchController = undefined;
      if (closeOpenMenu === closeThis) closeOpenMenu = null;
      open = false;
      scopeChoice = null;
      userNote = "";
      previewTab = "prompt";
      detailsOpen = false;
      launching = false;
      notice = null;
      error = null;
      copied = false;
    },
  );

  async function openMenu() {
    if (disabledReason) return;
    if (closeOpenMenu !== closeThis) closeOpenMenu?.();
    closeOpenMenu = closeThis;
    clearTimeout(closeTimer);
    // A notice or error belongs to the attempt that raised it, not to the
    // next time the panel opens.
    notice = null;
    error = null;
    open = true;
    await tick();
    if (open && !destroyed) noteEl?.focus({ preventScroll: true });
  }

  function close(options: { restoreFocus?: boolean } = {}) {
    clearTimeout(closeTimer);
    closeTimer = undefined;
    if (closeOpenMenu === closeThis) closeOpenMenu = null;
    open = false;
    notice = null;
    if (options.restoreFocus) restoreFocusTo(triggerEl);
  }

  function toggle() {
    if (open) close();
    else void openMenu();
  }

  async function handleLaunch(targetLauncher: PromptLauncher) {
    if (launching) return;
    // Captured now: the prompt is derived, and a status refresh during the
    // await must not change what this launch is reported as having sent.
    const repo = repoPath;
    const text = prompt.text;
    if (blockedReason || !repo || !text) {
      error = blockedReason ?? AGENT_COMMIT_NO_REPO;
      return;
    }

    launcher = targetLauncher;
    launching = true;
    error = null;
    notice = null;
    clearTimeout(closeTimer);
    const epoch = tabScope.epoch;
    const stale = () => destroyed || !tabScope.isCurrent(epoch);
    launchController = new AbortController();

    try {
      const res = await launchAgentCommit(
        {
          repoPath: repo,
          launcher: targetLauncher,
          prompt: text,
          signal: launchController.signal,
        },
        (openState) => repoStore.setTerminalOpen(openState),
      );

      if (stale()) return;
      if (res.ok) {
        notice = res.notice ?? "Agent session opened in the terminal.";
        if (open) closeTimer = setTimeout(() => close(), SUCCESS_CLOSE_MS);
      } else {
        error = failure("open", "the agent session", res.error ?? "No reason was reported");
      }
    } catch (err: unknown) {
      if (!stale()) error = failure("open", "the agent session", err);
    } finally {
      if (!stale()) launching = false;
    }
  }

  async function handleCopy(text: string) {
    if (!text) return;
    error = null;
    const epoch = tabScope.epoch;
    const ok = await copyText(text);
    if (destroyed || !tabScope.isCurrent(epoch)) return;
    if (ok) {
      copied = true;
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => {
        copied = false;
      }, COPIED_MS);
    } else {
      error = "Couldn't copy to the clipboard.";
    }
  }
</script>

<div
  class="relative inline-flex {segment ? 'items-stretch self-stretch' : 'items-center'}"
  data-agent-commit-menu={uid}
>
  {#if segment}
    <button
      bind:this={triggerEl}
      type="button"
      onclick={toggle}
      aria-expanded={open}
      aria-haspopup="dialog"
      aria-controls={open ? panelId : undefined}
      aria-label="Ask agent"
      disabled={Boolean(disabledReason)}
      title={disabledReason ?? "Ask Antigravity or Claude to quickly commit these changes"}
      class="gp-btn h-full rounded-none px-2.5 shadow-none"
      data-variant="primary"
    >
      <Sparkles size={12} class="shrink-0" />
    </button>
  {:else if compact}
    <button
      bind:this={triggerEl}
      type="button"
      onclick={toggle}
      aria-expanded={open}
      aria-haspopup="dialog"
      aria-controls={open ? panelId : undefined}
      disabled={Boolean(disabledReason)}
      title={disabledReason ?? "Ask Antigravity or Claude to quickly commit these changes"}
      aria-label={iconOnly ? "Ask agent" : undefined}
      class={iconOnly ? "gp-icon-btn hover:text-accent" : "gp-btn text-textMuted hover:text-accent"}
      data-size="sm"
    >
      <Sparkles size={iconOnly ? 14 : 11} class="text-accent shrink-0" />
      {#if !iconOnly}<span class="font-sans">Ask agent</span>{/if}
    </button>
  {:else}
    <button
      bind:this={triggerEl}
      type="button"
      onclick={toggle}
      aria-expanded={open}
      aria-haspopup="dialog"
      aria-controls={open ? panelId : undefined}
      disabled={Boolean(disabledReason)}
      title={disabledReason ?? "Ask Antigravity or Claude to review changes and commit"}
      class="gp-btn text-textMuted hover:text-textPrimary"
      data-size="sm"
    >
      <Sparkles size={12} class="text-accent shrink-0" />
      <span>Ask agent to commit</span>
      <ChevronDown size={11} class="opacity-70" />
    </button>
  {/if}
</div>

{#if open}
  <!-- `use:portal` precedes `use:popover`: the popover must measure the node
       after it has left the clipping pane, not while it is still inside it. -->
  <div
    use:portal={"body"}
    use:popover={dismissal} out:popoverExit
    id={panelId}
    data-agent-commit-panel={uid}
    class="fixed gp-menu gp-pop gp-scroll p-3 w-80 max-w-[calc(100vw-16px)] max-h-[calc(100vh-16px)] overflow-y-auto overscroll-contain flex flex-col gap-2.5 font-sans"
    style="z-index: {LAYERS.MENU}"
    role="dialog"
    aria-label="Ask coding agent to commit"
    data-testid="agent-commit-menu"
  >
    <!-- Header -->
    <div class="flex items-center justify-between pb-1.5">
      <div class="flex items-center gap-1.5">
        <Sparkles size={13} class="text-accent" />
        <span class="text-xs font-semibold text-textPrimary">Ask agent to commit</span>
      </div>
      <button
        type="button"
        onclick={() => close({ restoreFocus: true })}
        class="gp-icon-btn"
        data-size="sm"
        aria-label="Close"
      >
        <X size={12} />
      </button>
    </div>

    <!-- Scope selection (only while some, not all, changes are staged) -->
    {#if scopeSelectable}
      <div class="flex flex-col gap-1">
        <span class="gp-label">Scope</span>
        <SettingSegment
          ariaLabel="Scope"
          options={[
            { value: "staged", label: `Staged (${stagedCount})` },
            { value: "all", label: `All changes (${dirtyCount})` },
          ]}
          value={scope}
          onselect={(next) => (scopeChoice = next)}
        />
      </div>
    {/if}

    <!-- Custom note / instruction -->
    <div class="flex flex-col gap-1">
      <label for={noteId} class="gp-label">
        Note (optional)
      </label>
      <input
        bind:this={noteEl}
        id={noteId}
        bind:value={userNote}
        type="text"
        placeholder="e.g. Focus on UI fix, follow conventional commit…"
        class="gp-field w-full font-sans"
      />
    </div>

    <!-- Primary Action Buttons -->
    <div class="flex flex-col gap-1.5 pt-0.5">
      <button
        type="button"
        disabled={launching || Boolean(blockedReason)}
        title={blockedReason ?? undefined}
        onclick={() => void handleLaunch("agy")}
        class="gp-btn w-full justify-between"
        data-variant="primary"
      >
        <div class="flex items-center gap-2">
          <Sparkles size={13} class="shrink-0" />
          <span>Ask Antigravity (agy)</span>
        </div>
        <Terminal size={12} class="opacity-70 shrink-0" />
      </button>

      <button
        type="button"
        disabled={launching || Boolean(blockedReason)}
        title={blockedReason ?? undefined}
        onclick={() => void handleLaunch("claude")}
        class="gp-btn w-full justify-between"
      >
        <div class="flex items-center gap-2">
          <Bot size={13} class="shrink-0" />
          <span>Ask Claude Code</span>
        </div>
        <Terminal size={12} class="opacity-70 shrink-0" />
      </button>
    </div>

    <!-- Notice / Error banners -->
    {#if launching}
      <div role="status" class="gp-notice" data-tone="info">
        <span>Opening session in the dock…</span>
      </div>
    {/if}

    {#if notice}
      <div role="status" class="gp-notice" data-tone="ok">
        <Check size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
        <span>{notice}</span>
      </div>
    {/if}

    {#if error ?? (!notice && blockedReason)}
      <div role="alert" class="gp-notice" data-tone={error ? "danger" : "info"}>
        <AlertTriangle size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
        <span class="break-words min-w-0">{error ?? blockedReason}</span>
      </div>
    {/if}

    <!-- Expandable Developer CLI / SDK commands -->
    <div class="pt-1.5">
      <button
        type="button"
        aria-expanded={detailsOpen}
        onclick={() => (detailsOpen = !detailsOpen)}
        class="flex items-center justify-between w-full text-micro text-textMuted hover:text-textPrimary transition-colors py-0.5"
      >
        <span class="flex items-center gap-1">
          <Code size={11} />
          <span>CLI & developer SDK</span>
        </span>
        <ChevronDown size={11} class="transition-transform {detailsOpen ? 'rotate-180' : ''}" />
      </button>

      {#if detailsOpen}
        <div class="flex flex-col gap-1.5 mt-1.5">
          <!-- Tabs -->
          <div class="flex items-center gap-2">
            <SettingSegment
              ariaLabel="Preview"
              options={[
                { value: "prompt", label: "Prompt" },
                { value: "cli", label: "CLI command" },
                { value: "sdk", label: "Python SDK" },
              ]}
              value={previewTab}
              onselect={(next) => (previewTab = next)}
            />

            <button
              type="button"
              disabled={!previewText}
              onclick={() => void handleCopy(previewText)}
              class="gp-btn ml-auto"
              data-variant="ghost"
              data-size="sm"
              title="Copy current content"
            >
              {#if copied}
                <Check size={10} />
                <span>Copied</span>
              {:else}
                <Copy size={10} />
                <span>Copy</span>
              {/if}
            </button>
          </div>

          <!-- Content preview -->
          <pre class="w-full max-h-36 overflow-y-auto overscroll-contain p-2 rounded-lg bg-background font-mono text-micro text-textMuted leading-relaxed whitespace-pre-wrap break-all select-all gp-scroll">{previewText}</pre>
        </div>
      {/if}
    </div>
  </div>
{/if}
