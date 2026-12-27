<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Reads one file's structured preview and draws it once it is of the kind
   * the caller asked for. Loading, failure and "not readable as this format"
   * are answered here, so each viewer only handles its own data.
   */
  import { untrack, type Snippet } from "svelte";
  import { isExplorerBrowseFolder } from "../../../files/explorerFolder";
  import { fetchFilePreview } from "../../../files/preview/client";
  import { createPreviewFeed, EMPTY_FEED, type PreviewFeedState } from "../../../files/preview/previewFeed";
  import type { FilePreview } from "../../../files/preview/types";
  import { describeError } from "../../../ui/copy/describeFailure";

  let {
    repoPath,
    filePath,
    folderMode = false,
    version,
    kind,
    onOpenSource,
    sourceLabel = "Open source",
    children,
  }: {
    repoPath: string | null;
    filePath: string;
    folderMode?: boolean;
    /** Names the file's bytes; a new value reads the preview again. */
    version: string;
    kind: FilePreview["kind"];
    onOpenSource: () => void;
    sourceLabel?: string;
    children: Snippet<[FilePreview]>;
  } = $props();

  let feed = $state.raw<PreviewFeedState>(EMPTY_FEED);
  const reader = createPreviewFeed(
    (next) => (feed = next),
    (error) => describeError(error, "file"),
  );
  let retries = $state(0);
  // LazyMount spreads a fresh prop bag on every parent update, which invalidates
  // each prop. Deriveds compare by value, so only a real change reads again.
  const key = $derived(`${repoPath ?? ""}\0${filePath}`);

  const shownVersion = $derived(version);
  const folderRead = $derived(folderMode);

  $effect(() => {
    void shownVersion;
    void retries;
    const wanted = key;
    const folder = folderRead;
    const [repo, file] = untrack(() => [repoPath, filePath]);
    if (!repo) return;
    untrack(() => {
      void reader.load(wanted, () => fetchFilePreview(repo, file, folder || isExplorerBrowseFolder(repo)));
    });
    return () => reader.cancel();
  });

  const shown = $derived(feed.key === key ? feed.preview : null);
</script>

{#if shown?.kind === kind}
  <div class="contents" aria-busy={feed.loading}>{@render children(shown)}</div>
{:else if shown || feed.error || !repoPath}
  <div class="flex-1 min-h-0 flex flex-col items-center justify-center gap-3 p-6 text-center text-xs" role="status" data-testid="preview-unavailable">
    <p class="max-w-md text-textPrimary">
      {#if feed.error}
        Couldn't read this preview. {feed.error}
      {:else if shown?.kind === "unreadable"}
        This file can't be shown this way. {shown.reason}
      {:else}
        There is no preview for this file.
      {/if}
    </p>
    <div class="flex items-center gap-2">
      <button type="button" class="gp-btn text-meta" data-size="sm" onclick={onOpenSource}>{sourceLabel}</button>
      {#if feed.error}
        <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => (retries += 1)}>Try again</button>
      {/if}
    </div>
  </div>
{:else}
  <div class="flex-1 min-h-0 flex items-center justify-center text-textMuted text-xs" role="status">Reading the file…</div>
{/if}
