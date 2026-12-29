<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Renders one GitHub fenced `suggestion` block as a unified diff preview
   * (removed original lines vs added suggested lines) with an optional local
   * Apply suggestion action that verifies line context before writing. A
   * character nobody can see is written out, and a suggestion that would add
   * one can't be applied.
   */
  import Check from "@lucide/svelte/icons/check";
  import FileCheck2 from "@lucide/svelte/icons/file-check-2";
  import {
    buildSuggestionDiffLines,
    suggestionRefusal,
    type ApplyLocalSuggestionOutcome,
  } from "../../github/suggestions";
  import { withUnseenWrittenOut } from "../../text/unseenCharacters";

  interface Props {
    originalLines: readonly string[] | null;
    replacementLines: readonly string[];
    lineLabel?: string;
    canApply?: boolean;
    disabled?: boolean;
    onApply?: () => Promise<ApplyLocalSuggestionOutcome>;
  }

  let {
    originalLines,
    replacementLines,
    lineLabel = "",
    canApply = false,
    disabled = false,
    onApply,
  }: Props = $props();

  const diffLines = $derived(buildSuggestionDiffLines(originalLines, replacementLines));
  const refusal = $derived(onApply && canApply ? suggestionRefusal(replacementLines) : null);

  let applying = $state(false);
  let applied = $state(false);
  let applyError = $state<string | null>(null);

  async function handleApply() {
    if (!onApply || applying || disabled || !canApply || refusal) return;
    applying = true;
    applyError = null;
    try {
      const result = await onApply();
      if (result.ok) {
        applied = true;
      } else {
        applyError = result.message;
      }
    } finally {
      applying = false;
    }
  }
</script>

<div
  class="overflow-hidden rounded-md border border-border bg-background font-sans text-micro"
  data-testid="review-suggestion-block"
>
  <div class="flex flex-wrap items-center justify-between gap-2 bg-surface/60 px-2.5 py-1 text-textMuted">
    <span class="font-medium text-textPrimary">
      Suggested change{#if lineLabel} <span class="font-mono text-textMuted">({lineLabel})</span>{/if}
    </span>
    {#if applied}
      <span class="gp-chip" data-tone="ok" data-testid="suggestion-applied-chip">
        <Check size={10} />
        <span>Applied locally</span>
      </span>
    {:else if onApply && canApply && !refusal}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={applying || disabled}
        data-testid="apply-suggestion-btn"
        onclick={() => void handleApply()}
      >
        <FileCheck2 size={11} />
        <span>{applying ? "Applying…" : "Apply suggestion"}</span>
      </button>
    {/if}
  </div>

  <pre class="overflow-x-auto py-1 font-mono text-micro leading-[18px] text-textPrimary" aria-label="Suggested code change">{#if diffLines.length === 0}<span class="block px-2.5 text-textMuted italic">(Deletes targeted lines)</span>{:else}{#each diffLines as line, index (index)}<span
        class="block px-2.5 {line.kind === 'add' ? 'bg-ok/10' : 'bg-danger/10'}"
        data-suggestion-line={line.kind}
      >{#each withUnseenWrittenOut(`${line.kind === "add" ? "+" : "-"} ${line.text}`) as part, at (at)}{#if part.unseen}<span class="rounded-sm bg-warn/20 text-warn" data-unseen-character>{part.text}</span>{:else}{part.text}{/if}{/each}</span>{/each}{/if}</pre>

  {#if refusal}
    <div class="gp-notice mx-2 mb-2" data-tone="warn" role="note" data-testid="suggestion-refused">{refusal}</div>
  {/if}
  {#if applyError}
    <div class="gp-notice mx-2 mb-2" data-tone="danger" role="alert" data-testid="suggestion-apply-error">
      {applyError}
    </div>
  {/if}
</div>
