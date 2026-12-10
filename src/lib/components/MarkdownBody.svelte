<script lang="ts">
  /**
   * Renders markdown bodies (commit messages, PR/issue text, streaming AI
   * turns, task descriptions, agent messages, …) synchronously on the client.
   * These are not repository files, so nothing is read from disk and relative
   * links have nothing to resolve against.
   */
  import { renderClientMarkdown } from "../files/clientMarkdown";
  import MarkdownContent from "./MarkdownContent.svelte";

  let {
    source = "",
    streaming = false,
    class: className = "text-meta text-textMuted select-text",
  }: {
    source?: string | null;
    /** Auto-closes incomplete blocks (e.g. unclosed code fences) while streaming. */
    streaming?: boolean;
    class?: string;
  } = $props();

  const bodyHtml = $derived(renderClientMarkdown(source ?? "", { streaming }));
</script>

{#if bodyHtml}
  <MarkdownContent html={bodyHtml} class="gp-markdown-compact {className}" />
{/if}
