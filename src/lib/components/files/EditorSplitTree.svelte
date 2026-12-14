<script lang="ts">
  import type { Component } from "svelte";
  import {
    Columns2,
    FileText,
    Rows2,
    ShieldAlert,
    X,
  } from "@lucide/svelte";
  import type { FileStatus } from "../../stores/repoStore";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import {
    documentConflict,
    documentIn,
    openDocuments,
  } from "../../files/openDocuments";
  import {
    clampSplitRatio,
    DEFAULT_SPLIT_RATIO,
    type EditorGroupNode,
    type SplitDirection,
  } from "../../files/editorGroupTree";
  import { classifyFileChange, statusBadgeLabel } from "../../files/fileStatus";
  import { overwriteNote } from "../../files/overwriteNote";
  import EditorConflictBanner from "./EditorConflictBanner.svelte";
  import MediaViewer from "./MediaViewer.svelte";
  import LazyView from "../LazyView.svelte";
  import EmptyState from "../EmptyState.svelte";
  import LanguageLogo from "../LanguageLogo.svelte";
  import EditorSplitTree from "./EditorSplitTree.svelte";

  interface Props {
    node: EditorGroupNode;
    focusedGroupId: string;
    multiPane: boolean;
    canSplit: boolean;
    activeRoot: string | null;
    isBrowseFolder: boolean;
    statuses: readonly FileStatus[];
    blameLens: boolean;
    editorPaneId: string;
    loadBlame: () => Promise<{ default: Component }>;
    onFocusGroup: (groupId: string) => void;
    onActivateTab: (groupId: string, path: string) => void;
    onPinTab: (groupId: string, path: string) => void;
    onCloseTab: (groupId: string, path: string, event?: MouseEvent) => void;
    onSplitGroup: (groupId: string, direction: SplitDirection) => void;
    onCloseGroup: (groupId: string) => void;
    onResizeSplit: (splitId: string, ratio: number) => void;
    onSaveDraft: (path: string, newContent: string) => Promise<void>;
    onDraftChange: (path: string, newContent: string, sourceContent: string) => void;
    onRequestDiscard: (path: string) => Promise<boolean>;
    onReloadFromDisk: (path: string) => Promise<void>;
    onOverwriteDraft: (path: string) => Promise<void>;
    onSendSelectionToAgent: (text: string, checkout?: string) => void;
  }

  let {
    node,
    focusedGroupId,
    multiPane,
    canSplit,
    activeRoot,
    isBrowseFolder,
    statuses,
    blameLens,
    editorPaneId,
    loadBlame,
    onFocusGroup,
    onActivateTab,
    onPinTab,
    onCloseTab,
    onSplitGroup,
    onCloseGroup,
    onResizeSplit,
    onSaveDraft,
    onDraftChange,
    onRequestDiscard,
    onReloadFromDisk,
    onOverwriteDraft,
    onSendSelectionToAgent,
  }: Props = $props();

  let splitContainerEl: HTMLDivElement | undefined = $state();
  let draggingSplit = $state(false);

  function startSplitResize(e: PointerEvent, splitId: string, direction: SplitDirection) {
    if (e.button !== 0 || !splitContainerEl) return;
    e.preventDefault();
    draggingSplit = true;
    const handle = e.currentTarget as HTMLElement;
    handle.setPointerCapture(e.pointerId);

    const container = splitContainerEl;
    const onMove = (moveEvent: PointerEvent) => {
      const rect = container.getBoundingClientRect();
      const size = direction === "horizontal" ? rect.width : rect.height;
      if (size <= 0) return;
      const offset =
        direction === "horizontal"
          ? moveEvent.clientX - rect.left
          : moveEvent.clientY - rect.top;
      onResizeSplit(splitId, clampSplitRatio(offset / size));
    };

    const onUp = () => {
      draggingSplit = false;
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
  }

  function handleResizeKeydown(
    e: KeyboardEvent,
    splitId: string,
    direction: SplitDirection,
    currentRatio: number,
  ) {
    const step = 0.05;
    if (direction === "horizontal") {
      if (e.key === "ArrowLeft") {
        e.preventDefault();
        onResizeSplit(splitId, clampSplitRatio(currentRatio - step));
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        onResizeSplit(splitId, clampSplitRatio(currentRatio + step));
      }
    } else {
      if (e.key === "ArrowUp") {
        e.preventDefault();
        onResizeSplit(splitId, clampSplitRatio(currentRatio - step));
      } else if (e.key === "ArrowDown") {
        e.preventDefault();
        onResizeSplit(splitId, clampSplitRatio(currentRatio + step));
      }
    }
  }
</script>

{#if node.kind === "split"}
  <div
    bind:this={splitContainerEl}
    data-editor-split={node.id}
    data-split-direction={node.direction}
    class="flex-1 flex min-w-0 min-h-0 overflow-hidden {node.direction === 'horizontal' ? 'flex-row' : 'flex-col'}"
  >
    <div
      class="flex min-w-0 min-h-0 overflow-hidden"
      style="flex: {node.ratio} 1 0%"
    >
      <EditorSplitTree
        node={node.first}
        {focusedGroupId}
        {multiPane}
        {canSplit}
        {activeRoot}
        {isBrowseFolder}
        {statuses}
        {blameLens}
        {editorPaneId}
        {loadBlame}
        {onFocusGroup}
        {onActivateTab}
        {onPinTab}
        {onCloseTab}
        {onSplitGroup}
        {onCloseGroup}
        {onResizeSplit}
        {onSaveDraft}
        {onDraftChange}
        {onRequestDiscard}
        {onReloadFromDisk}
        {onOverwriteDraft}
        {onSendSelectionToAgent}
      />
    </div>

    <div
      role="separator"
      tabindex="0"
      aria-orientation={node.direction === "horizontal" ? "vertical" : "horizontal"}
      aria-label="Resize editor split"
      aria-valuenow={Math.round(node.ratio * 100)}
      aria-valuemin={15}
      aria-valuemax={85}
      data-editor-split-handle={node.id}
      onpointerdown={(e) => startSplitResize(e, node.id, node.direction)}
      ondblclick={() => onResizeSplit(node.id, DEFAULT_SPLIT_RATIO)}
      onkeydown={(e) => handleResizeKeydown(e, node.id, node.direction, node.ratio)}
      class="shrink-0 flex items-center justify-center transition-colors select-none {node.direction === 'horizontal'
        ? 'w-1.5 cursor-col-resize hover:bg-accent/25'
        : 'h-1.5 cursor-row-resize hover:bg-accent/25'} {draggingSplit ? 'bg-accent/35' : 'bg-edge/60'}"
    >
      <span
        class="rounded-full bg-border {node.direction === 'horizontal' ? 'w-0.5 h-6' : 'h-0.5 w-6'}"
        aria-hidden="true"
      ></span>
    </div>

    <div
      class="flex min-w-0 min-h-0 overflow-hidden"
      style="flex: {1 - node.ratio} 1 0%"
    >
      <EditorSplitTree
        node={node.second}
        {focusedGroupId}
        {multiPane}
        {canSplit}
        {activeRoot}
        {isBrowseFolder}
        {statuses}
        {blameLens}
        {editorPaneId}
        {loadBlame}
        {onFocusGroup}
        {onActivateTab}
        {onPinTab}
        {onCloseTab}
        {onSplitGroup}
        {onCloseGroup}
        {onResizeSplit}
        {onSaveDraft}
        {onDraftChange}
        {onRequestDiscard}
        {onReloadFromDisk}
        {onOverwriteDraft}
        {onSendSelectionToAgent}
      />
    </div>
  </div>
{:else}
  {@const isFocused = node.id === focusedGroupId}
  {@const leafPath = node.tabs.active}
  {@const leafDoc = documentIn($openDocuments, activeRoot, leafPath)}
  {@const leafBlob = leafDoc?.blob ?? null}
  {@const leafLoading = Boolean(leafDoc?.loading)}
  {@const leafError = leafDoc?.error ?? null}
  {@const leafDraft = leafDoc?.draft ?? undefined}
  {@const leafDirty = leafDraft !== undefined}
  {@const leafConflict = documentConflict(leafDoc)}

  <div
    data-editor-group={node.id}
    data-editor-group-focused={isFocused ? "true" : undefined}
    onpointerdown={() => {
      if (!isFocused) onFocusGroup(node.id);
    }}
    onfocusin={() => {
      if (!isFocused) onFocusGroup(node.id);
    }}
    class="flex-1 flex flex-col min-w-0 min-h-0 h-full bg-background overflow-hidden relative {multiPane && isFocused
      ? 'ring-1 ring-inset ring-accent/35'
      : ''}"
  >
    {#if multiPane}
      <div
        class="flex items-center gap-1 px-1.5 h-8 shrink-0 {isFocused ? 'bg-surface/65' : 'bg-surface/30'}"
        data-editor-group-bar={node.id}
      >
        <div
          class="flex items-stretch gap-1 min-w-0 flex-1 h-full overflow-x-auto gp-header-scroll py-0.5"
          role="tablist"
          aria-label="Open files in pane"
        >
          {#if node.tabs.tabs.length === 0}
            <span class="text-micro text-faint italic self-center px-1">Empty pane</span>
          {:else}
            {#each node.tabs.tabs as tab (tab.path)}
              {@const isTabActive = tab.path === leafPath}
              {@const tabDirty = documentIn($openDocuments, activeRoot, tab.path)?.draft != null}
              {@const tabKind = isBrowseFolder
                ? "clean"
                : classifyFileChange(statuses.find((s) => s.path === tab.path))}
              <div
                role="tab"
                data-editor-group-tab={tab.path}
                tabindex={isTabActive ? 0 : -1}
                aria-selected={isTabActive}
                onclick={() => onActivateTab(node.id, tab.path)}
                ondblclick={() => onPinTab(node.id, tab.path)}
                onkeydown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    onActivateTab(node.id, tab.path);
                  }
                }}
                class="px-1.5 flex items-center gap-1 rounded text-micro transition-colors shrink-0 max-w-[160px] group cursor-pointer {isTabActive
                  ? 'bg-background text-textPrimary font-semibold shadow-card'
                  : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary'} {tab.preview ? 'italic' : ''}"
                title={tabDirty
                  ? `${tab.path} — Unsaved changes`
                  : tab.preview
                    ? `${tab.path} (preview — double-click to pin)`
                    : tab.path}
              >
                <LanguageLogo filePath={tab.path} size={12} class="shrink-0" />
                <span class="truncate">{tab.name}</span>
                {#if tabDirty}
                  <span
                    class="w-1.5 h-1.5 rounded-full bg-warn not-italic shrink-0"
                    title="Unsaved changes"
                    aria-label="Unsaved changes"
                  ></span>
                {:else if tabKind !== "clean"}
                  <span
                    class="w-1.5 h-1.5 rounded-full bg-accent not-italic shrink-0"
                    title={statusBadgeLabel(tabKind, true)}
                    aria-label={statusBadgeLabel(tabKind, true)}
                  ></span>
                {/if}
                <button
                  type="button"
                  tabindex="-1"
                  onclick={(e) => onCloseTab(node.id, tab.path, e)}
                  class="opacity-0 group-hover:opacity-100 p-0.5 rounded hover:bg-surfaceHover text-textMuted hover:text-danger transition-opacity shrink-0"
                  aria-label={`Close ${tab.name}`}
                  title="Close tab"
                >
                  <X size={10} />
                </button>
              </div>
            {/each}
          {/if}
        </div>

        <div class="flex items-center gap-0.5 shrink-0">
          {#if canSplit}
            <button
              type="button"
              onclick={() => onSplitGroup(node.id, "horizontal")}
              class="gp-icon-btn text-textMuted hover:text-textPrimary"
              data-size="sm"
              aria-label="Split editor right"
              title="Split editor right"
            >
              <Columns2 size={12} />
            </button>
            <button
              type="button"
              onclick={() => onSplitGroup(node.id, "vertical")}
              class="gp-icon-btn text-textMuted hover:text-textPrimary"
              data-size="sm"
              aria-label="Split editor down"
              title="Split editor down"
            >
              <Rows2 size={12} />
            </button>
          {/if}
          <button
            type="button"
            onclick={() => onCloseGroup(node.id)}
            class="gp-icon-btn text-textMuted hover:text-danger"
            data-size="sm"
            aria-label="Close split pane"
            title="Close split pane"
          >
            <X size={12} />
          </button>
        </div>
      </div>
    {/if}

    <div
      id={isFocused ? editorPaneId : `${editorPaneId}-${node.id}`}
      role="tabpanel"
      class="flex-1 flex flex-col min-w-0 min-h-0 h-full bg-background overflow-hidden relative"
    >
      {#if blameLens && isFocused && leafPath}
        <LazyView load={loadBlame} name="Blame" />
      {:else if leafLoading && !leafBlob}
        <div class="flex-1 flex flex-col items-center justify-center text-textMuted text-xs gap-2">
          <span>Loading file contents…</span>
        </div>
      {:else if leafError}
        <div class="flex-1 flex flex-col items-center justify-center text-danger text-xs p-6 text-center">
          <ShieldAlert size={28} class="mb-2 text-danger" />
          <span class="font-semibold text-sm text-danger mb-1">Couldn't read this file.</span>
          <span class="max-w-md font-mono text-meta">{leafError}</span>
        </div>
      {:else if leafBlob && leafPath}
        {#if leafConflict && leafDraft}
          <EditorConflictBanner
            path={leafPath}
            unbased={leafConflict.actual === null}
            overwriteNote={overwriteNote(leafBlob)}
            disk={leafBlob.text ?? ""}
            draft={leafDraft.content}
            onReload={() => void onReloadFromDisk(leafPath)}
            onOverwrite={() => void onOverwriteDraft(leafPath)}
          />
        {/if}
        <MediaViewer
          filePath={leafPath}
          blob={leafBlob}
          repoPath={activeRoot}
          readOnly={isBrowseFolder}
          draftContent={leafDraft?.content ?? null}
          dirty={leafDirty}
          onSave={(newContent) => onSaveDraft(leafPath, newContent)}
          onDraftChange={(newContent, sourceContent) =>
            onDraftChange(leafPath, newContent, sourceContent)}
          onRequestDiscard={() => onRequestDiscard(leafPath)}
          onSendSelectionToAgent={onSendSelectionToAgent}
        />
      {:else}
        <EmptyState
          icon={FileText}
          title="No file opened"
          hint={blameLens
            ? "Blame is on: the file you open shows its line authorship and code age."
            : `Single-click previews a file; double-click pins it. Press ${shortcutTextLabel("⌘P", $hostPlatform.os)} for Quick Open.`}
        />
      {/if}
    </div>
  </div>
{/if}
