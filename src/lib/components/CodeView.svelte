<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { repoStore } from "../stores/repoStore";
  import { activeSectionFor } from "../views/viewRegistry";
  import ViewSectionPanel from "./ViewSectionPanel.svelte";

  /** Named once: the tab and its panel must agree on the id. */
  const view = "code" as const;
  import FileViewer from "./FileViewer.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";

  /**
   * Code: the working tree, under whichever lens the question needs.
   *
   * Explorer is the file: its rail toggles between the tree and content
   * search, and the open file between the editor and its blame — both used
   * to be sections here. Map is the structural navigator over the consumer
   * repo map — subsystems, entry points, area tests — and does not need a
   * file selected.
   *
   * Explorer is eager (the default section). Map stays lazy.
   */

  let {
    /** Map navigator loader, declared at module scope by App so it stays stable. */
    loadMap,
  }: {
    loadMap: ViewLoader;
  } = $props();

  // With no repository a plain folder is on screen: no section tab names this panel, and only Explorer reads one.
  const section = $derived($repoStore.currentPath ? activeSectionFor("code", $repoStore.viewSections) : null);
</script>

<div class="flex-1 flex flex-col min-h-0">
  <ViewSectionPanel {view} {section}>

    <!-- Sections swap by {#if}, never by {#key}: keying would rebuild the pane
         and replay the entrance fade, and FileViewer would lose its open tabs
         and unsaved drafts on every switch. -->
    {#if section === "map"}
      <LazyView load={loadMap} name="Map" />
    {:else}
      <FileViewer />
    {/if}
  </ViewSectionPanel>
</div>
