<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** One `MediaViewer` whose file `asset-viewer.html` can switch in place, as a tab does. */
  import { untrack } from "svelte";
  import MediaViewer from "../src/lib/components/files/MediaViewer.svelte";
  import type { FileBlob } from "../src/lib/files/types";

  let { repoPath, initial }: { repoPath: string; initial: FileBlob } = $props();
  let blob = $state.raw(untrack(() => initial));

  export function show(next: FileBlob) {
    blob = next;
  }
</script>

<div style="height: 640px; width: 900px">
  <MediaViewer filePath={blob.path} {blob} {repoPath} />
</div>
