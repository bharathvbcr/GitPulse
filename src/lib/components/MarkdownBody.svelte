<script lang="ts">
  /**
   * Renders markdown bodies (commit messages, PR/issue text, verdicts, …)
   * through MarkDev's renderer. These are not files, so nothing is read from
   * disk and relative links have nothing to resolve against.
   */
  import { onDestroy } from "svelte";
  import { renderMarkDevMarkdown } from "../files/markdevRender";
  import { createMarkdownBodyController } from "../files/markdownBodyController";
  import { formatError } from "../ui/formatError";
  import MarkdownContent from "./MarkdownContent.svelte";

  let {
    source = "",
    class: className = "text-meta text-textMuted select-text",
    streaming = false,
    variant = "compact",
  }: {
    source?: string | null;
    class?: string;
    streaming?: boolean;
    variant?: "compact" | "inline";
  } = $props();

  let bodyHtml = $state("");
  let error = $state<string | null>(null);

  const controller = createMarkdownBodyController({
    render: (text) => renderMarkDevMarkdown(text),
    formatError,
    onHtml: (html) => {
      bodyHtml = html;
    },
    onError: (err) => {
      error = err;
    },
  });

  $effect(() => {
    controller.update(source, streaming);
  });

  onDestroy(() => {
    controller.dispose();
  });
</script>

{#if error}
  <div class="text-meta text-textMuted whitespace-pre-wrap">{source}</div>
  <div class="text-micro text-danger" role="status">Couldn't render this as Markdown. {error}</div>
{:else if bodyHtml}
  <MarkdownContent html={bodyHtml} class="gp-markdown-{variant} {className}" />
{:else if source}
  <div class="text-meta text-textMuted whitespace-pre-wrap">{source}</div>
{/if}
