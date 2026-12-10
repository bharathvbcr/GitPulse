<script lang="ts">
  /**
   * Renders markdown bodies (commit messages, PR/issue text, verdicts, …)
   * through MarkDev's renderer. These are not files, so nothing is read from
   * disk and relative links have nothing to resolve against.
   */
  import { MAX_RENDER_BYTES, renderMarkDevMarkdown } from "../files/markdevRender";
  import { formatError } from "../ui/formatError";
  import MarkdownContent from "./MarkdownContent.svelte";

  let {
    source = "",
    class: className = "text-meta text-textMuted select-text",
  }: {
    source?: string | null;
    class?: string;
  } = $props();

  let bodyHtml = $state("");
  let omittedBytes = $state(0);
  let error = $state<string | null>(null);

  /** KiB, for the omitted-tail notice. */
  function kib(bytes: number): string {
    return `${Math.max(1, Math.round(bytes / 1024))} KiB`;
  }

  $effect(() => {
    const text = source ?? "";
    let cancelled = false;
    error = null;
    bodyHtml = "";
    omittedBytes = 0;
    if (!text) return;
    void renderMarkDevMarkdown(text)
      .then((rendered) => {
        if (!cancelled) {
          bodyHtml = rendered.html;
          omittedBytes = rendered.omittedBytes;
        }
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
  {#if omittedBytes > 0}
    <div class="gp-md-notice" role="status">
      <span>
        This text is longer than Waylode renders at once ({kib(MAX_RENDER_BYTES)}): its last
        {kib(omittedBytes)} is not shown here.
      </span>
    </div>
  {/if}
  <MarkdownContent html={bodyHtml} class="gp-markdown-compact {className}" />
{:else if source}
  <div class="text-meta text-textMuted whitespace-pre-wrap">{source}</div>
{/if}
