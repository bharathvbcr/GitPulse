<script lang="ts">
  import { onMount } from "svelte";
  import { sectionShortcutRows, viewShortcutRows } from "../views/viewShortcuts";
  import { REGISTERED_VIEWS } from "../views/viewRegistry";
  import { featureStore } from "../features/featureStore";
  import { elementHidden, surfaceDisabled } from "../features/clamp";
  import {
    chordToDisplayTokens,
    resolveKeymap,
    type KeybindingActionId,
    type ResolvedKeybinding,
  } from "../keyboard/keymap";
  import { interfaceStore } from "../stores/interfaceStore";
  import {
    canonicalAction,
    chordToKeyTokens,
    keymapStore,
    type UserKeysConfig,
  } from "../stores/keymapStore";
  import { fade, scale } from "svelte/transition";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { LAYERS } from "../ui/layers";
  import { Keyboard, X, Search, Layers, GitBranch, LayoutGrid, FileDiff, SquareTerminal, Settings } from "@lucide/svelte";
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
    onOpenSettings,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
    onOpenSettings?: () => void;
  } = $props();

  let filterQuery = $state("");

  function openKeybindingsInSettings() {
    close();
    if (onOpenSettings) {
      onOpenSettings();
      return;
    }
    if (typeof window !== "undefined") {
      window.dispatchEvent(
        new CustomEvent("waylode:open-settings", { detail: { section: "keybindings" } }),
      );
    }
  }

  function formatStoreChordTokens(chord: string, os: HostOS): string[] {
    // Two-key sequences like "]f", "[w", "gd" have no modifier separator.
    if (!chord.includes("+") && !chord.includes("-") && chord.length === 2) {
      return [chord[0], chord[1]];
    }
    const tokens = chordToKeyTokens(chord, os);
    return tokens.length > 0 ? tokens : [chord];
  }

  function findStoreChordTokens(
    keys: UserKeysConfig,
    scope: "global" | "diff" | "terminal" | "tasks" | "view:code",
    actionId: string,
    os: HostOS,
  ): string[] | null {
    const canonical = canonicalAction(actionId);
    const map =
      scope === "view:code"
        ? keys.views?.code
        : keys[scope];
    if (!map) return null;
    for (const [chord, rawAction] of Object.entries(map)) {
      if (canonicalAction(rawAction) === canonical) {
        return formatStoreChordTokens(chord, os);
      }
    }
    return null;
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

  // Live-derived from resolveKeymap(interfaceStore.keymapOverrides, os) and
  // keymapStore.keys so every custom rebinding appears immediately.
  function shortcutCategories(
    os: HostOS,
    resolvedMap: Map<KeybindingActionId, ResolvedKeybinding>,
    keys: UserKeysConfig,
    leaderKey: string,
  ): ShortcutCategory[] {
    const appKeys = (id: KeybindingActionId): string[] => {
      const binding = resolvedMap.get(id);
      return binding ? chordToDisplayTokens(binding.chord, os) : [];
    };

    const diffLiveRows: ShortcutItem[] = (
      [
        ["diff.stage_line", "Stage selected line or hunk"],
        ["diff.unstage_line", "Unstage selected line or hunk"],
        ["diff.next_file", "Next file in diff rail"],
        ["diff.prev_file", "Previous file in diff rail"],
        ["diff.next_hunk", "Next diff hunk"],
        ["diff.prev_hunk", "Previous diff hunk"],
      ] as const
    ).flatMap(([actionId, description]) => {
      const tokens = findStoreChordTokens(keys, "diff", actionId, os);
      return tokens ? [{ keys: tokens, description }] : [];
    });

    const triageLiveRows: ShortcutItem[] = (
      [
        ["global", "agent.next", "Next agent session"],
        ["global", "agent.prev", "Previous agent session"],
        ["global", "agent.next_urgent", "Jump to next urgent agent"],
        ["global", "focus.toggle", "Toggle Agent Focus"],
        ["global", "mavi.approve", "Approve active Mavi permission prompt"],
        ["global", "mavi.deny", "Deny active Mavi permission prompt"],
        ["global", "mavi.next_waiting", "Next waiting Mavi thread"],
        ["global", "mavi.prev_waiting", "Previous waiting Mavi thread"],
        ["global", "worktree.next_review", "Next worktree in review stepper"],
        ["global", "worktree.prev_review", "Previous worktree in review stepper"],
        ["global", "code.goto_definition", "Go to DevMap symbol definition"],
        ["view:code", "code.goto_definition", "Go to definition (in Code view)"],
      ] as const
    ).flatMap(([scope, actionId, description]) => {
      const tokens = findStoreChordTokens(keys, scope, actionId, os);
      return tokens ? [{ keys: tokens, description }] : [];
    });

    if (leaderKey.trim()) {
      triageLiveRows.push({
        keys: formatStoreChordTokens(leaderKey, os),
        description: "Open Leader HUD (press a follow-up key for quick actions)",
      });
    }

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
        { keys: appKeys("settings.open"), description: "Open Settings" },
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
        { keys: appKeys("palette.open"), description: "Open Command Palette" },
        ...viewShortcutRows(os, $featureStore.disabled).map((row) => {
          const view = REGISTERED_VIEWS.find((v) => `Open ${v.label}` === row.description);
          if (!view) return row;
          const liveTokens = appKeys(`view.${view.id}` as KeybindingActionId);
          return liveTokens.length > 0 ? { ...row, keys: liveTokens } : row;
        }),
        ...sectionShortcutRows($featureStore.disabled),
        ...(surfaceDisabled("fleet", $featureStore.disabled)
          ? []
          : [{ keys: appKeys("surface.fleet"), description: "Open the Fleet dashboard" }]),
        ...(surfaceDisabled("agents", $featureStore.disabled)
          ? []
          : [{ keys: appKeys("surface.agents"), description: "Open the Agents plane" }]),
        ...(elementHidden("terminal", $featureStore.disabled)
          ? []
          : [{ keys: appKeys("dock.toggle"), description: "Toggle the dock" }]),
        { keys: appKeys("zen.toggle"), description: "Toggle Zen mode" },
        { keys: appKeys("search.find"), description: "Search commits (switches to History). In Code it searches the open file; in History → Diff, the diff." },
        { keys: appKeys("shortcuts.open"), description: "Show keyboard shortcuts cheat sheet (also ?)" },
        { keys: ["⌘", "⇧", "T"], description: "Toggle dark / light appearance" },
        { keys: appKeys("zoom.in"), description: "Zoom in — scales the whole interface" },
        { keys: appKeys("zoom.out"), description: "Zoom out — scales the whole interface" },
        { keys: appKeys("zoom.reset"), description: "Reset the interface scale to 100%" },
      ],
    },
    {
      title: "Agents, Triage & Leader",
      icon: Keyboard,
      shortcuts: triageLiveRows,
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
        { keys: appKeys("search.find"), description: "Find in this diff" },
        { keys: ["F3"], description: "Next match (⇧F3 for previous)" },
        { keys: ["Esc"], description: "Close the find bar" },
        { keys: ["Alt", "↑ / ↓"], description: "Previous / next file in this change" },
        { keys: ["Alt", "PgUp / PgDn"], description: "Previous / next block of changes" },
        { keys: ["Alt", "H"], description: "Commit history in the file rail, and back to the files" },
        ...diffLiveRows,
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

  let resolvedAppMap = $derived(
    new Map(
      resolveKeymap($interfaceStore.keymapOverrides, $hostPlatform.os).map((b) => [b.id, b]),
    ),
  );

  // The accelerators themselves are bound as CmdOrCtrl and already resolve to
  // Control off macOS; only this printed reference was wrong. Mapping happens
  // before filtering so that searching "ctrl" on Windows finds the rows whose
  // keys are authored as macOS glyphs.
  let platformCategories = $derived([
    ...shortcutCategories(
      $hostPlatform.os,
      resolvedAppMap,
      $keymapStore.keys,
      $keymapStore.leaderKey,
    ).map((cat) => ({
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
      </div>

      <!-- Footer -->
      <div class="p-3 gp-section-edge bg-surfaceHover/20 flex items-center justify-between gap-2 text-meta text-textMuted px-5">
        <span>Tip: Press <kbd class="gp-keycap">?</kbd> anywhere to reopen</span>
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="shortcuts-customize-in-settings"
            onclick={openKeybindingsInSettings}
          >
            <Settings size={12} />
            <span>Customize in Settings…</span>
          </button>
          <button type="button" class="gp-btn px-3!" data-size="sm" onclick={close}>Done</button>
        </div>
      </div>
    </div>
  </div>
{/if}
