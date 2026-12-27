<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * A thread that failed at its usage limit: when that resets, and whether the
   * thread goes on by itself then. It does only once the person asked, here or
   * in Settings.
   */
  import Hourglass from "@lucide/svelte/icons/hourglass";
  import type { MaviResume } from "../../mavi/types";
  import { formatError } from "../../ui/formatError";
  import { createAdaptiveTimer } from "../../runtime/adaptiveTimer";

  let {
    resetsAt,
    resume = null,
    onLater,
    onNow,
    onCancel,
  }: {
    resetsAt: number;
    resume?: MaviResume | null;
    onLater: () => Promise<void>;
    onNow: () => Promise<void>;
    onCancel: () => Promise<void>;
  } = $props();

  let busy = $state(false);
  let error = $state("");
  let now = $state(Date.now());

  $effect(() =>
    createAdaptiveTimer(() => {
      now = Date.now();
    }, 10_000),
  );

  const at = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

  async function run(action: () => Promise<void>) {
    busy = true;
    error = "";
    try {
      await action();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

{#if resume || resetsAt > now}
  <div class="mavi-lane w-full pt-2">
    <div class="gp-notice" data-tone="warn" role="status" data-testid="mavi-usage-limit">
      <Hourglass size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" aria-hidden="true" />
      <div class="min-w-0 flex-1 break-words">
        {#if resume}
          Continues at {at(resume.at_ms)} (try {resume.attempt} of {resume.max}).
        {:else}
          The usage limit resets at {at(resetsAt)}.
        {/if}
        {#if error}<span role="alert">{error}</span>{/if}
      </div>
      {#if resume}
        <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={busy} onclick={() => void run(onNow)}>Continue now</button>
        <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={busy} onclick={() => void run(onCancel)}>Cancel</button>
      {:else}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={busy}
          title="Sends 'Continue from where you left off.' once the limit has reset, in this thread's permission mode. Needs Waylode open."
          onclick={() => void run(onLater)}>Continue then</button
        >
      {/if}
    </div>
  </div>
{/if}
