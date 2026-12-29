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
  import type { KnownPullRequests } from "../github/pullRequestRefs";
  import { interfaceStore } from "../stores/interfaceStore";
  import { formatError } from "../ui/formatError";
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
    pullRequests = null,
    class: className = "",
    onOpenFile = undefined,
    onToggleCheckbox = undefined,
    plainCode = false,
  }: {
    html: string;
    /** Where the note lives; `null` for text that is not a file. */
    note?: MarkdownNote | null;
    /** The pull requests the text may name; `null` leaves `#12` as text. */
    pullRequests?: KnownPullRequests | null;
    class?: string;
    /**
     * Opens another file of the note's checkout in the pane showing the note;
     * it returns why it did not, when it did not. Omitted, a file link opens
     * on the Code page.
     */
    onOpenFile?: NoteFileHost;
    /** Opt-in handler for interactive GFM task checkboxes; omitted keeps checkboxes read-only. */
    onToggleCheckbox?: (event: MarkdownCheckboxToggleEvent) => void;
    /** Draws code without colours whatever the setting says: a search needs a line's text in one piece. */
    plainCode?: boolean;
  } = $props();

  let container: HTMLDivElement | undefined = $state();
  let notice = $state<string | null>(null);
  const prepared = $derived(prepareRenderedMarkdown(html, note, pullRequests));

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

  async function openPullRequest(number: number, target: { repoPath: string; url: string }) {
    const ticket = ++opening;
    try {
      // Loaded on the click: it brings the repository's navigation, which text
      // that names no pull request never needs.
      const door = await import("../github/openPullRequest");
      if (ticket === opening) await door.openPullRequest(number, target);
    } catch (error) {
      if (ticket === opening) notice = `Couldn't open pull request #${number}. ${formatError(error)}`;
    }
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
      openPullRequest: (number, target) => void openPullRequest(number, target),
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

  const colored = $derived($interfaceStore.markdownCodeColors && !plainCode);
  $effect(() => {
    // The blocks are inserted plain; these are the ones in this document.
    void prepared;
    if (!container || !colored) return;
    const root = container;
    let stopped = false;
    let undo: (() => void) | null = null;
    void import("../files/markdownCodeColors").then(
      ({ colourCodeBlocks }) => {
        if (!stopped) undo = colourCodeBlocks(root);
      },
      () => {
        // Without its chunk the code stays plain, as it is with the setting off.
      },
    );
    return () => {
      stopped = true;
      undo?.();
    };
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
<div bind:this={container} class="gp-markdown {className}" data-code-colors={colored ? "" : undefined}>{@html prepared}</div>
