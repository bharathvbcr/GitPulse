<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The question before Claude is used to check a finished task, with the two
   * answers. It records the answer itself and then says which one it was.
   */
  import { explainError } from "../workbench/client";
  import { AUTO_VERIFY_QUESTION, saveAutoVerify } from "../workbench/autoVerify";

  let { onanswered, focus = false }: { onanswered: (allowed: boolean) => void; focus?: boolean } = $props();
  const titleId = $props.id();
  let group: HTMLElement | undefined = $state();
  // Asked in answer to a press, so the press lands on it.
  $effect(() => {
    if (focus) group?.focus();
  });
  let busy = $state(false);
  let error = $state("");

  async function answer(allowed: boolean) {
    if (busy) return;
    busy = true; error = "";
    try { await saveAutoVerify(allowed); }
    catch (cause) { error = `Couldn't save your answer. ${explainError(cause)}`; busy = false; return; }
    busy = false;
    onanswered(allowed);
  }
</script>

<div class="gp-notice ask" data-tone="unknown" data-testid="auto-verify-consent" data-waylode-protected="true" role="group" aria-labelledby={titleId} tabindex="-1" bind:this={group}>
  <div class="font-medium" id={titleId}>{AUTO_VERIFY_QUESTION.title}</div>
  <p class="text-textMuted text-micro leading-relaxed">{AUTO_VERIFY_QUESTION.body}</p>
  <div class="actions">
    <button type="button" class="gp-btn" data-size="sm" data-testid="auto-verify-allow" disabled={busy} onclick={() => void answer(true)}>{AUTO_VERIFY_QUESTION.allow}</button>
    <button type="button" class="gp-btn" data-size="sm" data-testid="auto-verify-keep-off" disabled={busy} onclick={() => void answer(false)}>{AUTO_VERIFY_QUESTION.keepOff}</button>
  </div>
  <p class="text-textMuted text-micro">{AUTO_VERIFY_QUESTION.note}</p>
  {#if error}<p class="text-micro" role="alert">{error}</p>{/if}
</div>

<style>
  .ask{display:flex;flex-direction:column;align-items:flex-start;gap:.375rem;flex-basis:100%;margin:0}
  .actions{display:flex;flex-wrap:wrap;gap:.5rem}
</style>
