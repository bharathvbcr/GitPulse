<!--
  SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
  SPDX-License-Identifier: MIT OR Apache-2.0
-->
<script lang="ts">
  import {
    canRestack,
    restackStatusLabel,
    restackStatusTone,
    withUnseenShown,
    type PostLandRestackStep,
  } from "../workbench/postLandRestack";
  import SettledFiles from "./SettledFiles.svelte";

  interface Props {
    steps: PostLandRestackStep[];
    /** The branch being restacked; every button waits for it. */
    busy?: string | null;
    /** Why nothing can be restacked by hand here, said once by the panel. */
    unavailable?: string | null;
    onrestack?: (step: PostLandRestackStep) => void;
  }

  let { steps, busy = null, unavailable = null, onrestack }: Props = $props();

  const TONE = { ok: "text-ok", muted: "text-textMuted", warn: "text-warn", danger: "text-danger" };
</script>

{#each steps as step (step.branch)}
  <div class="flex flex-wrap items-center justify-between gap-1 text-micro" data-testid="restack-step">
    <span class="font-mono truncate">{withUnseenShown(`${step.branch} → ${step.onto}`)}</span>
    <span class="flex items-center gap-1.5 shrink-0">
      {#if step.new_tip && step.new_tip !== step.old_tip}
        <span class="font-mono text-textMuted" title={`${step.old_tip} → ${step.new_tip}`}>
          {step.old_tip.slice(0, 8)} → {step.new_tip.slice(0, 8)}
        </span>
      {/if}
      <span class={TONE[restackStatusTone(step.status)]}>{restackStatusLabel(step.status)}</span>
      {#if onrestack && canRestack(step, steps)}
        <button
          type="button"
          class="gp-btn px-1.5! text-micro"
          data-size="sm"
          data-variant="ghost"
          disabled={busy !== null || unavailable !== null}
          title={unavailable ?? undefined}
          aria-label={withUnseenShown(`Restack ${step.branch} onto ${step.onto}`)}
          data-testid="restack-step-btn"
          onclick={() => onrestack(step)}
        >
          {busy === step.branch ? "Restacking…" : "Restack"}
        </button>
      {/if}
    </span>
  </div>
  {#if step.note}
    <div class="text-micro text-textMuted">{withUnseenShown(step.note)}</div>
  {/if}
  <SettledFiles files={step.settled} />
{/each}
