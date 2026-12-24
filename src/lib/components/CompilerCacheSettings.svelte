<script lang="ts">
  /**
   * The compiler cache (`compiler_cache_off` in `tools.json`): on by default for
   * agent terminals. It is never emptied by itself; this is where a person does.
   */
  import { explainError } from "../workbench/client";
  import { loadOnce } from "../settings/loadOnce";
  import { askConfirm } from "../stores/modalStore";
  import Toggle from "./Toggle.svelte";
  import {
    clearCompilerCache,
    clearQuestion,
    getCompilerCacheStatus,
    setCompilerCacheEnabled,
    sizeLine,
    type CompilerCacheStatus,
  } from "../buildCache/client";

  let { active = true }: { active?: boolean } = $props();

  let status = $state<CompilerCacheStatus | null>(null);
  let busy = $state(false);
  let error = $state("");

  async function run(action: () => Promise<CompilerCacheStatus>) {
    busy = true;
    error = "";
    try {
      status = await action();
    } catch (cause) {
      error = explainError(cause);
    } finally {
      busy = false;
    }
  }

  async function clear() {
    if (busy || !status) return;
    const ok = await askConfirm({
      title: "Clear the compiler cache?",
      message: clearQuestion(status),
      confirmLabel: "Clear cache",
    });
    if (ok) await run(clearCompilerCache);
  }

  const loader = loadOnce(() => run(getCompilerCacheStatus));
  $effect(() => {
    if (active) loader.request();
  });
</script>

<div class="space-y-1.5 text-meta" data-testid="compiler-cache-settings">
  <Toggle
    label="Compiler cache for agent terminals"
    checked={status?.enabled ?? false}
    disabled={busy || !status}
    onchange={(next) => void run(() => setCompilerCacheEnabled(next))}
  />
  <p class="text-textMuted text-micro leading-snug">
    Rust builds in agent terminals reuse compiled dependencies across worktrees. Your other programs,
    shell profile and cargo settings are not changed, and a compiler wrapper from your environment or from
    cargo's configuration for the folder you build in wins, such as sccache. Nothing in the cache is deleted unless you clear it.
  </p>
  <p class="text-textMuted text-micro leading-snug">
    If Waylode is moved or removed while a terminal is open, Rust builds there fail on the
    missing wrapper, and may for a moment during an update. Open a new terminal, or unset
    RUSTC_WRAPPER in that one.
  </p>
  {#if status}
    <p class="text-textMuted text-micro leading-snug" data-testid="compiler-cache-size">
      {sizeLine(status)} <span class="break-all">{status.path}</span>
    </p>
    {#if status.full}
      <p class="text-warn text-micro" role="status" data-testid="compiler-cache-full">
        The cache is full, so nothing new is stored. Clear it to start again.
      </p>
    {/if}
    <button type="button" class="gp-btn text-meta px-2 py-0.5" disabled={busy || status.bytes === 0} onclick={() => void clear()}>
      Clear cache…
    </button>
  {/if}
  {#if error}
    <p class="text-warn text-micro" role="alert" data-testid="compiler-cache-error">{error}</p>
    <button type="button" class="gp-btn text-meta px-2 py-0.5" disabled={busy} onclick={() => loader.retry()}>
      Try again
    </button>
  {/if}
</div>
