<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The setup wizard's list of ordinary programs Waylode can use. Closed until
   * the person opens it, and nothing is looked for before that. Install is
   * offered only where the backend may run the command, and the backend asks
   * in a system dialog first.
   */
  import Clipboard from "@lucide/svelte/icons/clipboard";
  import Download from "@lucide/svelte/icons/download";
  import { copyText } from "../../desktop/clipboard";
  import { missingFirst, runtimeDepState } from "../../tools/onboardingPreflight";
  import {
    cancelRuntimeInstall,
    loadRuntimeDeps,
    onboardingStore,
    runRuntimeInstall,
  } from "../../tools/onboardingStore";

  const { runtimeDeps, runtimeDepsLoading, runtimeDepsError, runtimeInstall, installing, stackInstall } =
    onboardingStore;

  let copied = $state<string | null>(null);

  async function copy(key: string, text: string) {
    copied = (await copyText(text)) ? key : null;
  }
</script>

<details
  class="rounded-xl border border-edge bg-background/50 px-3.5 py-2.5"
  data-other-tools
  ontoggle={(event) => {
    if (event.currentTarget.open && !$runtimeDeps) void loadRuntimeDeps();
  }}
>
  <summary class="cursor-pointer text-meta font-medium text-textPrimary">Other tools Waylode can use</summary>
  <div class="space-y-2 pt-2 text-meta">
    <p class="text-textMuted leading-relaxed">You can continue without any of these.</p>
    {#if $runtimeDeps}
      <ul class="space-y-2">
        {#each missingFirst($runtimeDeps.dependencies) as dep (dep.id)}
          {@const mine = $runtimeInstall.dep === dep.id}
          {@const command = dep.plan.command}
          <li class="rounded-xl border border-edge px-3 py-2 space-y-1" data-runtime-dep={dep.id}>
            <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5">
              <span class="font-medium text-textPrimary">{dep.label}</span>
              <span class={dep.satisfies ? "text-ok" : "text-textMuted"}>{runtimeDepState(dep)}</span>
            </div>
            <p class="text-micro text-textMuted">{dep.purpose}</p>
            {#if dep.note}
              <p class="text-micro text-textMuted break-words">{dep.note}</p>
            {/if}
            {#if !dep.found}
              {#if command}
                <div class="flex items-center gap-2 rounded-lg bg-surfaceHover/50 px-2.5 py-1.5">
                  <code class="font-mono text-micro text-textPrimary flex-1 break-all">{command}</code>
                  <button
                    type="button"
                    class="gp-btn shrink-0 inline-flex items-center gap-1"
                    data-size="sm"
                    aria-label={`Copy the command for ${dep.label}`}
                    onclick={() => void copy(`command:${dep.id}`, command)}
                  >
                    <Clipboard size={10} />
                    {copied === `command:${dep.id}` ? "Copied" : "Copy"}
                  </button>
                  {#if dep.plan.runnable}
                    <button
                      type="button"
                      class="gp-btn shrink-0 inline-flex items-center gap-1"
                      data-size="sm"
                      aria-label={`Install ${dep.label}`}
                      disabled={$runtimeInstall.active || $installing !== null || $stackInstall.active || $runtimeDepsLoading}
                      onclick={() => void runRuntimeInstall(dep.id)}
                    >
                      <Download size={10} />
                      Install
                    </button>
                  {/if}
                </div>
              {/if}
              {#if dep.plan.manual_reason}
                <p class="text-micro text-textMuted">{dep.plan.manual_reason}</p>
              {/if}
            {/if}
            {#if mine && $runtimeInstall.active}
              <div class="flex items-center gap-2" role="status">
                <span class="font-mono text-micro text-textMuted flex-1 min-w-0 truncate">
                  {$runtimeInstall.line ?? "Waiting for your answer or the installer…"}
                </span>
                <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void cancelRuntimeInstall()}>
                  Cancel
                </button>
              </div>
            {/if}
            {#if mine && $runtimeInstall.message}
              {@const message = $runtimeInstall.message}
              <div class="flex items-start gap-2" role="status">
                <span class="text-micro flex-1 min-w-0 break-words {$runtimeInstall.failed ? 'text-warn' : 'text-textMuted'}">
                  {message}
                </span>
                {#if $runtimeInstall.failed}
                  <button
                    type="button"
                    class="gp-btn shrink-0 inline-flex items-center gap-1"
                    data-size="sm"
                    aria-label="Copy the message"
                    onclick={() => void copy(`message:${dep.id}`, message)}
                  >
                    <Clipboard size={10} />
                    {copied === `message:${dep.id}` ? "Copied" : "Copy"}
                  </button>
                {/if}
              </div>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
    {#if $runtimeDepsError}
      <p class="text-warn break-words" role="alert">Couldn't check these tools. {$runtimeDepsError}</p>
    {/if}
    {#if $runtimeDepsLoading}
      <p class="text-textMuted" role="status">Checking…</p>
    {:else if $runtimeDeps || $runtimeDepsError}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={$runtimeInstall.active}
        onclick={() => void loadRuntimeDeps()}
      >
        {$runtimeDepsError ? "Try again" : "Check again"}
      </button>
    {/if}
  </div>
</details>
