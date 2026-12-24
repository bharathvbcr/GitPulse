<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Mounts the production Markdown surfaces for `markdown.html`: the
   * explorer's MarkDevViewer for a repository file, and MarkdownBody as a
   * commit message uses it. `update` changes what they show in place, so a
   * check can see what a re-render leaves behind. `hostLinks` hands the
   * viewer a way to open linked files itself, as a docked file pane does.
   */
  import { untrack } from "svelte";
  import MarkDevViewer from "../src/lib/components/files/MarkDevViewer.svelte";
  import MarkdownBody from "../src/lib/components/MarkdownBody.svelte";
  import MarkdownContent from "../src/lib/components/MarkdownContent.svelte";
  import type { MarkdownNote } from "../src/lib/files/markdownLinks";
  import type { NoteFileHost } from "../src/lib/files/pendingAnchor";

  type Shown = { filePath: string; text: string; commitBody: string };
  let { initial, width, height = 640 }: { initial: Shown; width: number; height?: number } = $props();

  // The first value only: later changes arrive through `update`.
  let shown = $state<Shown>(untrack(() => ({ ...initial })));
  let hostWidth = $state(untrack(() => width));
  let hostHeight = $state(untrack(() => height));

  /** Set while the viewer stands in a pane that opens files itself; unset, links take the Code page. */
  let openLinked = $state.raw<NoteFileHost | undefined>(undefined);

  export function hostLinks(next: NoteFileHost | undefined) {
    openLinked = next;
  }

  /** A note's page on its own; null takes it off the screen and leaves what it was given, as a closing pane does. */
  let bare = $state.raw<{ html: string; note: MarkdownNote; onOpenFile: NoteFileHost } | null>(null);

  let bareShown = $state(false);

  export function showBare(next: typeof bare) {
    if (next) bare = next;
    bareShown = next !== null;
  }

  export function update(next: Partial<Shown> & { width?: number; height?: number }) {
    const { width: nextWidth, height: nextHeight, ...rest } = next;
    if (typeof nextWidth === "number") hostWidth = nextWidth;
    if (typeof nextHeight === "number") hostHeight = nextHeight;
    shown = { ...shown, ...rest };
  }
</script>

<div data-host="viewer" style="height: {hostHeight}px; width: {hostWidth}px; display: flex; flex-direction: column">
  <MarkDevViewer
    filePath={shown.filePath}
    blob={{ path: shown.filePath, is_binary: false, is_image: false, mime: "text/markdown", text: shown.text }}
    onOpenLinkedFile={openLinked}
    revealScope={openLinked ? "terminal-file:harness" : null}
  />
</div>
<div data-host="commit" style="width: {hostWidth}px; padding: 8px">
  <MarkdownBody source={shown.commitBody} />
</div>
{#if bare && bareShown}
  <div data-host="bare"><MarkdownContent html={bare.html} note={bare.note} onOpenFile={bare.onOpenFile} /></div>
{/if}
