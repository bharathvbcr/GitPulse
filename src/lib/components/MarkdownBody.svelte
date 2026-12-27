<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Renders markdown bodies (commit messages, PR/issue text, verdicts, …)
   * through MarkDev's renderer. These are not files, so nothing is read from
   * disk and relative links have nothing to resolve against.
   *
   * `repoPath` is the checkout the text speaks about, never assumed to be the
   * open one: with it, `#12` links to that repository's pull request.
   */
  import { knownFor } from "../github/knownPullRequests";
  import { renderMarkDevMarkdown } from "../files/markdevRender";
  import type { MarkdownCheckboxToggleEvent } from "../files/markdownLinks";
  import { humanBytes } from "../storage/format";
  import { interfaceStore } from "../stores/interfaceStore";
  import { formatError } from "../ui/formatError";
  import MarkdownContent from "./MarkdownContent.svelte";

  let {
    source = "",
    repoPath = undefined,
    githubText = false,
    class: className = "text-meta text-textMuted select-text",
    onToggleCheckbox = undefined,
  }: {
    source?: string | null;
    repoPath?: string | null;
    /** Written on GitHub, for its renderer (see `renderMarkDevMarkdown`). */
    githubText?: boolean;
    class?: string;
    /** Opt-in handler for interactive GFM task checkboxes; omitted keeps checkboxes read-only. */
    onToggleCheckbox?: (event: MarkdownCheckboxToggleEvent) => void;
  } = $props();

  let bodyHtml = $state("");
  /** Bytes of the text past the renderer's limit, which the page would otherwise leave out unsaid. */
  let omittedBytes = $state(0);
  /** Rendered, perhaps to nothing: a template's hidden comments are all some text holds. */
  let settled = $state(false);
  let error = $state<string | null>(null);
  const known = $derived(knownFor(repoPath));
  const typesetMath = $derived($interfaceStore.markdownMath);

  $effect(() => {
    const text = source ?? "";
    let cancelled = false;
    error = null;
    bodyHtml = "";
    settled = false;
    omittedBytes = 0;
    if (!text) return;
    void renderMarkDevMarkdown(text, null, githubText, typesetMath)
      .then((rendered) => {
        if (cancelled) return;
        bodyHtml = rendered.html;
        omittedBytes = rendered.omittedBytes;
        settled = true;
      })
      .catch((err: unknown) => {
        // Fail closed: the escaped source rather than a blank panel, and the
        // reason beside it rather than nowhere.
        if (!cancelled) error = formatError(err);
      });
    return () => {
      cancelled = true;
    };
  });
</script>

{#if error}
  <div class="text-meta text-textMuted whitespace-pre-wrap">{source}</div>
  <div class="text-micro text-danger" role="status">Couldn't render this as Markdown. {error}</div>
{:else if bodyHtml}
  <MarkdownContent html={bodyHtml} pullRequests={$known} class="gp-markdown-compact {className}" {onToggleCheckbox} />
{:else if settled && githubText}
  <div class="text-meta text-textMuted">Nothing to show: this holds only hidden comments.</div>
{:else if source}
  <div class="text-meta text-textMuted whitespace-pre-wrap">{source}</div>
{/if}
{#if bodyHtml && omittedBytes > 0}
  <div class="text-micro text-textMuted" role="status">
    This text is longer than Waylode renders at once: its last {humanBytes(omittedBytes)}
    is not shown.
  </div>
{/if}
