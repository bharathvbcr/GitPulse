<script lang="ts">
  /**
   * Renders markdown bodies (commit messages, PR/issue text, verdicts, …)
   * through MarkDev's renderer. These are not files, so nothing is read from
   * disk and relative links have nothing to resolve against.
   */
  import { onDestroy } from "svelte";
  import { renderMarkDevMarkdown } from "../files/markdevRender";
  import { createMarkdownBodyScheduler } from "../files/markdownBodyScheduler";
  import { formatError } from "../ui/formatError";
  import MarkdownContent from "./MarkdownContent.svelte";

  let {
    source = "",
    class: className = "text-meta text-textMuted select-text",
    streaming = false,
    density = "compact",
  }: {
    source?: string | null;
    class?: string;
    streaming?: boolean;
    density?: "compact" | "dense";
  } = $props();

  let bodyHtml = $state("");
  let error = $state<string | null>(null);

  const densityClass = $derived(
    density === "dense" ? "gp-markdown-compact gp-markdown-dense" : "gp-markdown-compact",
  );

  const scheduler = createMarkdownBodyScheduler({
    render: (markdown) => renderMarkDevMarkdown(markdown),
    onHtml: (html) => {
      bodyHtml = html;
    },
    onError: (err) => {
      // Fail closed: the escaped source rather than a blank panel, and the
      // reason beside it rather than nowhere.
      error = formatError(err);
    },
    onClearError: () => {
      error = null;
    },
  });

  $effect(() => {
    scheduler.update(source, streaming);
  });

  onDestroy(() => {
    scheduler.destroy();
  });
</script>

{#if error}
  <div class="text-meta text-textMuted whitespace-pre-wrap [overflow-wrap:anywhere]">{source}</div>
  <div class="text-micro text-danger" role="status">Couldn't render this as Markdown. {error}</div>
{:else if bodyHtml}
  <MarkdownContent html={bodyHtml} class="{densityClass} {className}" />
{:else if source}
  <div class="text-meta text-textMuted whitespace-pre-wrap [overflow-wrap:anywhere]">{source}</div>
{/if}
