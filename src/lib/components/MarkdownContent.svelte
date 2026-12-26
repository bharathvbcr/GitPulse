<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Rendered Markdown in the app's document — the one place that inserts it.
   *
   * The HTML is already sanitized by MarkDev's renderer; what this owns is
   * GitPulse's side of the boundary: ids are namespaced before insertion, and
   * every link is judged on click (`markdownLinks.ts`) so the webview never
   * follows one. A link GitPulse will not open says why, inline.
   */
  import "../styles/markdown.css";
  import { onDestroy } from "svelte";
  import { openExternal } from "../desktop/openExternal";
  import { copyText } from "../desktop/clipboard";
  import { openLinkFromNote } from "../files/openNoteFile";
  import type { NoteFileHost } from "../files/pendingAnchor";
  import {
    enableTaskCheckboxes,
    findFragmentTarget,
    handleMarkdownClick,
    handleMarkdownKeydown,
    prepareRenderedMarkdown,
    type MarkdownCheckboxToggleEvent,
    type MarkdownNote,
  } from "../files/markdownLinks";

  let {
    html,
    note = null,
    class: className = "",
    onOpenFile = undefined,
    onToggleCheckbox = undefined,
  }: {
    html: string;
    /** Where the note lives; `null` for text that is not a file. */
    note?: MarkdownNote | null;
    class?: string;
    /**
     * Opens another file of the note's checkout in the pane showing the note;
     * it returns why it did not, when it did not. Omitted, a file link opens
     * on the Code page.
     */
    onOpenFile?: NoteFileHost;
    /** Opt-in handler for interactive GFM task checkboxes; omitted keeps checkboxes read-only. */
    onToggleCheckbox?: (event: MarkdownCheckboxToggleEvent) => void;
  } = $props();

  let container: HTMLDivElement | undefined = $state();
  let notice = $state<string | null>(null);
  const prepared = $derived(prepareRenderedMarkdown(html, note));

  /** Counts link clicks and documents, so a late answer cannot open a file or speak for an earlier one. */
  let opening = 0;

  $effect(() => {
    // A notice describes the document it was raised on.
    void prepared;
    opening += 1;
    notice = null;
  });
  // A click whose note has left the screen opens nothing.
  onDestroy(() => {
    opening += 1;
  });

  async function openFile(path: string, fragment: string | null, at?: { line: number; column: number | null }) {
    if (!note || !container) return;
    if (path === note.path && !at) {
      const target = fragment ? findFragmentTarget(container, fragment) : null;
      if (fragment && !target) notice = `This document has no section "${fragment}".`;
      (target ?? container).scrollIntoView({ behavior: "smooth", block: "start" });
      return;
    }
    const ticket = ++opening;
    const target = { path, fragment, line: at?.line ?? null, column: at?.column ?? null };
    // The note the click was made in. Another checkout can show the same text,
    // which leaves `prepared` equal and the count where it was.
    const from: MarkdownNote = { repoPath: note.repoPath, path: note.path };
    const wanted = () => ticket === opening && note?.repoPath === from.repoPath && note.path === from.path;
    const refusal = await openLinkFromNote(from, target, onOpenFile, undefined, wanted);
    if (refusal && wanted()) notice = refusal;
  }

  function onActivate(event: MouseEvent) {
    // Middle click would open a link in a new webview window; claim it too.
    if (event.type === "auxclick" && event.button !== 1) return;
    if (!container) return;
    notice = null;
    handleMarkdownClick(event, {
      container,
      note,
      openExternal,
      openFile: (path, fragment, at) => void openFile(path, fragment, at),
      copy: copyText,
      report: (message) => (notice = message),
      onToggleCheckbox,
    });
  }

  $effect(() => {
    // The boxes are inserted disabled; these are the ones in this document.
    void prepared;
    if (container && onToggleCheckbox) return enableTaskCheckboxes(container);
  });

  $effect(() => {
    const el = container;
    if (!el) return;
    el.addEventListener("click", onActivate);
    el.addEventListener("auxclick", onActivate);
    el.addEventListener("keydown", handleMarkdownKeydown);
    return () => {
      el.removeEventListener("click", onActivate);
      el.removeEventListener("auxclick", onActivate);
      el.removeEventListener("keydown", handleMarkdownKeydown);
    };
  });
</script>

{#if notice}
  <div class="gp-md-notice" role="status">
    <span>{notice}</span>
    <button type="button" class="gp-md-notice-dismiss" onclick={() => (notice = null)} aria-label="Dismiss">×</button>
  </div>
{/if}
<div bind:this={container} class="gp-markdown {className}">{@html prepared}</div>
