<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The History control of the open file's path bar. It opens the History panel
   * beside the editor (FileHistoryPanel.svelte), which lists the commits that
   * changed the file and shows the file as of any of them, in place.
   *
   * The path bar's Diff button shows the file's uncommitted change; this is the
   * way back through the ones before it.
   */
  import History from "@lucide/svelte/icons/history";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";

  let {
    repoPath,
    path,
    open = false,
    onToggle,
  }: {
    repoPath: string | null;
    /** Repository-relative path of the open file. */
    path: string;
    open?: boolean;
    /** `byKeyboard`: opened with Enter or Space, so the list takes focus. */
    onToggle?: (byKeyboard: boolean) => void;
  } = $props();

  const name = $derived(path.split("/").pop() ?? path);
</script>

<button
  type="button"
  onclick={(event) => onToggle?.(event.detail === 0)}
  aria-pressed={open}
  disabled={!repoPath}
  class="gp-btn px-1.5! text-micro flex items-center gap-1 {open ? 'text-accent bg-accent/15 border-accent!' : 'text-info'}"
  data-size="sm"
  data-file-history-toggle
  title="{open ? 'Hide' : 'Show'} the commits that changed {name} ({shortcutTextLabel('⌥⇧H', $hostPlatform.os)})"
>
  <History size={11} />
  <span>History</span>
</button>
