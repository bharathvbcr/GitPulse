<script lang="ts">
  import { onMount } from "svelte";
  import { sectionShortcutRows, viewShortcutRows } from "../views/viewShortcuts";
  import { featureStore } from "../features/featureStore";
  import { elementHidden, featureReason, surfaceDisabled } from "../features/clamp";
  import { resolveKeymapFromKeys, type KeybindingActionId } from "../keyboard/keymap";
  import {
    formatKeyboardEventAsChord,
    validateKeymapRebind,
  } from "../keyboard/keymapEditing";
  import {
    canonicalAction,
    chordToKeyTokens,
    eventToConfigChord,
    keymapStore,
  } from "../stores/keymapStore";
  import { fade, scale } from "svelte/transition";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { LAYERS } from "../ui/layers";
  import { Keyboard, X, Search, Layers, GitBranch, LayoutGrid, FileDiff, SquareTerminal } from "@lucide/svelte";
  import { terminalGuideShortcuts } from "../terminal/shortcutGuide";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { isModalOccupied } from "../keyboard/modalOccupied";
  import type { HostOS } from "../platform";
  import { hostPlatform } from "../stores/platformStore";
  import { PALETTE_MODES } from "../palette/modes";
  import { shortcutKeyLabels, shortcutTextLabel } from "../ui/platformCopy";

  let {
    isOpen = $bindable(false),
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let filterQuery = $state("");
  let recordingAction = $state<KeybindingActionId | null>(null);
  let recordError = $state<string | null>(null);

  const customizableBindings = $derived(
    resolveKeymapFromKeys($keymapStore.keys.global, $hostPlatform.os).filter(
      (b) => !b.feature || featureReason(b.feature, $featureStore.disabled) === undefined,
    ),
  );
  const keyConflicts = $derived(
    keymapStore.conflicts($hostPlatform.os === "macos"),
  );
  const conflictedActions = $derived(
    new Set(keyConflicts.flatMap((c) => c.actions)),
  );
  const hasCustomOverrides = $derived(
    customizableBindings.some((b) => b.overridden),
  );

  function captureChord(event: KeyboardEvent, actionId: KeybindingActionId) {
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Escape" && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey) {
      recordingAction = null;
      return;
    }
    const os = $hostPlatform.os;
    const displayChord = formatKeyboardEventAsChord(event, os);
    const configChord = eventToConfigChord(event, os === "macos");
    if (!displayChord || !configChord) return;
    const verdict = validateKeymapRebind(actionId, configChord, "global", $keymapStore.keys, os);
    if (!verdict.ok) {
      // Refused, not stored: the row stays in recording so another chord can be tried.
      recordError = `${displayChord} was not applied: ${verdict.reason}.`;
      return;
    }
    recordError = null;
    keymapStore.rebindAction("global", actionId, configChord);
    recordingAction = null;
  }

  /** Looks up the live keycap tokens for a canonical action from the unified keymapStore. */
  function liveActionKeys(
    actionId: string,
    os: HostOS,
    fallback: string[],
    keys: Readonly<Record<string, string>>,
  ): string[] {
    const canonical = canonicalAction(actionId);
    for (const [chord, rawAct] of Object.entries(keys)) {
      if (canonicalAction(rawAct) === canonical) {
        const tokens = chordToKeyTokens(chord, os);
        if (tokens.length > 0) return tokens;
      }
    }
    return fallback;
  }

  interface ShortcutItem {
    keys: string[];
    description: string;
  }

  interface ShortcutCategory {
    title: string;
    icon: typeof Keyboard;
    shortcuts: ShortcutItem[];
  }

  // A function of the host because the view chord is not the same words on
  // every host (see viewShortcuts.ts); everything else is authored in macOS
  // notation and mapped below.
  function shortcutCategories(os: HostOS, globalKeys: Readonly<Record<string, string>>): ShortcutCategory[] {
    const live = (actionId: string, fallback: string[]) => liveActionKeys(actionId, os, fallback, globalKeys);
    const liveViewRows = viewShortcutRows(os, $featureStore.disabled).map((row) => {
      const viewName = row.description.replace(/^Open\s+/i, "").trim().toLowerCase();
      const actionId = `view.${viewName}`;
      return {
        ...row,
        keys: live(actionId, row.keys),
      };
    });
    return [
    {
      title: "Workspace & Tabs",
      icon: LayoutGrid,
      shortcuts: [
        { keys: ["⌘", "O"], description: "Open Repository…" },
        { keys: ["⌘", "T"], description: "Open Repository… (new tab)" },
        { keys: ["⌘", "⇧", "O"], description: "Clone repository…" },
        { keys: ["⌘", "⇧", "W"], description: "Close active repository tab" },
        { keys: ["⌘", "⇧", "Y"], description: "Reopen closed repository tab" },
        { keys: live("settings.open", ["⌘", ","]), description: "Open Settings" },
        { keys: ["Ctrl", "Tab"], description: "Cycle to next repository tab" },
        { keys: ["Ctrl", "⇧", "Tab"], description: "Cycle to previous repository tab" },
        { keys: ["⌘", "1–9"], description: "Jump to a repository tab; 9 is the last one" },
        { keys: ["Ctrl", "⇧", "← / →"], description: "Move the focused repository tab left or right" },
      ],
    },
    {
      title: "Navigation & Command Palette",
      icon: Search,
      shortcuts: [
        { keys: live("palette.open", ["⌘", "K"]), description: "Open Command Palette" },
        // Derived, never restated. The hand-written line here promised nine
        // views ("Files, Graph, Diff, Resolve, Blame, Stack, GitHub, Coverage,
        // Health") for months after the app consolidated to four — from the
        // one screen whose entire job is to be right about this.
        ...liveViewRows,
        ...sectionShortcutRows($featureStore.disabled),
        ...(surfaceDisabled("fleet", $featureStore.disabled)
          ? []
          : [{ keys: live("fleet.open", ["⌘", "⇧", "F"]), description: "Open the Fleet dashboard" }]),
        ...(surfaceDisabled("agents", $featureStore.disabled)
          ? []
          : [{ keys: live("agents.open", ["⌘", "⇧", "A"]), description: "Open the Agents plane" }]),
        ...(elementHidden("terminal", $featureStore.disabled)
          ? []
          : [{ keys: live("terminal.dock", ["Ctrl", "`"]), description: "Toggle the dock" }]),
        { keys: live("zen.toggle", ["⌥", "⇧", "Z"]), description: "Toggle Zen mode" },
        { keys: live("search.find", ["⌘", "F"]), description: "Search commits (switches to History). In Code it searches the open file; in History → Diff, the diff." },
        { keys: ["?"], description: "Show keyboard shortcuts cheat sheet" },
        { keys: ["⌘", "⇧", "T"], description: "Toggle dark / light appearance" },
        { keys: live("zoom.in", ["⌘", "+"]), description: "Zoom in — scales the whole interface" },
        { keys: live("zoom.out", ["⌘", "-"]), description: "Zoom out — scales the whole interface" },
        { keys: live("zoom.reset", ["⌘", "0"]), description: "Reset the interface scale to 100%" },
      ],
    },
    {
      title: "Git Operations & Views",
      icon: GitBranch,
      shortcuts: [
        { keys: ["⌘", "R"], description: "Refresh repository status" },
        { keys: ["⌘", "⇧", "K"], description: "Fetch remotes" },
        { keys: ["⌘", "⇧", "P"], description: "Pull from remote" },
        { keys: ["⌘", "⇧", "U"], description: "Push to remote" },
        { keys: ["⌘", "Enter"], description: "Quick commit in composer" },
        { keys: ["Esc"], description: "Close modal / dismiss overlay" },
        { keys: ["↑", "↓"], description: "Navigate commits or branches in list" },
        { keys: ["Enter"], description: "Select highlighted item or run action" },
      ],
    },
    {
      title: "Diff",
      icon: FileDiff,
      shortcuts: [
        { keys: live("search.find", ["⌘", "F"]), description: "Find in this diff" },
        { keys: ["F3"], description: "Next match (⇧F3 for previous)" },
        { keys: ["Esc"], description: "Close the find bar" },
        { keys: ["Alt", "↑ / ↓"], description: "Previous / next file in this change" },
        { keys: ["Alt", "PgUp / PgDn"], description: "Previous / next block of changes" },
        { keys: ["Alt", "H"], description: "Commit history in the file rail, and back to the files" },
      ],
    },
    {
      title: "Tasks Board",
      icon: LayoutGrid,
      shortcuts: [
        { keys: ["X"], description: "Select or deselect the focused card" },
        { keys: ["Space"], description: "Toggle card selection when cards are selected (or with ⌘)" },
        { keys: ["⇧", "↑ / ↓"], description: "Extend selection across visible cards" },
        { keys: ["⌘", "A"], description: "Select all visible cards" },
        { keys: ["← / →"], description: "Move focused card to previous / next status column" },
        { keys: ["Alt", "↑ / ↓"], description: "Nudge focused card priority higher or lower" },
        { keys: ["E"], description: "Quick-enhance focused card" },
        { keys: ["O"], description: "Open single selected task" },
        { keys: ["/"], description: "Focus task search filter" },
        { keys: ["N"], description: "Create a new task" },
        { keys: ["A"], description: "Focus quick-add field" },
        { keys: ["⌘", "⇧", "C"], description: "Copy selected cards for agent" },
        { keys: ["⌘", "Z"], description: "Undo last card deletion" },
        { keys: ["Del / Backspace"], description: "Delete selected card(s)" },
      ],
    },
    {
      title: "Fleet",
      icon: Layers,
      shortcuts: [
        { keys: ["/"], description: "Focus Fleet filter input" },
        { keys: ["Esc"], description: "Clear Fleet filter or active inspector" },
        { keys: ["S"], description: "Open Fleet Summary inspector" },
        { keys: ["P"], description: "Open Fleet Problems inspector" },
        { keys: ["R"], description: "Rescan all Fleet repositories" },
        { keys: ["1–9"], description: "Jump to Fleet repository row 1–9" },
        { keys: ["↑ / ↓"], description: "Navigate Fleet repository rows (Home / End for first / last)" },
        { keys: ["Enter / Space"], description: "Open selected Fleet repository tab" },
        { keys: ["Del / Backspace"], description: "Remove selected repository from Fleet" },
      ],
    },
    {
      title: "Palette Modes",
      icon: Layers,
      shortcuts: PALETTE_MODES.map((mode) => ({
        keys: [mode.prefix],
        description: `${mode.label} — ${mode.hint}`,
      })),
    },
    ];
  }

  // The accelerators themselves are bound as CmdOrCtrl and already resolve to
  // Control off macOS; only this printed reference was wrong. Mapping happens
  // before filtering so that searching "ctrl" on Windows finds the rows whose
  // keys are authored as macOS glyphs.
  let platformCategories = $derived([
    ...shortcutCategories($hostPlatform.os, $keymapStore.keys.global).map((cat) => ({
      ...cat,
      shortcuts: cat.shortcuts.map((item) => ({
        ...item,
        keys: shortcutKeyLabels(item.keys, $hostPlatform.os),
        // Descriptions carry glyphs too ("Next match (⇧F3 for previous)"), so
        // mapping only the key chips would leave macOS notation in the prose.
        description: shortcutTextLabel(item.description, $hostPlatform.os),
      })),
    })),
    // Already written for this host. A ⌘ on Find would become Ctrl off macOS,
    // and the terminal's find chord there is Ctrl+Shift, not Ctrl.
    {
      title: "Terminal",
      icon: SquareTerminal,
      shortcuts: terminalGuideShortcuts($hostPlatform.os),
    },
  ]);

  let filteredCategories = $derived.by(() => {
    const q = filterQuery.trim().toLowerCase();
    if (!q) return platformCategories;
    return platformCategories.map((cat) => ({
      ...cat,
      shortcuts: cat.shortcuts.filter(
        (s) =>
          s.description.toLowerCase().includes(q) ||
          s.keys.some((k) => k.toLowerCase().includes(q))
      ),
    })).filter((cat) => cat.shortcuts.length > 0);
  });

  function close() {
    isOpen = false;
    filterQuery = "";
    onClose?.();
  }

  function handleKeyDown(e: KeyboardEvent) {
    if (isImeComposition(e)) return;
    const target = e.target as HTMLElement | null;
    const isInput =
      target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable);

    if (
      ((e.key === "?" && !e.metaKey && !e.ctrlKey) ||
        keymapStore.matchesAction(e, "shortcuts.open", $hostPlatform.os)) &&
      !isInput &&
      !isOpen &&
      !isModalOccupied()
    ) {
      e.preventDefault();
      isOpen = true;
    } else if (e.key === "Escape" && isOpen) {
      e.preventDefault();
      close();
    }
  }

  onMount(() => {
    window.addEventListener("keydown", handleKeyDown);
    const openHandler = () => {
      isOpen = true;
    };
    window.addEventListener("gitpulse:shortcuts", openHandler);

    return () => {
      window.removeEventListener("keydown", handleKeyDown);
      window.removeEventListener("gitpulse:shortcuts", openHandler);
    };
  });
</script>

{#if isOpen}
  <div
    role="dialog"
    aria-modal="true"
    aria-label="Keyboard shortcuts"
    tabindex="-1"
    onclick={(e) => e.target === e.currentTarget && close()}
    onkeydown={(e) => isDialogEscape(e) && close()}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.MODAL};"
  >
    <!-- Modal Card -->
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="w-full max-w-2xl max-h-[85vh] gp-card shadow-float rounded-2xl overflow-hidden flex flex-col gp-gpu bg-surface border border-edgeStrong"
    >
      <!-- Header -->
      <div class="p-4 gp-section-edge flex items-center justify-between bg-surfaceHover/30">
        <div class="flex items-center gap-2.5">
          <div class="p-2 rounded-xl bg-accent/10 text-accent ring-1 ring-accent/25">
            <Keyboard size={18} />
          </div>
          <div>
            <h2 class="text-sm font-semibold text-textPrimary">Keyboard shortcuts</h2>
            <p class="text-meta text-textMuted">Waylode navigation and workflow accelerators</p>
          </div>
        </div>

        <div class="flex items-center gap-2">
          <div class="relative">
            <Search size={13} class="absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted" />
            <input
              type="text"
              bind:value={filterQuery}
              placeholder="Search shortcuts…"
              class="gp-field pl-7! text-xs! w-44!" data-size="sm"
            />
          </div>
          <button
            type="button"
            onclick={close}
            aria-label="Close shortcuts modal"
            class="gp-icon-btn"
          >
            <X size={15} />
          </button>
        </div>
      </div>

      <!-- Content -->
      <div class="p-5 overflow-y-auto max-h-[60vh] space-y-6 scroll-py-8" data-dialog-body use:scrollEdgeFade>
        {#each filteredCategories as category (category.title)}
          {@const CatIcon = category.icon}
          <div>
            <div class="mb-2 flex items-center gap-2 text-xs font-semibold text-textPrimary">
              <CatIcon size={14} class="text-accent" />
              <span>{category.title}</span>
            </div>

            <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
              {#each category.shortcuts as item}
                <div class="flex items-center justify-between gap-3 p-2 rounded-xl bg-background/50 border border-edge hover:border-border transition-colors">
                  <span data-shortcut-description class="min-w-0 text-xs text-textMuted leading-snug text-pretty">{item.description}</span>
                  <div class="flex items-center gap-1 shrink-0">
                    {#each item.keys as key}
                      <kbd class="gp-keycap text-meta font-sans font-medium px-1.5 py-0.5">{key}</kbd>
                    {/each}
                  </div>
                </div>
              {/each}
            </div>
          </div>
        {/each}

        {#if filteredCategories.length === 0}
          <div class="text-center py-8 text-xs text-textMuted">
            No shortcuts match "{filterQuery}"
          </div>
        {/if}

        <div class="pt-4">
          <div class="mb-2 flex items-center justify-between">
            <div>
              <div class="text-xs font-semibold text-textPrimary">Customize keybindings</div>
              <p class="text-meta text-textMuted">Click a chord to record a new shortcut (Esc cancels)</p>
            </div>
            {#if hasCustomOverrides}
              <button
                type="button"
                class="gp-btn text-micro px-2 py-0.5"
                onclick={() => keymapStore.resetToDefaults()}
              >
                Reset all
              </button>
            {/if}
          </div>
          {#if recordError}
            <div class="mb-2 rounded-lg border border-warn bg-warn/10 px-2.5 py-1.5 text-micro text-warn" role="alert">
              {recordError}
            </div>
          {/if}
          {#if keyConflicts.length > 0}
            <div class="mb-2 rounded-lg border border-warn bg-warn/10 px-2.5 py-1.5 text-micro text-warn">
              {keyConflicts.length} keybinding conflict{keyConflicts.length === 1 ? "" : "s"} detected — duplicate chords are highlighted.
            </div>
          {/if}
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
            {#each customizableBindings as binding (binding.id)}
              {@const recording = recordingAction === binding.id}
              {@const conflict = conflictedActions.has(binding.canonicalId ?? binding.id) || conflictedActions.has(binding.id)}
              <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-xl bg-background/40 border {conflict ? 'border-warn' : 'border-edge'}">
                <span class="text-meta text-textMuted truncate">{binding.label}</span>
                <div class="flex items-center gap-1 shrink-0">
                  {#if recording}
                    <button
                      type="button"
                      class="gp-keycap text-micro px-2 py-0.5 border-accent text-accent"
                      onkeydown={(e) => captureChord(e, binding.id)}
                      onblur={() => (recordingAction = null)}
                    >
                      Press chord…
                    </button>
                  {:else}
                    <button
                      type="button"
                      class="gp-keycap text-micro px-1.5 py-0.5 cursor-pointer hover:border-accent"
                      title="Click to rebind {binding.label}"
                      onclick={() => { recordError = null; recordingAction = binding.id; }}
                    >
                      {binding.chord || "Unbound"}
                    </button>
                  {/if}
                  {#if binding.overridden}
                    <button
                      type="button"
                      class="text-micro text-textMuted hover:text-textPrimary px-1"
                      title="Reset to default"
                      onclick={() => keymapStore.resetActionToDefault("global", binding.id)}
                    >
                      ↺
                    </button>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        </div>
      </div>

      <!-- Footer -->
      <div class="p-3 gp-section-edge bg-surfaceHover/20 flex items-center justify-between text-meta text-textMuted px-5">
        <span>Tip: Press <kbd class="gp-keycap">?</kbd> anywhere to reopen</span>
        <button type="button" class="gp-btn px-3!" data-size="sm" onclick={close}>Done</button>
      </div>
    </div>
  </div>
{/if}
