<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { Check, Cloud, Search, Unlink, X } from "@lucide/svelte";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import {
    remoteUpstreamCandidates,
    suggestedUpstream,
    type SetUpstreamRequest,
  } from "../branches/upstreamSelection";
  import { trapFocus } from "../ui/focusTrap";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { describeError } from "../ui/copy/describeFailure";
  import { fade, scale } from "svelte/transition";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";

  let { request, onClose }: { request: SetUpstreamRequest; onClose: () => void } = $props();

  const initialRemotes = untrack(() => remoteUpstreamCandidates($repoStore.branches));
  let upstreamInput = $state(
    untrack(
      () =>
        request.currentUpstream ??
        suggestedUpstream(request.branchName, initialRemotes) ??
        "",
    ),
  );
  let busy = $state(false);
  let error = $state<string | null>(null);
  let inputEl: HTMLInputElement | undefined = $state();

  const MAX_VISIBLE = 100;
  let allRemotes = $derived(remoteUpstreamCandidates($repoStore.branches));
  let matches = $derived(remoteUpstreamCandidates($repoStore.branches, upstreamInput));
  let visible = $derived(matches.slice(0, MAX_VISIBLE));
  let trimmed = $derived(upstreamInput.trim());
  let exactMatch = $derived(allRemotes.some((branch) => branch.name === trimmed));

  onMount(() => {
    inputEl?.focus();
    inputEl?.select();
  });

  function close() {
    if (!busy) onClose();
  }

  async function submit(event?: SubmitEvent) {
    event?.preventDefault();
    if (busy || !trimmed) return;
    busy = true;
    error = null;
    try {
      const outcome = await repoStore.setBranchUpstream(
        request.branchName,
        trimmed,
        request.target,
      );
      if (outcome.ok) {
        toastStore.success(`Set upstream of ${request.branchName} to ${trimmed}`);
        onClose();
      } else {
        error = outcome.error ?? "Couldn't set upstream branch.";
      }
    } catch (err) {
      error = describeError(err, "branch-set-upstream");
    } finally {
      busy = false;
    }
  }

  async function unsetCurrent() {
    if (busy || !request.currentUpstream) return;
    busy = true;
    error = null;
    try {
      const outcome = await repoStore.unsetBranchUpstream(
        request.branchName,
        request.target,
      );
      if (outcome.ok) {
        toastStore.success(`Unset upstream of ${request.branchName}`);
        onClose();
      } else {
        error = outcome.error ?? "Couldn't unset upstream branch.";
      }
    } catch (err) {
      error = describeError(err, "branch-unset-upstream");
    } finally {
      busy = false;
    }
  }
</script>

<div
  use:portal={"body"}
  role="dialog"
  aria-modal="true"
  aria-labelledby="set-upstream-title"
  aria-describedby="set-upstream-description"
  aria-busy={busy}
  tabindex="-1"
  in:fade|global={backdropFade()}
  out:fade|global={backdropFadeOut()}
  class="gp-scrim bg-black/40 flex items-center justify-center p-4 gp-gpu"
  style="z-index: {LAYERS.MODAL}"
  onclick={(event) => event.target === event.currentTarget && close()}
  onkeydown={(event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      close();
    }
  }}
>
  <div
    use:trapFocus={{ autofocus: false }}
    in:scale|global={cardScale()}
    out:scale|global={cardScaleOut()}
    class="gp-card gp-gpu w-full max-w-md max-h-[85vh] rounded-2xl shadow-float flex flex-col overflow-hidden text-textPrimary text-xs"
  >
    <div class="p-5 pb-3 flex items-start justify-between gap-3">
      <div class="min-w-0">
        <h2 id="set-upstream-title" class="flex items-center gap-2 text-base font-semibold">
          <Cloud size={18} class="text-accent shrink-0" /> Set upstream
        </h2>
        <p id="set-upstream-description" class="mt-1.5 text-textMuted break-all">
          Choose a remote-tracking branch for <span class="font-mono text-textPrimary">{request.branchName}</span>, or type a remote ref.
        </p>
        {#if request.currentUpstream}
          <p class="mt-1 text-micro text-textMuted font-mono break-all">
            Current: {request.currentUpstream}
            {#if request.isGone}
              <span class="gp-chip ml-1" data-tone="danger" data-size="inline">gone</span>
            {/if}
          </p>
        {/if}
      </div>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        data-size="md"
        aria-label="Close set upstream dialog"
        disabled={busy}
        onclick={close}
      >
        <X size={16} />
      </button>
    </div>

    <form class="flex flex-col min-h-0 flex-1" onsubmit={submit}>
      <div class="px-5 pb-3">
        <label for="set-upstream-input" class="gp-label mb-1 block">Upstream ref</label>
        <div class="flex items-center gap-2 gp-field">
          <Search size={14} class="text-textMuted shrink-0" />
          <input
            id="set-upstream-input"
            bind:this={inputEl}
            bind:value={upstreamInput}
            type="text"
            disabled={busy}
            placeholder="origin/main"
            class="min-w-0 w-full bg-transparent outline-hidden font-mono"
            oninput={() => {
              error = null;
            }}
          />
          {#if upstreamInput}
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              aria-label="Clear upstream input"
              disabled={busy}
              onclick={() => {
                upstreamInput = "";
                error = null;
                inputEl?.focus();
              }}
            >
              <X size={13} />
            </button>
          {/if}
        </div>
        {#if trimmed && !exactMatch}
          <p class="mt-1.5 text-micro text-textMuted">
            Custom ref <span class="font-mono text-textPrimary">{trimmed}</span> — fetch first if it does not exist locally yet.
          </p>
        {/if}
      </div>

      <div class="px-5 pb-3 min-h-0 flex-1 overflow-y-auto">
        <p class="gp-label mb-1.5">Remote branches ({allRemotes.length})</p>
        {#if visible.length === 0}
          <p class="py-4 text-center text-textMuted">
            {allRemotes.length === 0
              ? "No remote-tracking branches found. Fetch a remote or enter a ref above."
              : `No remote branches match "${upstreamInput.trim()}".`}
          </p>
        {:else}
          <div class="flex flex-col gap-1" role="listbox" aria-label="Remote branches">
            {#each visible as branch (branch.name)}
              {@const selected = branch.name === trimmed}
              <button
                type="button"
                role="option"
                aria-selected={selected}
                disabled={busy}
                class="flex items-center justify-between gap-2 w-full rounded-lg px-2.5 py-1.5 text-left transition-colors {selected
                  ? 'bg-accent/15 text-accent'
                  : 'hover:bg-surfaceHover text-textPrimary'}"
                onclick={() => {
                  upstreamInput = branch.name;
                  error = null;
                }}
                ondblclick={() => {
                  upstreamInput = branch.name;
                  void submit();
                }}
              >
                <span class="font-mono truncate">{branch.name}</span>
                {#if selected}
                  <Check size={13} class="shrink-0 text-accent" />
                {/if}
              </button>
            {/each}
          </div>
        {/if}
      </div>

      {#if error}
        <div class="px-5 pb-3">
          <p role="alert" class="rounded-lg bg-danger/10 text-danger px-3 py-2 leading-relaxed wrap-break-word">
            {error}
          </p>
        </div>
      {/if}

      <div class="px-5 py-3.5 gp-section-edge flex items-center justify-between gap-2">
        <div>
          {#if request.currentUpstream}
            <button
              type="button"
              class="gp-btn-danger"
              disabled={busy}
              onclick={() => void unsetCurrent()}
            >
              <Unlink size={13} /> Unset upstream
            </button>
          {/if}
        </div>
        <div class="flex items-center gap-2">
          <button type="button" class="gp-btn" disabled={busy} onclick={close}>Cancel</button>
          <button
            type="submit"
            class="gp-btn"
            data-variant="primary"
            disabled={busy || !trimmed}
          >
            Set upstream
          </button>
        </div>
      </div>
    </form>
  </div>
</div>
