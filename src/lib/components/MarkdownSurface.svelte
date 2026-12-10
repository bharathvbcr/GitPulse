<script lang="ts">
  /**
   * Surface-aware Markdown wrapper around `MarkdownBody` and `MarkdownContent`.
   *
   * Every review, diagnostic, and AI surface declares a semantic `preset`
   * instead of repeating layout utilities or printing raw Markdown. Long-form
   * presets expose optional Rendered/Raw inspection and raw-source Copy
   * controls, while `preset="mavi-stream"` with `streaming={true}` renders
   * instant, sanitized client-side preview HTML with zero IPC calls and hands
   * off seamlessly to canonical Rust MarkDev HTML on completion.
   */
  import { onDestroy, untrack } from "svelte";
  import { Check, Copy } from "@lucide/svelte";
  import MarkdownBody from "./MarkdownBody.svelte";
  import MarkdownContent from "./MarkdownContent.svelte";
  import { createCopyFlash } from "../desktop/clipboard";
  import {
    getMarkdownSurfacePresetConfig,
    shouldUseStreamingPreview,
    type MarkdownSurfacePreset,
  } from "../files/markdownSurface";
  import { renderStreamingMarkdownPreview } from "../files/streamingMarkdownPreview";

  let {
    source = "",
    preset,
    streaming = false,
    label,
    showControls,
    framed,
    copyable = true,
    class: className = "",
  }: {
    source?: string | null;
    preset: MarkdownSurfacePreset;
    /** Active streaming state; only engages the client previewer for `preset="mavi-stream"`. */
    streaming?: boolean;
    /** Optional header label for surfaces with controls. */
    label?: string;
    /** Override whether the Rendered/Raw + Copy bar is shown. */
    showControls?: boolean;
    /** Override whether the surface is wrapped in a framed container. */
    framed?: boolean;
    /** Whether the Copy Markdown button is shown when controls are enabled. */
    copyable?: boolean;
    class?: string;
  } = $props();

  let viewMode = $state<"rendered" | "raw">("rendered");
  let copied = $state(false);
  let handoffHtml = $state("");

  const copyFlash = createCopyFlash((value) => (copied = value), 1600);
  onDestroy(copyFlash.dispose);

  const text = $derived(source ?? "");
  const config = $derived(getMarkdownSurfacePresetConfig(preset));
  const isStreaming = $derived(shouldUseStreamingPreview(preset, streaming));
  const controlsVisible = $derived((showControls ?? config.showControls) && text.trim().length > 0);
  const isFramed = $derived((framed ?? config.framed) && controlsVisible);
  const resolvedLabel = $derived(label ?? (isStreaming ? "Live preview" : config.defaultLabel));
  const streamPreviewHtml = $derived(isStreaming ? renderStreamingMarkdownPreview(text) : "");

  // Keep the last client-side preview HTML alive across the streaming->settled
  // transition so `MarkdownBody` keeps formatted DOM mounted until canonical
  // Rust MarkDev HTML resolves, avoiding blank flashes or scroll jumps.
  $effect(() => {
    if (isStreaming) {
      handoffHtml = streamPreviewHtml;
    } else if (!text) {
      handoffHtml = "";
    } else {
      // Preserve existing handoffHtml if we just transitioned from streaming;
      // otherwise ensure non-streaming surfaces do not reuse stale HTML.
      const prev = untrack(() => handoffHtml);
      if (prev && !text) handoffHtml = "";
    }
  });

  async function copySource() {
    if (!text) return;
    await copyFlash.copy(text);
  }
</script>

{#if text}
  <div
    class="gp-md-surface {className}"
    data-preset={preset}
    data-framed={isFramed ? "" : undefined}
    data-streaming={isStreaming ? "" : undefined}
  >
    {#if controlsVisible}
      <div class="gp-md-surface-bar">
        <div class="gp-md-surface-label">
          {#if isStreaming}
            <span class="gp-md-stream-dot" aria-hidden="true"></span>
          {/if}
          {#if resolvedLabel}
            <span>{resolvedLabel}</span>
          {/if}
        </div>
        <div class="gp-md-surface-actions">
          <div class="gp-md-surface-toggle" role="group" aria-label="Markdown view mode">
            <button
              type="button"
              class="gp-md-surface-toggle-btn"
              data-active={viewMode === "rendered" ? "" : undefined}
              aria-pressed={viewMode === "rendered"}
              onclick={() => (viewMode = "rendered")}
            >
              Rendered
            </button>
            <button
              type="button"
              class="gp-md-surface-toggle-btn"
              data-active={viewMode === "raw" ? "" : undefined}
              aria-pressed={viewMode === "raw"}
              onclick={() => (viewMode = "raw")}
            >
              Raw
            </button>
          </div>
          {#if copyable}
            <button
              type="button"
              class="gp-md-surface-copy"
              aria-label={copied ? "Copied Markdown" : "Copy Markdown"}
              title={copied ? "Copied Markdown" : "Copy Markdown"}
              onclick={() => void copySource()}
            >
              {#if copied}
                <Check size={12} class="text-ok shrink-0" aria-hidden="true" />
                <span>Copied</span>
              {:else}
                <Copy size={12} class="shrink-0" aria-hidden="true" />
                <span>Copy Markdown</span>
              {/if}
            </button>
          {/if}
        </div>
      </div>
    {/if}

    <div class="gp-md-surface-body">
      {#if viewMode === "raw" && controlsVisible}
        <pre class="gp-md-surface-raw">{text}</pre>
      {:else if isStreaming}
        <MarkdownContent html={streamPreviewHtml} class="gp-markdown-compact select-text" />
      {:else}
        <MarkdownBody source={text} fallbackHtml={handoffHtml} class="select-text" />
      {/if}
    </div>
  </div>
{/if}
