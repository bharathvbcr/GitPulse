<script lang="ts">
  import { onMount } from "svelte";
  import { sectionShortcutRows, viewShortcutRows } from "../views/viewShortcuts";
  import { featureStore } from "../features/featureStore";
  import { elementHidden, featureReason, surfaceDisabled } from "../features/clamp";
  import { resolveKeymap, type KeybindingActionId } from "../keyboard/keymap";
  import { chordToDisplayTokens, toKeymapActionId } from "../keyboard/keymapBridge";
  import {
    findCombinedKeybindingConflicts,
    formatKeyboardEventAsChord,
    validateKeybinding,
  } from "../keyboard/keymapEditing";
  import { interfaceStore } from "../stores/interfaceStore";
  import { UNBIND_VALUE, canonicalAction, keymapStore } from "../stores/keymapStore";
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

  const resolvedBindings = $derived(
    resolveKeymap($interfaceStore.keymapOverrides, $hostPlatform.os),
  );
  const resolvedById = $derived(
    new Map(resolvedBindings.map((b) => [b.id, b])),
  );
  const customizableBindings = $derived(
    resolvedBindings.filter(
      (b) => !b.feature || featureReason(b.feature, $featureStore.disabled) === undefined,
    ),
  );
  const keyConflicts = $derived(
    findCombinedKeybindingConflicts(
      $keymapStore.keys,
      $interfaceStore.keymapOverrides,
      $hostPlatform.os,
    ),
  );
  const conflictedActions = $derived(
    new Set(keyConflicts.flatMap((c) => c.interfaceActionIds)),
  );

  function captureChord(event: KeyboardEvent, actionId: KeybindingActionId) {
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Escape") {
      recordingAction = null;
      return;
    }
    const chord = formatKeyboardEventAsChord(event, $hostPlatform.os);
    if (!chord) return;
    const verdict = validateKeybinding(actionId, chord, $interfaceStore.keymapOverrides, $hostPlatform.os);
    if (!verdict.ok) {
      // Refused, not stored: the row stays in recording so another chord can be tried.
      recordError = `${chord} was not applied: ${verdict.reason}.`;
      return;
    }
    recordError = null;
    interfaceStore.setKeymapOverride(actionId, chord);
    recordingAction = null;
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

  function isUnboundInKeymap(interfaceId: KeybindingActionId): boolean {
    const keymapId = toKeymapActionId(interfaceId);
    if (!keymapId) return false;
    const globalMap = $keymapStore.keys.global ?? {};
    const hasBound = Object.values(globalMap).some((act) => canonicalAction(act) === keymapId);
    if (hasBound) return false;
    return Object.values(globalMap).some((act) => canonicalAction(act) === UNBIND_VALUE);
  }

  function liveKeysFor(actionId: KeybindingActionId, os: HostOS): string[] {
    if (isUnboundInKeymap(actionId)) return ["Unbound"];
    const binding = resolvedById.get(actionId);
    if (!binding) return [];
    return chordToDisplayTokens(binding.chord, os);
  }

  function liveViewShortcutRows(os: HostOS): ShortcutItem[] {
    const viewIdByDescription = new Map<string, KeybindingActionId>([
      ["Open Work", "view.work"],
      ["Open Code", "view.code"],
      ["Open History", "view.history"],
      ["Open Insights", "view.insights"],
      ["Open Mavi", "view.mavi"],
    ]);
    return viewShortcutRows(os, $featureStore.disabled).map((row) => {
      const actionId = viewIdByDescription.get(row.description);
      const binding = actionId ? resolvedById.get(actionId) : undefined;
      if (!binding || !binding.overridden) return row;
      return {
        ...row,
        keys: chordToDisplayTokens(binding.chord, os),
      };
    });
  }

  // A function of the host because the view chord is not the same words on
  // every host (see viewShortcuts.ts); customizable actions resolve live chords
  // from `resolveKeymap` and `keymapStore`, while fixed rows are authored in
  // macOS notation and mapped below.
  function shortcutCategories(os: HostOS): ShortcutCategory[] {
    const shortcutsOpenBinding = resolvedById.get("shortcuts.open");
    const shortcutsOpenKeys =
      shortcutsOpenBinding?.overridden || isUnboundInKeymap("shortcuts.open")
        ? liveKeysFor("shortcuts.open", os)
        : ["?"];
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
        { keys: liveKeysFor("settings.open", os), description: "Open Settings" },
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
        { keys: liveKeysFor("palette.open", os), description: "Open Command Palette" },
        // Derived, never restated. The hand-written line here promised nine
        // views ("Files, Graph, Diff, Resolve, Blame, Stack, GitHub, Coverage,
        // Health") for months after the app consolidated to four — from the
        // one screen whose entire job is to be right about this.
        ...liveViewShortcutRows(os),
        ...sectionShortcutRows($featureStore.disabled),
        ...(surfaceDisabled("fleet", $featureStore.disabled)
          ? []
          : [{ keys: liveKeysFor("surface.fleet", os), description: "Open the Fleet dashboard" }]),
        ...(surfaceDisabled("agents", $featureStore.disabled)
          ? []
          : [{ keys: liveKeysFor("surface.agents", os), description: "Open the Agents plane" }]),
        ...(elementHidden("terminal", $featureStore.disabled)
          ? []
          : [{ keys: liveKeysFor("dock.toggle", os), description: "Toggle the dock" }]),
        { keys: liveKeysFor("zen.toggle", os), description: "Toggle Zen mode" },
        { keys: liveKeysFor("search.find", os), description: "Search commits (switches to History). In Code it searches the open file; in History → Diff, the diff." },
        { keys: shortcutsOpenKeys, description: "Show keyboard shortcuts cheat sheet" },
        { keys: ["⌘", "⇧", "T"], description: "Toggle dark / light appearance" },
        { keys: liveKeysFor("zoom.in", os), description: "Zoom in — scales the whole interface" },
        { keys: liveKeysFor("zoom.out", os), description: "Zoom out — scales the whole interface" },
        { keys: liveKeysFor("zoom.reset", os), description: "Reset the interface scale to 100%" },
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
        { keys: liveKeysFor("search.find", os), description: "Find in this diff" },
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
    ...shortcutCategories($hostPlatform.os).map((cat) => ({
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

    if ((e.key === "?" || ((e.metaKey || e.ctrlKey) && e.key === "/")) && !isInput && !isOpen && !isModalOccupied()) {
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
            {#if Object.keys($interfaceStore.keymapOverrides).length > 0}
              <button
                type="button"
                class="gp-btn text-micro px-2 py-0.5"
                onclick={() => interfaceStore.resetKeymapOverrides()}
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
            <div class="mb-2 rounded-lg border border-warn bg-warn/10 px-2.5 py-1.5 text-micro text-warn" role="alert" data-testid="shortcuts-conflicts">
              {keyConflicts.length} keybinding conflict{keyConflicts.length === 1 ? "" : "s"} detected —
              {#each keyConflicts as c (`${c.scope}:${c.canonicalChord}`)}
                <span class="ml-1 font-mono">{c.chord} ({c.actions.join(" / ")})</span>
              {/each}
            </div>
          {/if}
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
            {#each customizableBindings as binding (binding.id)}
              {@const recording = recordingAction === binding.id}
              {@const conflict = conflictedActions.has(binding.id)}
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
                      {binding.chord}
                    </button>
                  {/if}
                  {#if binding.overridden}
                    <button
                      type="button"
                      class="text-micro text-textMuted hover:text-textPrimary px-1"
                      title="Reset to default"
                      onclick={() => interfaceStore.setKeymapOverride(binding.id, null)}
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
