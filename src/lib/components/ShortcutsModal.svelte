<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onMount } from "svelte";
  import { sectionShortcutRows, viewShortcutRows } from "../views/viewShortcuts";
  import { featureStore } from "../features/featureStore";
  import { featureReason } from "../features/clamp";
  import { FIXED_SHORTCUT_CATALOG, UNIFIED_ACTION_CATALOG, type KeyActionScope, type KeybindingSpec } from "../keyboard/keymap";
  import { validateScopedRebind } from "../keyboard/keymapEditing";
  import {
    canonicalAction,
    detectKeybindingConflicts,
    effectiveScopeMap,
    eventToConfigChord,
    keymapStore,
  } from "../stores/keymapStore";
  import { resetKeymapWithUndo } from "../settings/bulkResetUndo";
  import { fade, scale } from "svelte/transition";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";
  import { LAYERS } from "../ui/layers";
  import Keyboard from "@lucide/svelte/icons/keyboard";
  import X from "@lucide/svelte/icons/x";
  import Search from "@lucide/svelte/icons/search";
  import Layers from "@lucide/svelte/icons/layers";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import LayoutGrid from "@lucide/svelte/icons/layout-grid";
  import FileCode2 from "@lucide/svelte/icons/file-code-2";
  import FileDiff from "@lucide/svelte/icons/file-diff";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import { terminalGuideShortcuts } from "../terminal/shortcutGuide";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { isModalOccupied } from "../keyboard/modalOccupied";
  import type { HostOS } from "../platform";
  import { hostPlatform } from "../stores/platformStore";
  import { EDITOR_COMMANDS } from "../files/editing/commands";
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
  let recordingAction = $state<string | null>(null);
  let recordError = $state<string | null>(null);

  function scopeFor(spec: KeybindingSpec): Exclude<KeyActionScope, "leader"> {
    return spec.scope === "leader" ? "global" : spec.scope;
  }

  const customizableBindings = $derived.by(() => {
    // Read for the dependency: chords come from keymapStore's methods, which
    // the compiler cannot see, so a rebind must re-run this through the store.
    void $keymapStore;
    const os = $hostPlatform.os;
    return UNIFIED_ACTION_CATALOG.filter(
      (spec) => !spec.feature || featureReason(spec.feature, $featureStore.disabled) === undefined,
    ).map((spec) => {
      const chord = keymapStore.formattedChordForAction(spec.id, os, scopeFor(spec));
      return {
        ...spec,
        chord: chord ?? "Unbound",
        overridden: keymapStore.isActionOverridden(spec.id, os),
      };
    });
  });

  const hasAnyOverride = $derived(customizableBindings.some((b) => b.overridden));

  const keyConflicts = $derived(
    detectKeybindingConflicts($keymapStore.keys, $hostPlatform.os === "macos"),
  );
  const conflictedActions = $derived(
    new Set(keyConflicts.flatMap((c) => c.actions)),
  );

  function captureChord(event: KeyboardEvent, spec: KeybindingSpec) {
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Escape" && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey) {
      recordingAction = null;
      recordError = null;
      return;
    }
    const mac = $hostPlatform.os === "macos";
    const chord = eventToConfigChord(event, mac);
    if (!chord) return;
    const scope = scopeFor(spec);
    const verdict = validateScopedRebind(
      scope,
      spec.id,
      chord,
      effectiveScopeMap($keymapStore.keys, scope, $hostPlatform.os),
      $hostPlatform.os,
      canonicalAction,
    );
    if (!verdict.ok) {
      // Refused, not stored: the row stays in recording so another chord can be tried.
      recordError = `${chord} was not applied: ${verdict.reason}.`;
      return;
    }
    recordError = null;
    keymapStore.rebindAction(scope, spec.id, chord);
    recordingAction = null;
  }

  interface ShortcutItem {
    keys: string[];
    description: string;
    /** Present when this binding is intentionally fixed (OS-reserved, recovery, or ARIA roving). */
    fixed?: string;
  }

  interface ShortcutCategory {
    title: string;
    icon: typeof Keyboard;
    shortcuts: ShortcutItem[];
  }

  const SHEET_DESCRIPTIONS: Readonly<Record<string, string>> = {
    "palette.open": "Open Command Palette",
    "settings.open": "Open Settings",
    "fleet.open": "Open the Fleet dashboard",
    "agents.open": "Open the Agents plane",
    "search.find": "Search commits (switches to History). In Code it searches the open file; in History → Diff, the diff.",
    "appearance.toggle_theme": "Toggle dark / light appearance",
    "git.pull": "Pull from remote",
    "git.push": "Push to remote",
    "diff.find": "Find in this diff",
    "diff.find_next": "Next match (⇧F3 for previous)",
    "diff.toggle_history": "Commit history in the file rail, and back to the files",
    "diff.next_hunk": "Previous / next block of changes",
    "diff.rail_next_file": "Previous / next file in this change",
  };

  function liveRowsForCategories(
    categories: readonly KeybindingSpec["category"][],
    os: HostOS,
    excludeIds?: ReadonlySet<string>,
  ): ShortcutItem[] {
    const rows: ShortcutItem[] = [];
    for (const spec of UNIFIED_ACTION_CATALOG) {
      if (!categories.includes(spec.category)) continue;
      if (excludeIds?.has(spec.id)) continue;
      if (spec.feature && featureReason(spec.feature, $featureStore.disabled) !== undefined) continue;
      const tokens = keymapStore.chordTokensForAction(spec.id, os, scopeFor(spec));
      if (!tokens || tokens.length === 0) continue;
      rows.push({
        keys: tokens,
        description: shortcutTextLabel(SHEET_DESCRIPTIONS[spec.id] ?? spec.description ?? spec.label, os),
      });
    }
    return rows;
  }

  const VIEW_ACTION_IDS = new Set(["view.work", "view.code", "view.history", "view.insights", "view.mavi"]);
  const WORKSPACE_TAB_ACTION_IDS = new Set([
    "repo.open",
    "repo.open_tab",
    "repo.clone",
    "repo.close_tab",
    "repo.reopen_tab",
    "repo.next_tab",
    "repo.prev_tab",
    "repo.tab_1",
    "repo.tab_2",
    "repo.tab_3",
    "repo.tab_4",
    "repo.tab_5",
    "repo.tab_6",
    "repo.tab_7",
    "repo.tab_8",
    "repo.tab_9",
    "repo.move_tab_left",
    "repo.move_tab_right",
    "git.refresh",
  ]);
  const NAV_EXCLUDE_IDS = new Set([...VIEW_ACTION_IDS, ...WORKSPACE_TAB_ACTION_IDS]);

  function liveRowForAction(actionId: string, os: HostOS, fallbackDescription?: string): ShortcutItem | null {
    const spec = UNIFIED_ACTION_CATALOG.find((entry) => entry.id === actionId);
    if (!spec) return null;
    if (spec.feature && featureReason(spec.feature, $featureStore.disabled) !== undefined) return null;
    const tokens = keymapStore.chordTokensForAction(spec.id, os, scopeFor(spec));
    if (!tokens || tokens.length === 0) return null;
    return {
      keys: tokens,
      description: shortcutTextLabel(fallbackDescription ?? SHEET_DESCRIPTIONS[spec.id] ?? spec.description ?? spec.label, os),
    };
  }

  // Managed categories are generated live from the unified keymapStore so custom
  // rebinds and unbinds appear immediately; static entries cover only surface-local
  // or OS-level bindings outside the managed catalog.
  function shortcutCategories(os: HostOS): ShortcutCategory[] {
    // Read for the dependency: chords come from keymapStore's methods, which
    // the compiler cannot see, so a rebind must re-run this through the store.
    void $keymapStore;
    const derivedViewRows = [
      ...viewShortcutRows(os, $featureStore.disabled),
    ].map((row) => ({
      keys: shortcutKeyLabels(row.keys, os),
      description: shortcutTextLabel(row.description, os),
    }));
    const navAndWorkspaceRows = [
      ...liveRowsForCategories(["Navigation", "Workspace", "Views", "Appearance"], os, NAV_EXCLUDE_IDS),
      ...derivedViewRows,
      ...sectionShortcutRows($featureStore.disabled).map((row) => ({
        keys: shortcutKeyLabels(row.keys, os),
        description: shortcutTextLabel(row.description, os),
      })),
    ];
    const gitRows = [
      ...liveRowsForCategories(["Git"], os),
      // The Repository menu binds Push on macOS only (`macos_only_accel` in menu.rs).
      ...(os === "macos" && !keymapStore.isActionOverridden("git.push", os)
        ? [{ keys: shortcutKeyLabels(["⌘", "⇧", "U"], os), description: "Push to remote (Repository menu)" }]
        : []),
    ];
    const diffRows: ShortcutItem[] = [
      ...liveRowsForCategories(["Diff"], os).map((row) => ({
        ...row,
        description: shortcutTextLabel(row.description, os),
      })),
      { keys: ["Esc"], description: "Close the find bar", fixed: "OS-reserved" },
    ];
    const workspaceTabRows: ShortcutItem[] = [
      liveRowForAction("repo.open", os, "Open Repository…"),
      liveRowForAction("repo.open_tab", os, "Open Repository… (new tab)"),
      liveRowForAction("repo.clone", os, "Clone repository…"),
      liveRowForAction("git.refresh", os, "Refresh repository"),
      liveRowForAction("repo.close_tab", os, "Close active repository tab"),
      liveRowForAction("repo.reopen_tab", os, "Reopen closed repository tab"),
      liveRowForAction("repo.next_tab", os, "Cycle to next repository tab"),
      liveRowForAction("repo.prev_tab", os, "Cycle to previous repository tab"),
    ].filter((row): row is ShortcutItem => row !== null);
    const anyRepoTabOverridden = [1, 2, 3, 4, 5, 6, 7, 8, 9].some((n) =>
      keymapStore.isActionOverridden(`repo.tab_${n}`, os),
    );
    if (!anyRepoTabOverridden) {
      const defaultTabRange = { keys: ["⌘", "1–9"], description: "Jump to a repository tab; 9 is the last one" };
      workspaceTabRows.push({
        keys: shortcutKeyLabels(defaultTabRange.keys, os),
        description: shortcutTextLabel(defaultTabRange.description, os),
      });
    } else {
      for (const n of [1, 2, 3, 4, 5, 6, 7, 8, 9]) {
        const row = liveRowForAction(`repo.tab_${n}`, os);
        if (row) workspaceTabRows.push(row);
      }
    }
    const moveLeft = liveRowForAction("repo.move_tab_left", os);
    const moveRight = liveRowForAction("repo.move_tab_right", os);
    if (!keymapStore.isActionOverridden("repo.move_tab_left", os) && !keymapStore.isActionOverridden("repo.move_tab_right", os)) {
      workspaceTabRows.push({
        keys: shortcutKeyLabels(["Ctrl", "⇧", "← / →"], os),
        description: shortcutTextLabel("Move the focused repository tab left or right", os),
      });
    } else {
      if (moveLeft) workspaceTabRows.push(moveLeft);
      if (moveRight) workspaceTabRows.push(moveRight);
    }
    const fixedRows: ShortcutItem[] = FIXED_SHORTCUT_CATALOG.map((entry) => ({
      keys: [...(os === "macos" ? entry.keysMac : entry.keysOther)],
      description: entry.label,
      fixed: entry.reason,
    }));
    const editorRows: ShortcutItem[] = [
      ...liveRowsForCategories(["Code"], os),
      ...[
        { keys: ["Alt", "⇧", "← / →"], description: "Move the focused tab, or send it to the next group", fixed: "Editor-local" },
        { keys: ["Alt", "F5"], description: "Next change in the open file (⇧ for previous)", fixed: "Editor-local" },
        { keys: ["F7"], description: "Next change in a changes tab (⇧F7 for previous)", fixed: "Editor-local" },
      ].map((item) => ({
        keys: shortcutKeyLabels(item.keys, os),
        description: shortcutTextLabel(item.description, os),
        fixed: item.fixed,
      })),
      ...EDITOR_COMMANDS.filter((command) => command.keys !== "").map((command) => ({
        keys: [shortcutTextLabel(command.keys, os)],
        description: `${command.label}, while editing`,
        fixed: "Editor-local",
      })),
    ];
    const tasksRows: ShortcutItem[] = [
      ...liveRowsForCategories(["Tasks"], os),
      ...[
        { keys: ["⇧", "↑ / ↓"], description: "Extend selection across visible cards", fixed: "ARIA roving focus" },
        { keys: ["⌘", "A"], description: "Select all visible cards", fixed: "System Edit menu" },
        { keys: ["⌘", "Z"], description: "Undo last card deletion", fixed: "System Edit menu" },
      ].map((item) => ({
        keys: shortcutKeyLabels(item.keys, os),
        description: shortcutTextLabel(item.description, os),
        fixed: item.fixed,
      })),
    ];
    const conflictsRows: ShortcutItem[] = [
      ...liveRowsForCategories(["Conflicts"], os),
      ...[
        { keys: ["⌘", "Z"], description: "Undo conflict choice", fixed: "System Edit menu" },
        { keys: ["⌘", "⇧", "Z"], description: "Redo conflict choice", fixed: "System Edit menu" },
      ].map((item) => ({
        keys: shortcutKeyLabels(item.keys, os),
        description: shortcutTextLabel(item.description, os),
        fixed: item.fixed,
      })),
    ];
    const githubRows: ShortcutItem[] = [
      ...liveRowsForCategories(["GitHub"], os),
      ...[
        { keys: ["Esc"], description: "Close PR composer or clear PR filter", fixed: "OS-reserved" },
        { keys: ["Enter"], description: "Expand or collapse focused pull request row", fixed: "ARIA widget activation" },
      ].map((item) => ({
        keys: shortcutKeyLabels(item.keys, os),
        description: shortcutTextLabel(item.description, os),
        fixed: item.fixed,
      })),
    ];
    const maviRows: ShortcutItem[] = [
      ...liveRowsForCategories(["Manvi"], os),
      ...[
        { keys: ["↑ / ↓"], description: "Move focus across Manvi rail threads", fixed: "ARIA roving focus" },
        { keys: ["Enter"], description: "Open focused Manvi thread", fixed: "ARIA widget activation" },
      ].map((item) => ({
        keys: shortcutKeyLabels(item.keys, os),
        description: shortcutTextLabel(item.description, os),
        fixed: item.fixed,
      })),
    ];
    const agentRows = liveRowsForCategories(["Agents & Triage"], os);

    return [
      {
        title: "Workspace & Tabs",
        icon: LayoutGrid,
        shortcuts: workspaceTabRows,
      },
      {
        title: "Navigation, Views & Appearance",
        icon: Search,
        shortcuts: navAndWorkspaceRows,
      },
      {
        title: "Git Operations",
        icon: GitBranch,
        shortcuts: gitRows,
      },
      {
        title: "Code editor",
        icon: FileCode2,
        shortcuts: editorRows,
      },
      {
        title: "Diff",
        icon: FileDiff,
        shortcuts: diffRows,
      },
      {
        title: "Conflict Editor",
        icon: GitBranch,
        shortcuts: conflictsRows,
      },
      {
        title: "GitHub & Pull Requests",
        icon: GitBranch,
        shortcuts: githubRows,
      },
      {
        title: "Manvi",
        icon: Layers,
        shortcuts: maviRows,
      },
      {
        title: "Agents & Triage",
        icon: Layers,
        shortcuts: agentRows,
      },
      {
        title: "Tasks Board",
        icon: LayoutGrid,
        shortcuts: tasksRows,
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
        ].map((item) => ({
          keys: shortcutKeyLabels(item.keys, os),
          description: shortcutTextLabel(item.description, os),
        })),
      },
      {
        title: "Command Palette",
        icon: Layers,
        shortcuts: [
          ...PALETTE_MODES.map((mode) => ({
            keys: [mode.prefix || "No prefix"],
            description: `${mode.label} — ${mode.hint}`,
          })),
          ...[
            { keys: ["⌘", "↵"], description: "Open the highlighted file, symbol or match in your editor" },
            { keys: ["⇧", "↵"], description: "Copy the highlighted result's path, name or hash" },
            { keys: ["↑"], description: "In an empty field, bring back earlier searches" },
            { keys: ["Ctrl", "N / P"], description: "Move down or up the results" },
          ].map((item) => ({ keys: shortcutKeyLabels(item.keys, os), description: item.description })),
        ],
      },
      {
        title: "System & Fixed",
        icon: Keyboard,
        shortcuts: fixedRows,
      },
    ].filter((cat) => cat.shortcuts.length > 0);
  }

  let platformCategories: ShortcutCategory[] = $derived([
    ...shortcutCategories($hostPlatform.os),
    {
      title: "Terminal",
      icon: SquareTerminal,
      shortcuts: terminalGuideShortcuts($hostPlatform.os) as ShortcutItem[],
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

    const shortcutsHit = keymapStore.resolveGlobal(e, {
      isInput: Boolean(isInput),
      mac: $hostPlatform.os === "macos",
      disabledFeatures: $featureStore.disabled,
    });
    if (
      (e.key === "?" || (shortcutsHit?.kind === "action" && shortcutsHit.action === "shortcuts.open")) &&
      !isInput &&
      !isOpen && !isModalOccupied()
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
              aria-label="Search shortcuts"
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
                  <div class="min-w-0 flex items-center gap-1.5 flex-wrap">
                    <span data-shortcut-description class="min-w-0 text-xs text-textMuted leading-snug text-pretty">{item.description}</span>
                    {#if item.fixed}
                      <span
                        data-fixed-shortcut
                        title={item.fixed}
                        class="rounded-sm border border-border bg-surfaceHover/60 text-micro font-medium px-1.5 py-0.5 text-textMuted shrink-0"
                      >
                        Fixed · {item.fixed}
                      </span>
                    {/if}
                  </div>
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
            {#if hasAnyOverride}
              <button
                type="button"
                class="gp-btn text-micro px-2 py-0.5"
                onclick={() => {
                  resetKeymapWithUndo();
                  recordingAction = null;
                  recordError = null;
                }}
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
              {@const conflict = conflictedActions.has(binding.id)}
              <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 rounded-xl bg-background/40 border {conflict ? 'border-warn' : 'border-edge'}">
                <span class="text-meta text-textMuted truncate">{binding.label}</span>
                <div class="flex items-center gap-1 shrink-0">
                  {#if recording}
                    <button
                      type="button"
                      class="gp-keycap text-micro px-2 py-0.5 border-accent text-accent"
                      onkeydown={(e) => captureChord(e, binding)}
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
                  {#if binding.chord !== "Unbound" && !recording}
                    <button
                      type="button"
                      class="text-micro text-textMuted hover:text-textPrimary px-1"
                      title="Unbind {binding.label}"
                      aria-label="Unbind {binding.label}"
                      onclick={() => keymapStore.unbindAction(scopeFor(binding), binding.id)}
                    >
                      ×
                    </button>
                  {/if}
                  {#if binding.overridden}
                    <button
                      type="button"
                      class="text-micro text-textMuted hover:text-textPrimary px-1"
                      title="Reset to default"
                      aria-label="Reset {binding.label} to default"
                      onclick={() => keymapStore.resetActionToDefault(binding.id)}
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
