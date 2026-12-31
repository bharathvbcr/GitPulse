<!--
  SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
  SPDX-License-Identifier: MIT OR Apache-2.0
-->
<!--
  @component
  Every file that a merge or restack settled by rule. The sentence beside it names the
  first few; this is the whole list, folded.
-->
<script lang="ts">
  import type { AutoResolvedFile } from "../branches/types";
  import { withUnseenShown } from "../workbench/postLandRestack";

  interface Props {
    files: readonly AutoResolvedFile[] | null | undefined;
    /** The branch they are on, where the text around does not say it. */
    branch?: string | null;
  }

  let { files, branch = null }: Props = $props();
</script>

{#if files?.length}
  <details class="text-micro" data-testid="settled-files">
    <summary class="cursor-pointer text-textMuted hover:text-textPrimary">
      All files settled by rule{branch ? withUnseenShown(` on ${branch}`) : ""} ({files.length})
    </summary>
    <ul class="mt-1 space-y-0.5 font-mono text-textMuted">
      {#each files as file, at (at)}
        <li class="break-all">{withUnseenShown(file.path)}</li>
      {/each}
    </ul>
  </details>
{/if}
