<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Explorer's side column: the file tree, or repository-wide content search,
   * both under ONE search field that FileTreePanel owns: it filters names by
   * default, and its contents toggle switches it to content search.
   *
   * Search used to be its own section of Code, so opening a hit swapped the
   * results out for the editor and coming back meant switching sections again.
   * Here the results stay beside the file they opened.
   *
   * The tree stays mounted while Contents is up (hidden, not unmounted): it
   * keeps its folds, filter and scroll position, and a search still running
   * keeps running while the tree is up.
   */
  import type { Snippet } from "svelte";
  import ContentSearch from "../ContentSearch.svelte";
  import ExplorerOpenTarget from "./ExplorerOpenTarget.svelte";
  import FileTreePanel from "./FileTreePanel.svelte";
  import type { SidebarFileOpenTarget } from "../../sidebar/layoutStore";
  import { explorerLens } from "../../files/explorerLens";

  let {
    repoPath = null,
    selectedFile = null,
    revealRequest = null,
    onSelectFile,
    onPinFile,
    onOpenChanges,
    onOpenToSide,
    onSelectMatch,
    onOpenRepo,
    supportsBrowseFolder = false,
    openTarget = null,
    headerActions,
  }: {
    repoPath?: string | null;
    selectedFile?: string | null;
    revealRequest?: { path: string; nonce: number; at?: number } | null;
    onSelectFile?: (path: string, line?: number | null, column?: number | null) => void;
    onPinFile?: (path: string) => void;
    /** Given by a host with editor tabs and groups; without them the tree's menu has neither item. */
    onOpenChanges?: (path: string) => void;
    onOpenToSide?: (path: string) => void;
    onSelectMatch?: (path: string, line: number | null, column: number | null) => void;
    onOpenRepo?: (repoRoot: string, relativePath: string | null) => Promise<void> | void;
    /** True when the host handles opening files from `$explorerBrowseFolder` (e.g. FileViewer / SidebarExplorerPane). */
    supportsBrowseFolder?: boolean;
    /**
     * A host whose clicks can go to more than one place (the sidebar, the
     * dock) gets the shared "Open in" row; the Explorer page and file panes,
     * which open in place, pass nothing and get no row.
     */
    openTarget?: {
      testidPrefix: string;
      targets: readonly SidebarFileOpenTarget[];
      titles?: Partial<Record<SidebarFileOpenTarget, string>>;
    } | null;
    /** The host's own buttons, drawn at the end of the Explorer title row. */
    headerActions?: Snippet;
  } = $props();

  const rail = $derived($explorerLens.rail);
  // Search costs nothing until someone asks for it, and then stays.
  let searchMounted = $state(false);
  $effect(() => {
    if (rail === "search") searchMounted = true;
  });

  let contentPattern = $state("");
  let contentSearch: ContentSearch | undefined = $state();
</script>

{#snippet openTargetRow()}
  {#if openTarget}
    <ExplorerOpenTarget
      testidPrefix={openTarget.testidPrefix}
      targets={openTarget.targets}
      titles={openTarget.titles}
    />
  {/if}
{/snippet}

<div class="h-full flex flex-col min-h-0 overflow-hidden" data-explorer-rail={rail}>
  <FileTreePanel
    {repoPath}
    {selectedFile}
    {revealRequest}
    {onSelectFile}
    {onPinFile}
    {onOpenChanges}
    {onOpenToSide}
    {onOpenRepo}
    {supportsBrowseFolder}
    bind:contentQuery={contentPattern}
    onContentSubmit={() => void contentSearch?.run()}
    {headerActions}
    toolbarRow={openTarget ? openTargetRow : undefined}
  >
    {#snippet contents()}
      {#if searchMounted}
        <!-- A hit opens the way a click in the tree does (preview, and on a
             compact layout the editor comes forward) — including a hit in the
             file already selected, which a bare store selection would not
             announce. -->
        <ContentSearch
          bind:this={contentSearch}
          bind:pattern={contentPattern}
          {repoPath}
          onOpen={(path) => onSelectFile?.(path)}
          {onSelectMatch}
        />
      {/if}
    {/snippet}
  </FileTreePanel>
</div>
