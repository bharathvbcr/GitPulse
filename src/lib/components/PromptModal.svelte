<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { tick } from "svelte";
  import { fade, scale } from "svelte/transition";
  import { backdropFade, backdropFadeOut, cardScale } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import {
    ALTERNATE_ANSWER,
    cancelPrompt,
    completePrompt,
    promptError,
    promptState,
  } from "../stores/modalStore";

  let inputEl: HTMLInputElement | HTMLTextAreaElement | undefined = $state();
  let confirmEl: HTMLButtonElement | undefined = $state();
  let value = $state("");
  let previousFocus: Element | null = null;

  let pending = $derived($promptState);
  let options = $derived(pending?.options ?? null);
  let isConfirm = $derived(options?.mode === "confirm");
  let isMultiline = $derived(options?.mode === "text" && Boolean(options.multiline));
  // A refusal from `validate` replaces the opening error; typing clears both.
  let typed = $state(false);
  let problem = $derived(
    typed ? null : $promptError ?? (options?.mode === "text" ? options.error ?? null : null),
  );

  $effect(() => {
    const current = pending;
    if (!current) {
      if (previousFocus instanceof HTMLElement) previousFocus.focus();
      previousFocus = null;
      return;
    }
    value = current.options.mode === "text" ? current.options.initialValue ?? "" : "";
    typed = false;
    // Focus lands after the DOM update; the prior holder is restored on close.
    previousFocus = document.activeElement;
    void tick().then(() => {
      if (current.options.mode === "text") {
        inputEl?.focus();
        inputEl?.select();
      } else {
        confirmEl?.focus();
      }
    });
  });

  function submit(event?: SubmitEvent) {
    event?.preventDefault();
    // A refused answer keeps the prompt open; the next edit clears its message.
    typed = false;
    completePrompt(isConfirm ? true : value);
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      cancelPrompt();
    }
  }
  function handleTextareaKeydown(event: KeyboardEvent) {
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      submit();
    }
  }
</script>

{#if pending && options}
  <div
    role="dialog"
    aria-modal="true"
    aria-label={options.title}
    tabindex="-1"
    onclick={(e) => e.target === e.currentTarget && cancelPrompt()}
    onkeydown={handleKeydown}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.PROMPT}"
  >
    <!-- autofocus:false — the $effect below focuses the input or confirm
         button by prompt mode; the trap still cycles Tab and restores focus
         on close. -->
    <div
      use:trapFocus={{ autofocus: false }}
      in:scale={cardScale()}
      class="w-full max-w-md gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="p-4 gp-section-edge flex items-center justify-between">
        <span class="text-sm font-semibold text-textPrimary">{options.title}</span>
      </div>

      <form class="p-4 space-y-3" onsubmit={submit}>
        {#if options.message}
          <p class="max-h-80 overflow-y-auto text-textMuted leading-relaxed whitespace-pre-wrap wrap-break-word">{options.message}</p>
        {/if}

        {#if !isConfirm}
          {#if isMultiline}
            <textarea
              bind:this={inputEl}
              bind:value
              rows={options.mode === "text" ? options.rows ?? 5 : 5}
              aria-label={options.title}
              placeholder={options.mode === "text" ? options.placeholder ?? "" : ""}
              class="gp-field-multi w-full resize-y"
              aria-invalid={problem ? "true" : undefined}
              onkeydown={handleTextareaKeydown}
              oninput={() => {
                typed = true;
                promptError.set(null);
              }}
            ></textarea>
          {:else}
            <input
              bind:this={inputEl}
              bind:value
              type="text"
              aria-label={options.title}
              placeholder={options.mode === "text" ? options.placeholder ?? "" : ""}
              class="gp-field w-full"
              aria-invalid={problem ? "true" : undefined}
              oninput={() => {
                typed = true;
                promptError.set(null);
              }}
            />
          {/if}
          {#if problem}
            <p role="alert" class="text-danger leading-relaxed wrap-break-word">{problem}</p>
          {/if}
        {/if}

        <div class="flex justify-end gap-2 pt-1">
          <button type="button" onclick={cancelPrompt} class="gp-btn">
            {options.cancelLabel ?? "Cancel"}
          </button>
          {#if options.mode === "confirm" && options.alternateLabel}
            <button type="button" onclick={() => completePrompt(ALTERNATE_ANSWER)} class="gp-btn-danger">
              {options.alternateLabel}
            </button>
          {/if}
          <button
            bind:this={confirmEl}
            type="submit"
            class={isConfirm && options.mode === "confirm" && options.destructive ? "gp-btn-danger" : "gp-btn-primary"}
          >
            {options.confirmLabel ?? "OK"}
          </button>
        </div>
      </form>
    </div>
  </div>
{/if}
