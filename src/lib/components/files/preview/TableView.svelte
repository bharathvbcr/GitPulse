<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** A CSV or TSV file as a table: the read, and the grid once it lands. */
  import type { FilePreview, TablePreview } from "../../../files/preview/types";
  import StructuredPreview from "./StructuredPreview.svelte";
  import TableGrid from "./TableGrid.svelte";

  let {
    filePath,
    repoPath,
    folderMode = false,
    version,
    onOpenSource,
  }: {
    filePath: string;
    repoPath: string | null;
    folderMode?: boolean;
    version: string;
    onOpenSource: () => void;
  } = $props();
</script>

<StructuredPreview {repoPath} {filePath} {folderMode} {version} kind="table" {onOpenSource}>
  {#snippet children(preview: FilePreview)}
    <!-- Keyed by file: a sort or a selection belongs to the file it was made in. -->
    {#key `${repoPath ?? ""}\0${filePath}`}
      <TableGrid table={preview as TablePreview} name={filePath} />
    {/key}
  {/snippet}
</StructuredPreview>
