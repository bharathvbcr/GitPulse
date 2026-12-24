<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { untrack } from "svelte";
  import { repoStore, type OpenRepoTab } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { displayName } from "../repos/paths";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";
  import { copyText } from "../desktop/clipboard";
  import { askConfirm, askText } from "../stores/modalStore";
  import {
    confirmCloseGroup as closeGroupConfirm,
    promptRenameGroup as renameGroupPrompt,
  } from "../repos/groupActions";
  import {
    normalizeGroupName,
    type GroupHeaderItem,
    type StackHeaderItem,
  } from "../repos/tabGroups";
  import {
    setGroupInactiveCollapsed,
    setGroupExplicitlyExpanded,
  } from "../repos/groupState";
  import {
    normalizeTabColor,
    TAB_COLORS,
    TAB_COLOR_INK,
    TAB_COLOR_LABEL,
    type TabColor,
  } from "../repos/tabColors";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Pin from "@lucide/svelte/icons/pin";
  import X from "@lucide/svelte/icons/x";
  import FolderOpen from "@lucide/svelte/icons/folder-open";
  import Layers from "@lucide/svelte/icons/layers";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import PinOff from "@lucide/svelte/icons/pin-off";
  import ArrowLeftToLine from "@lucide/svelte/icons/arrow-left-to-line";
  import ArrowRightToLine from "@lucide/svelte/icons/arrow-right-to-line";
  import FolderPlus from "@lucide/svelte/icons/folder-plus";
  import FolderInput from "@lucide/svelte/icons/folder-input";
  import FolderMinus from "@lucide/svelte/icons/folder-minus";
  import FolderTree from "@lucide/svelte/icons/folder-tree";
  import Copy from "@lucide/svelte/icons/copy";
  import CopyX from "@lucide/svelte/icons/copy-x";
  import ShieldOff from "@lucide/svelte/icons/shield-off";
  import PanelRightClose from "@lucide/svelte/icons/panel-right-close";
  import ChevronsDownUp from "@lucide/svelte/icons/chevrons-down-up";
  import ChevronsUpDown from "@lucide/svelte/icons/chevrons-up-down";
  import Eye from "@lucide/svelte/icons/eye";
  import EyeOff from "@lucide/svelte/icons/eye-off";
  import ListCollapse from "@lucide/svelte/icons/list-collapse";
  import UnfoldVertical from "@lucide/svelte/icons/unfold-vertical";
  import FoldVertical from "@lucide/svelte/icons/fold-vertical";
  import Pencil from "@lucide/svelte/icons/pencil";
  import Ungroup from "@lucide/svelte/icons/ungroup";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import LazyMount from "./LazyMount.svelte";
  import { loadRepoGroupPicker, loadRepoLogoChoices } from "./lazyLoaders";

  interface Props {
    menu: { x: number; y: number; id: string } | null;
    groupMenu: { x: number; y: number; group: string } | null;
    stackMenu: { x: number; y: number; key: string } | null;
    stripMenu: { x: number; y: number } | null;
    distinctGroupNames: string[];
    groupHeadersByName: Map<string, GroupHeaderItem>;
    stackHeadersByKey: Map<string, StackHeaderItem>;
    collapsedGroupSet: Set<string>;
    ungroupedTabs: OpenRepoTab[];
    groupCount: number;
    terminalCounts: Map<string, number>;
    onOpen?: () => void;
    closeMenu: (options?: { restoreFocus?: boolean }) => void;
    closeGroupMenu: (options?: { restoreFocus?: boolean }) => void;
    closeStripMenu: (options?: { restoreFocus?: boolean }) => void;
    dismissStackMenu: () => void;
    handlePopupKeydown: (e: KeyboardEvent) => void;
    focusPopup: (element: HTMLElement | undefined) => void;
    inheritedColorNote: (group: string | null | undefined) => string | null;
    tabColorInfo: (tab: OpenRepoTab) => { color: TabColor | null; source: "own" | "group" | null };
    moveFocusedTabTo: (id: string, edge: "start" | "end") => void;
    stackMembers: (info: StackHeaderItem) => OpenRepoTab[];
    memberOf: (info: StackHeaderItem, tab: OpenRepoTab) => { name: string; primary: boolean; agent: string | null };
    selectRepoTab: (id: string) => void;
    setExpanded: (info: StackHeaderItem, open: boolean) => void;
    onOpenLogoBrowser: (tabId: string) => void;
  }

  let {
    menu,
    groupMenu,
    stackMenu,
    stripMenu,
    distinctGroupNames,
    groupHeadersByName,
    stackHeadersByKey,
    collapsedGroupSet,
    ungroupedTabs,
    groupCount,
    terminalCounts,
    onOpen,
    closeMenu,
    closeGroupMenu,
    closeStripMenu,
    dismissStackMenu,
    handlePopupKeydown,
    focusPopup,
    inheritedColorNote,
    tabColorInfo,
    moveFocusedTabTo,
    stackMembers,
    memberOf,
    selectRepoTab,
    setExpanded,
    onOpenLogoBrowser,
  }: Props = $props();

  /** Which page the tab menu shows: its actions, or the group picker its
   *  "Add to group ›" row opens in place. */
  let menuPage = $state<"root" | "group">("root");
  let menuEl: HTMLDivElement | undefined = $state();
  let groupMenuEl: HTMLDivElement | undefined = $state();
  let stackMenuEl: HTMLDivElement | undefined = $state();
  let stripMenuEl: HTMLDivElement | undefined = $state();

  $effect(() => {
    void menu;
    untrack(() => {
      menuPage = "root";
    });
  });

  $effect(() => {
    if (menu && menuEl) focusPopup(menuEl);
  });

  $effect(() => {
    if (groupMenu && groupMenuEl) focusPopup(groupMenuEl);
  });

  $effect(() => {
    if (stripMenu && stripMenuEl) focusPopup(stripMenuEl);
  });

  $effect(() => {
    if (stackMenu && stackMenuEl) focusPopup(stackMenuEl);
  });

  function focusMenuRow(selector: string) {
    window.setTimeout(() => {
      menuEl?.querySelector<HTMLElement>(selector)?.focus();
    }, 0);
  }

  function openGroupPage() {
    menuPage = "group";
    focusMenuRow("[data-group-choice], [data-group-parent], [data-group-new]");
  }

  function closeGroupPage() {
    menuPage = "root";
    focusMenuRow("[data-group-submenu]");
  }

  // The tab menu's keys: ArrowRight on the group row opens the picker page,
  // ArrowLeft or Escape there backs out to the actions (Escape stops here, so
  // the window handler does not close the whole menu); the rest is shared.
  function handleRepoMenuKeydown(e: KeyboardEvent) {
    if (menuPage === "group" && (e.key === "Escape" || e.key === "ArrowLeft")) {
      e.preventDefault();
      e.stopPropagation();
      closeGroupPage();
      return;
    }
    if (
      menuPage === "root" &&
      e.key === "ArrowRight" &&
      e.target instanceof HTMLElement &&
      e.target.hasAttribute("data-group-submenu")
    ) {
      e.preventDefault();
      openGroupPage();
      return;
    }
    handlePopupKeydown(e);
  }

  const groupMenuDismissal = $derived({
    anchor: { kind: "point" as const, x: groupMenu?.x ?? 0, y: groupMenu?.y ?? 0 },
    estimate: { width: 176, height: 160 },
    revision: groupMenu?.group,
    dismiss: { inside: "[data-group-menu]", resize: true, escape: "none" as const },
    onDismiss: () => closeGroupMenu(),
  });

  const menuDismissal = $derived({
    anchor: { kind: "point" as const, x: menu?.x ?? 0, y: menu?.y ?? 0 },
    estimate: { width: 176, height: 150 },
    revision: menu ? `${menu.id}:${menuPage}` : undefined,
    dismiss: { inside: "[data-repo-menu]", resize: true, escape: "none" as const },
    onDismiss: () => closeMenu(),
  });

  const stackMenuDismissal = $derived({
    anchor: { kind: "point" as const, x: stackMenu?.x ?? 0, y: stackMenu?.y ?? 0 },
    estimate: { width: 288, height: 240 },
    revision: stackMenu ? `${stackMenu.key}@${stackMenu.x},${stackMenu.y}` : undefined,
    dismiss: { inside: "[data-stack-menu], [data-stack-switch]", resize: true, escape: "none" as const },
    onDismiss: () => dismissStackMenu(),
  });

  const stripMenuDismissal = $derived({
    anchor: { kind: "point" as const, x: stripMenu?.x ?? 0, y: stripMenu?.y ?? 0 },
    estimate: { width: 176, height: 160 },
    revision: stripMenu ? `${stripMenu.x},${stripMenu.y}` : undefined,
    dismiss: { inside: "[data-strip-menu]", resize: true, escape: "none" as const },
    onDismiss: () => closeStripMenu(),
  });

  async function confirmCloseCheckouts(info: StackHeaderItem, keepId: string | null) {
    const ids = info.tabIds.filter((id) => id !== keepId);
    closeMenu();
    if (ids.length === 0) return;
    const confirmed = await askConfirm({
      title: keepId ? `Close other checkouts of ${info.label}` : `Close every checkout of ${info.label}`,
      message: `Close ${ids.length} ${info.label} ${ids.length === 1 ? "tab" : "tabs"}? The worktrees stay on disk; only the tabs close.`,
      confirmLabel: keepId ? "Close others" : "Close all",
      destructive: true,
    });
    if (!confirmed) return;
    for (const id of ids) {
      await repoStore.closeTab(id);
    }
  }

  async function promptNewGroup(tabId: string) {
    closeMenu();
    const next = await askText({
      title: "New group",
      message: "Enter a name for the new group:",
      placeholder: "e.g. backend, frontend, tools",
      initialValue: "",
      confirmLabel: "Create group",
    });
    if (next !== null && normalizeGroupName(next) !== null) {
      repoStore.setTabGroup(tabId, next);
    }
  }

  async function promptRenameGroup(group: string) {
    closeGroupMenu();
    await renameGroupPrompt(group);
  }

  async function confirmCloseGroup(group: string, count: number) {
    closeGroupMenu();
    await closeGroupConfirm(group, count);
  }

  async function confirmCloseOtherGroups(keepGroup: string) {
    closeGroupMenu();
    const otherTabs = $repoStore.openTabs.filter((t) => {
      const g = normalizeGroupName(t.group);
      return g !== null && g !== keepGroup;
    });
    if (otherTabs.length === 0) return;
    const confirmed = await askConfirm({
      title: "Close other groups",
      message: `Close all ${otherTabs.length} repository ${otherTabs.length === 1 ? "tab" : "tabs"} in other groups?`,
      confirmLabel: "Close other groups",
      destructive: true,
    });
    if (confirmed) {
      for (const tab of otherTabs) {
        await repoStore.closeTab(tab.id);
      }
    }
  }

  async function confirmCloseAllTabs() {
    closeStripMenu();
    const count = $repoStore.openTabs.length;
    if (count === 0) return;
    const confirmed = await askConfirm({
      title: "Close all repositories",
      message: `Close all ${count} open repository ${count === 1 ? "tab" : "tabs"}?`,
      confirmLabel: "Close all",
      destructive: true,
    });
    if (confirmed) {
      const ids = $repoStore.openTabs.map((t) => t.id);
      for (const id of ids) {
        await repoStore.closeTab(id);
      }
    }
  }

  async function copyPath(path: string) {
    closeMenu();
    if (!(await copyText(path))) {
      repoStore.setError("Couldn't copy path to clipboard");
    }
  }
</script>

{#snippet colorChoices(
  label: string,
  current: TabColor | null,
  detail: string | null,
  onPick: (color: TabColor | null) => void,
)}
  <div class="px-2 py-1.5" role="group" aria-label={label}>
    <div class="gp-label">{label}</div>
    {#if detail}
      <div class="pt-0.5 text-micro text-textMuted">{detail}</div>
    {/if}
    <div class="flex items-center gap-1 pt-1">
      <button
        type="button"
        role="menuitem"
        aria-label={current === null ? "No color, selected" : "No color"}
        data-color-choice="none"
        title="No color"
        class="relative size-4 rounded-full border border-border bg-surface {current === null ? 'ring-2 ring-textPrimary' : ''}"
        onclick={() => onPick(null)}
      >
        <span class="pointer-events-none absolute left-1/2 top-1/2 h-px w-3 -translate-x-1/2 -translate-y-1/2 rotate-45 bg-textMuted"></span>
      </button>
      {#each TAB_COLORS as color (color)}
        <button
          type="button"
          role="menuitem"
          aria-label={current === color ? `${TAB_COLOR_LABEL[color]}, selected` : TAB_COLOR_LABEL[color]}
          data-color-choice={color}
          title={TAB_COLOR_LABEL[color]}
          class="size-4 rounded-full border border-edgeSoft {current === color ? 'ring-2 ring-textPrimary' : ''}"
          style:background-color={TAB_COLOR_INK[color]}
          onclick={() => onPick(color)}
        ></button>
      {/each}
    </div>
  </div>
{/snippet}

{#if menu}
  {@const tab = $repoStore.openTabs.find((item) => item.id === menu?.id)}
  {#if tab}
    {@const canMoveLeft = repoStore.canMoveTab(tab.id, -1)}
    {@const canMoveRight = repoStore.canMoveTab(tab.id, 1)}
    <div
      bind:this={menuEl}
      use:portal={"body"}
      use:popover={menuDismissal} out:popoverExit
      data-repo-menu
      role="menu"
      aria-label={`Repository actions for ${tab.label}`}
      tabindex="-1"
      onkeydown={handleRepoMenuKeydown}
      class="fixed min-w-44 gp-menu gp-pop text-meta text-textPrimary"
      style="z-index: {LAYERS.MENU}"
    >
      {#if menuPage === "group"}
        <LazyMount
          load={loadRepoGroupPicker}
          name="Group picker"
          props={{
            title: tab.group ? "Change group" : "Add to group",
            current: normalizeGroupName(tab.group),
            groups: distinctGroupNames,
            parentFolder: repoStore.parentFolderGroupOf(tab.id),
            onback: closeGroupPage,
            onpick: (group: string | null) => { repoStore.setTabGroup(tab.id, group); closeMenu(); },
            onnew: () => { const id = tab.id; closeMenu(); void promptNewGroup(id); },
          }}
        />
      {:else}
      <button role="menuitem" class="gp-menu-item" title="A pinned tab stays on the strip when its group collapses" onclick={() => { repoStore.pinTab(tab.id, !tab.pinned); closeMenu(); }}>
        {#if tab.pinned}<PinOff size={12} class="shrink-0 text-textMuted" />{:else}<Pin size={12} class="shrink-0 text-textMuted" />{/if}
        <span>{tab.pinned ? "Unpin" : "Pin"} tab</span>
      </button>
      {@render colorChoices(
        "Tab color",
        normalizeTabColor(tab.color),
        !normalizeTabColor(tab.color) && tab.group
          ? inheritedColorNote(tab.group)
          : null,
        (color) => repoStore.setTabColor(tab.id, color),
      )}
      <LazyMount
        load={loadRepoLogoChoices}
        name="Logo choices"
        props={{
          tab,
          color: tabColorInfo(tab).color,
          onbrowse: () => onOpenLogoBrowser(tab.id),
        }}
      />
      <span class="gp-menu-sep" aria-hidden="true"></span>
      <!-- One step left or right is Ctrl+Shift+←/→, the palette, or a drag;
           only the jumps to either end live here. -->
      <button
        role="menuitem"
        class="gp-menu-item {canMoveLeft ? '' : 'opacity-40 pointer-events-none'}"
        aria-disabled={!canMoveLeft}
        onclick={() => {
          if (!canMoveLeft) return;
          moveFocusedTabTo(tab.id, "start");
          closeMenu();
        }}
      >
        <ArrowLeftToLine size={12} class="shrink-0 text-textMuted" />
        <span>Move to start</span>
      </button>
      <button
        role="menuitem"
        class="gp-menu-item {canMoveRight ? '' : 'opacity-40 pointer-events-none'}"
        aria-disabled={!canMoveRight}
        onclick={() => {
          if (!canMoveRight) return;
          moveFocusedTabTo(tab.id, "end");
          closeMenu();
        }}
      >
        <ArrowRightToLine size={12} class="shrink-0 text-textMuted" />
        <span>Move to end</span>
      </button>
      <!-- This menu holds only actions on this one tab. Whole-group actions
           (collapse, rename, close the group) live on the group head's menu;
           strip-wide ones (group by folder, collapse all, open) on the strip's. -->
      <span class="gp-menu-sep" aria-hidden="true"></span>
      <!-- The group row opens the group picker in place of this page: every
           open group, the tab's parent folder, or a new group. -->
      {#if tab.group}
        <button role="menuitem" class="gp-menu-item" data-group-submenu aria-haspopup="menu" aria-expanded="false" onclick={openGroupPage}>
          <FolderInput size={12} class="shrink-0 text-textMuted" />
          <span class="truncate flex-1 min-w-0">Change group ({tab.group})</span>
          <ChevronRight size={12} class="shrink-0 text-textMuted" aria-hidden="true" />
        </button>
        <button role="menuitem" class="gp-menu-item" onclick={() => {
          repoStore.setTabGroup(tab.id, null);
          closeMenu();
        }}>
          <FolderMinus size={12} class="shrink-0 text-textMuted" />
          <span>Remove from group</span>
        </button>
      {:else}
        <button role="menuitem" class="gp-menu-item" data-group-submenu aria-haspopup="menu" aria-expanded="false" onclick={openGroupPage}>
          <FolderPlus size={12} class="shrink-0 text-textMuted" />
          <span class="flex-1 min-w-0">Add to group</span>
          <ChevronRight size={12} class="shrink-0 text-textMuted" aria-hidden="true" />
        </button>
      {/if}
      <span class="gp-menu-sep" aria-hidden="true"></span>
      <button role="menuitem" class="gp-menu-item" onclick={() => void copyPath(tab.path)}>
        <Copy size={12} class="shrink-0 text-textMuted" />
        <span>Copy path</span>
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => {
        const id = tab.id;
        closeMenu();
        void repoStore.revokeTrust(id);
      }}>
        <ShieldOff size={12} class="shrink-0 text-textMuted" />
        <span>Revoke repository trust…</span>
      </button>
      <span class="gp-menu-sep" aria-hidden="true"></span>
      <button role="menuitem" class="gp-menu-item" onclick={() => { void repoStore.closeTab(tab.id); closeMenu(); }}>
        <X size={12} class="shrink-0 text-textMuted" />
        <span>Close</span>
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => { void repoStore.closeOtherTabs(tab.id); closeMenu(); }}>
        <CopyX size={12} class="shrink-0 text-textMuted" />
        <span>Close others</span>
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => { void repoStore.closeTabsToTheRight(tab.id); closeMenu(); }}>
        <PanelRightClose size={12} class="shrink-0 text-textMuted" />
        <span>Close tabs to the right</span>
      </button>
      {/if}
    </div>
  {/if}
{/if}

{#if groupMenu}
  {@const groupHeader = groupHeadersByName.get(groupMenu.group)}
  {#if groupHeader}
    <div
      bind:this={groupMenuEl}
      use:portal={"body"}
      use:popover={groupMenuDismissal} out:popoverExit
      data-group-menu
      role="menu"
      aria-label={`Group actions for ${groupHeader.label}`}
      tabindex="-1"
      onkeydown={handlePopupKeydown}
      class="fixed min-w-44 gp-menu gp-pop text-meta text-textPrimary"
      style="z-index: {LAYERS.MENU}"
    >
      <div class="px-2 pt-1 pb-1.5 gp-label shrink-0">
        Group: {groupHeader.label} ({groupHeader.tabCount})
      </div>
      {@render colorChoices(
        "Group color",
        groupHeader.color,
        null,
        (color) => repoStore.setGroupColor(groupHeader.group, color),
      )}
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          if (groupHeader.isCollapsed || groupHeader.collapsedInactiveCount > 0) {
            if (collapsedGroupSet.has(groupHeader.group)) repoStore.setGroupCollapsed(groupHeader.group, false);
            setGroupExplicitlyExpanded(groupHeader.group, true);
          } else {
            repoStore.setGroupCollapsed(groupHeader.group, true);
          }
          closeGroupMenu();
        }}
      >
        {#if groupHeader.isCollapsed || groupHeader.collapsedInactiveCount > 0}<ChevronsUpDown size={12} class="shrink-0 text-textMuted" />{:else}<ChevronsDownUp size={12} class="shrink-0 text-textMuted" />{/if}
        <span>{groupHeader.isCollapsed || groupHeader.collapsedInactiveCount > 0 ? "Expand group" : "Collapse group"}</span>
      </button>
      {#if groupHeader.isCollapsed}
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => {
            if (collapsedGroupSet.has(groupHeader.group)) repoStore.setGroupCollapsed(groupHeader.group, false);
            setGroupInactiveCollapsed(groupHeader.group, true);
            closeGroupMenu();
          }}
        >
          <EyeOff size={12} class="shrink-0 text-textMuted" />
          <span>Collapse inactive tabs</span>
        </button>
      {:else if groupHeader.collapsedInactiveCount === 0}
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => {
            setGroupInactiveCollapsed(groupHeader.group, true);
            closeGroupMenu();
          }}
        >
          <EyeOff size={12} class="shrink-0 text-textMuted" />
          <span>Collapse inactive tabs</span>
        </button>
      {:else}
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => {
            setGroupExplicitlyExpanded(groupHeader.group, true);
            closeGroupMenu();
          }}
        >
          <Eye size={12} class="shrink-0 text-textMuted" />
          <span>Expand all tabs in group</span>
        </button>
      {/if}
      {#if groupHeader.terminalCount > 0}
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => {
            interfaceStore.toggleCollapseInactiveIncludeShells();
            closeGroupMenu();
          }}
        >
          <SquareTerminal size={12} class="shrink-0 text-textMuted" />
          <span>{$interfaceStore.collapseInactiveIncludeShells ? "Keep tabs with active shells visible" : "Collapse tabs with active shells"}</span>
        </button>
      {/if}
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          repoStore.collapseInactiveGroups();
          closeGroupMenu();
        }}
      >
        <ListCollapse size={12} class="shrink-0 text-textMuted" />
        <span>Collapse inactive groups</span>
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          interfaceStore.setCollapseInactiveGroupTabs(!$interfaceStore.collapseInactiveGroupTabs);
          closeGroupMenu();
        }}
      >
        {#if $interfaceStore.collapseInactiveGroupTabs}<Eye size={12} class="shrink-0 text-textMuted" />{:else}<EyeOff size={12} class="shrink-0 text-textMuted" />{/if}
        <span>{$interfaceStore.collapseInactiveGroupTabs ? "Show all tabs in groups" : "Collapse inactive tabs in all groups"}</span>
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          repoStore.expandAllGroups();
          closeGroupMenu();
        }}
      >
        <UnfoldVertical size={12} class="shrink-0 text-textMuted" />
        <span>Expand all groups</span>
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          repoStore.collapseAllGroups();
          closeGroupMenu();
        }}
      >
        <FoldVertical size={12} class="shrink-0 text-textMuted" />
        <span>Collapse all groups</span>
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          const g = groupHeader.group;
          closeGroupMenu();
          void promptRenameGroup(g);
        }}
      >
        <Pencil size={12} class="shrink-0 text-textMuted" />
        <span>Rename group…</span>
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          repoStore.ungroupTabs(groupHeader.group);
          closeGroupMenu();
        }}
      >
        <Ungroup size={12} class="shrink-0 text-textMuted" />
        <span>Ungroup repositories</span>
      </button>
      {#if ungroupedTabs.length > 0}
        <button
          role="menuitem"
          class="gp-menu-item"
          onclick={() => {
            for (const t of ungroupedTabs) {
              repoStore.setTabGroup(t.id, groupHeader.group);
            }
            closeGroupMenu();
          }}
        >
          <FolderPlus size={12} class="shrink-0 text-textMuted" />
          <span>Add open ungrouped repositories ({ungroupedTabs.length})</span>
        </button>
      {/if}
      <span class="gp-menu-sep" aria-hidden="true"></span>
      {#if groupCount > 1}
        <button
          role="menuitem"
          class="gp-menu-item text-danger hover:text-danger"
          onclick={() => void confirmCloseOtherGroups(groupHeader.group)}
        >
          <CopyX size={12} class="shrink-0" />
          <span>Close other groups…</span>
        </button>
      {/if}
      <button
        role="menuitem"
        class="gp-menu-item text-danger hover:text-danger"
        onclick={() => {
          const g = groupHeader.group;
          const count = groupHeader.tabCount;
          closeGroupMenu();
          void confirmCloseGroup(g, count);
        }}
      >
        <X size={12} class="shrink-0" />
        <span>Close group repositories…</span>
      </button>
    </div>
  {/if}
{/if}

{#if stackMenu}
  {@const info = stackHeadersByKey.get(stackMenu.key)}
  {#if info}
    {@const members = stackMembers(info)}
    <div
      bind:this={stackMenuEl}
      use:portal={"body"}
      use:popover={stackMenuDismissal} out:popoverExit
      id="repo-stack-menu"
      data-stack-menu={info.key}
      role="menu"
      aria-label={`Checkouts of ${info.label}`}
      tabindex="-1"
      onkeydown={handlePopupKeydown}
      class="fixed w-72 max-w-[calc(100vw-1rem)] gp-menu gp-pop text-meta text-textPrimary flex flex-col"
      style="z-index: {LAYERS.MENU}"
    >
      <div class="px-2 pt-1 pb-1.5 gp-label shrink-0 truncate" title={info.root}>
        {info.label} · {info.tabCount} checkouts
      </div>
      <div class="overflow-y-auto overscroll-contain min-h-0 max-h-[min(22rem,calc(100vh-10rem))] space-y-0.5">
        {#each members as tab (tab.id)}
          {@const name = memberOf(info, tab)}
          <div class="flex items-center gap-1 px-0.5" data-stack-member-row={tab.id}>
            <button
              type="button"
              role="menuitem"
              aria-current={tab.isActive ? "true" : undefined}
              class="flex-1 min-w-0 px-2 py-1.5 text-left rounded-lg transition-colors hover:bg-surfaceHover {tab.isActive ? 'bg-accent/10 text-accent' : ''}"
              title={tab.path}
              onclick={() => {
                // Read before closing: the menu's values derive from its state.
                const id = tab.id;
                closeMenu();
                selectRepoTab(id);
              }}
            >
              <div class="flex items-center gap-1.5 min-w-0">
                <span class="truncate font-medium">{name.primary ? `${name.name} (primary)` : name.name}</span>
                {#if name.agent}
                  <span class="gp-pill !px-1.5 !py-0 shrink-0 text-micro" title="Worktree created by {name.agent}">{name.agent}</span>
                {/if}
                {#if tab.isDirty}
                  <span class="w-1.5 h-1.5 rounded-full bg-warn shrink-0" title="Uncommitted changes"></span>
                  <span class="sr-only">uncommitted changes</span>
                {/if}
                {#if tab.conflictedCount > 0}
                  <span class="text-warn shrink-0 font-mono" title="{tab.conflictedCount} conflicted files">{tab.conflictedCount}</span>
                {/if}
                {#if terminalCounts.get(tab.path)}
                  <span class="shrink-0 inline-flex items-center gap-0.5 text-accent" title="{terminalCounts.get(tab.path)} terminal sessions running">
                    <SquareTerminal size={10} aria-hidden="true" />
                    <span class="text-micro tabular-nums">{terminalCounts.get(tab.path)}</span>
                  </span>
                {/if}
              </div>
              <div class="truncate text-micro text-textMuted font-mono">
                {tab.currentBranch ?? (tab.error ? "unavailable" : tab.isLoading ? "loading…" : "detached")}
              </div>
            </button>
            <button
              type="button"
              role="menuitem"
              aria-label={`Close ${name.name}`}
              title="Close this tab (the worktree stays on disk)"
              class="p-1 rounded-full text-textMuted hover:text-danger hover:bg-surfaceHover shrink-0"
              onclick={() => {
                const id = tab.id;
                // The focused row goes with the tab; put focus back in the
                // menu so arrow keys keep working (the menu closes itself if
                // the stack dissolves).
                void repoStore.closeTab(id).then(() => {
                  if (stackMenuEl?.isConnected) focusPopup(stackMenuEl);
                });
              }}
            >
              <X size={11} />
            </button>
          </div>
        {/each}
      </div>
      <span class="gp-menu-sep" aria-hidden="true"></span>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          const target = info;
          const open = !info.isExpanded;
          closeMenu();
          setExpanded(target, open);
        }}
      >
        <Layers size={12} class="shrink-0 text-textMuted" />
        <span>{info.isExpanded ? "Fold into one tab" : "Show each checkout as a tab"}</span>
      </button>
      {#if info.tabCount > 1}
        <button role="menuitem" class="gp-menu-item text-danger hover:text-danger" onclick={() => { const target = info; void confirmCloseCheckouts(target, target.current.id); }}>
          <CopyX size={12} class="shrink-0" />
          <span>Close other worktrees…</span>
        </button>
      {/if}
      <button role="menuitem" class="gp-menu-item text-danger hover:text-danger" onclick={() => { const target = info; void confirmCloseCheckouts(target, null); }}>
        <X size={12} class="shrink-0" />
        <span>Close all {info.tabCount} checkouts…</span>
      </button>
    </div>
  {/if}
{/if}

{#if stripMenu}
  <div
    bind:this={stripMenuEl}
    use:portal={"body"}
    use:popover={stripMenuDismissal} out:popoverExit
    data-strip-menu
    role="menu"
    aria-label="Repository tab strip actions"
    tabindex="-1"
    onkeydown={handlePopupKeydown}
    class="fixed min-w-48 gp-menu gp-pop text-meta text-textPrimary"
    style="z-index: {LAYERS.MENU}"
  >
    <button role="menuitem" class="gp-menu-item" onclick={() => { onOpen?.(); closeStripMenu(); }}>
      <FolderOpen size={12} class="shrink-0 text-textMuted" />
      <span>Open repository…</span>
    </button>
    {#if $repoStore.lastClosed.length > 0}
      <button role="menuitem" class="gp-menu-item" onclick={() => { void repoStore.reopenLastClosed(); closeStripMenu(); }}>
        <RotateCcw size={12} class="shrink-0 text-textMuted" />
        <span>Reopen closed repository ({displayName($repoStore.lastClosed[0])})</span>
      </button>
    {/if}
    <span class="gp-menu-sep" aria-hidden="true"></span>
    <button
      role="menuitem"
      class="gp-menu-item"
      onclick={() => { interfaceStore.setStackWorktreeTabs(!$interfaceStore.stackWorktreeTabs); closeStripMenu(); }}
    >
      <Layers size={12} class="shrink-0 text-textMuted" />
      <span>{$interfaceStore.stackWorktreeTabs ? "Give every worktree its own tab" : "Stack worktrees of one repository"}</span>
    </button>
    <button role="menuitem" class="gp-menu-item" onclick={() => { repoStore.groupByParentFolder(); closeStripMenu(); }}>
      <FolderTree size={12} class="shrink-0 text-textMuted" />
      <span>Group all by parent folder</span>
    </button>
    {#if distinctGroupNames.length > 0}
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          interfaceStore.setCollapseInactiveGroupTabs(!$interfaceStore.collapseInactiveGroupTabs);
          closeStripMenu();
        }}
      >
        {#if $interfaceStore.collapseInactiveGroupTabs}<Eye size={12} class="shrink-0 text-textMuted" />{:else}<EyeOff size={12} class="shrink-0 text-textMuted" />{/if}
        <span>{$interfaceStore.collapseInactiveGroupTabs ? "Show all tabs in groups" : "Collapse inactive tabs in groups"}</span>
      </button>
      <button
        role="menuitem"
        class="gp-menu-item"
        onclick={() => {
          interfaceStore.toggleCollapseInactiveIncludeShells();
          closeStripMenu();
        }}
      >
        <SquareTerminal size={12} class="shrink-0 text-textMuted" />
        <span>{$interfaceStore.collapseInactiveIncludeShells ? "Keep tabs with active shells visible" : "Collapse tabs with active shells"}</span>
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => { repoStore.collapseInactiveGroups(); closeStripMenu(); }}>
        <ListCollapse size={12} class="shrink-0 text-textMuted" />
        <span>Collapse inactive groups</span>
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => { repoStore.expandAllGroups(); closeStripMenu(); }}>
        <UnfoldVertical size={12} class="shrink-0 text-textMuted" />
        <span>Expand all groups</span>
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => { repoStore.collapseAllGroups(); closeStripMenu(); }}>
        <FoldVertical size={12} class="shrink-0 text-textMuted" />
        <span>Collapse all groups</span>
      </button>
      <button role="menuitem" class="gp-menu-item" onclick={() => { repoStore.ungroupTabs(); closeStripMenu(); }}>
        <Ungroup size={12} class="shrink-0 text-textMuted" />
        <span>Ungroup all repositories</span>
      </button>
    {/if}
    {#if $repoStore.openTabs.length > 0}
      <span class="gp-menu-sep" aria-hidden="true"></span>
      <button role="menuitem" class="gp-menu-item text-danger hover:text-danger" onclick={() => void confirmCloseAllTabs()}>
        <X size={12} class="shrink-0" />
        <span>Close all repositories…</span>
      </button>
    {/if}
  </div>
{/if}
