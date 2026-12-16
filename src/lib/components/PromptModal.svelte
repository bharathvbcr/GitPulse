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

  let inputEl: HTMLInputElement | undefined = $state();
  let selectEl: HTMLSelectElement | undefined = $state();
  let confirmEl: HTMLButtonElement | undefined = $state();
  let value = $state("");
  let tagMessage = $state("");
  let previousFocus: Element | null = null;

  let pending = $derived($promptState);
  let options = $derived(pending?.options ?? null);
  let isConfirm = $derived(options?.mode === "confirm");
  let isTag = $derived(options?.mode === "tag");
  let isSelect = $derived(options?.mode === "select");
  // A refusal from `validate` replaces the opening error; typing clears both.
  let typed = $state(false);
  let problem = $derived(
    typed
      ? null
      : $promptError ??
        (options?.mode === "text" || options?.mode === "tag" ? options.error ?? null : null),
  );

  $effect(() => {
    const current = pending;
    if (!current) {
      if (previousFocus instanceof HTMLElement) previousFocus.focus();
      previousFocus = null;
      return;
    }
    if (current.options.mode === "text") {
      value = current.options.initialValue ?? "";
      tagMessage = "";
    } else if (current.options.mode === "tag") {
      value = current.options.initialName ?? "";
      tagMessage = current.options.initialMessage ?? "";
    } else if (current.options.mode === "select") {
      const first = current.options.options[0]?.value ?? "";
      value = current.options.initialValue ?? first;
      tagMessage = "";
    } else {
      value = "";
      tagMessage = "";
    }
    typed = false;
    // Focus lands after the DOM update; the prior holder is restored on close.
    previousFocus = document.activeElement;
    void tick().then(() => {
      if (current.options.mode === "text" || current.options.mode === "tag") {
        inputEl?.focus();
        inputEl?.select();
      } else if (current.options.mode === "select") {
        selectEl?.focus();
      } else {
        confirmEl?.focus();
      }
    });
  });

  function submit(event?: SubmitEvent) {
    event?.preventDefault();
    // A refused answer keeps the prompt open; the next edit clears its message.
    typed = false;
    if (isConfirm) {
      completePrompt(true);
    } else if (isTag) {
      const trimmedMessage = tagMessage.trim();
      completePrompt({
        name: value,
        ...(trimmedMessage ? { message: trimmedMessage } : {}),
      });
    } else {
      completePrompt(value);
    }
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      cancelPrompt();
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
          <p class="text-textMuted leading-relaxed whitespace-pre-wrap wrap-break-word">{options.message}</p>
        {/if}

        {#if isTag && options.mode === "tag"}
          <div class="space-y-2">
            <label class="block space-y-1">
              <span class="text-micro font-medium text-textSecondary">Tag name</span>
              <input
                bind:this={inputEl}
                bind:value
                type="text"
                placeholder={options.namePlaceholder ?? "v1.0.0"}
                class="gp-field w-full"
                aria-invalid={problem ? "true" : undefined}
                oninput={() => {
                  typed = true;
                  promptError.set(null);
                }}
              />
            </label>
            <label class="block space-y-1">
              <span class="text-micro font-medium text-textSecondary">Annotation message (optional)</span>
              <textarea
                bind:value={tagMessage}
                rows="3"
                placeholder={options.messagePlaceholder ?? "Leave blank for a lightweight tag"}
                class="gp-field-multi w-full resize-none"
                oninput={() => {
                  typed = true;
                  promptError.set(null);
                }}
              ></textarea>
            </label>
          </div>
          {#if problem}
            <p role="alert" class="text-danger leading-relaxed wrap-break-word">{problem}</p>
          {/if}
        {:else if isSelect && options.mode === "select"}
          <select
            bind:this={selectEl}
            bind:value
            class="gp-select w-full"
            aria-label={options.title}
          >
            {#each options.options as opt (opt.value)}
              <option value={opt.value}>{opt.detail ? `${opt.label} (${opt.detail})` : opt.label}</option>
            {/each}
          </select>
        {:else if !isConfirm}
          <input
            bind:this={inputEl}
            bind:value
            type="text"
            placeholder={options.mode === "text" ? options.placeholder ?? "" : ""}
            class="gp-field w-full"
            aria-invalid={problem ? "true" : undefined}
            oninput={() => {
              typed = true;
              promptError.set(null);
            }}
          />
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
            class={(isConfirm && options.mode === "confirm" && options.destructive) || (isSelect && options.mode === "select" && options.destructive) ? "gp-btn-danger" : "gp-btn-primary"}
          >
            {options.confirmLabel ?? "OK"}
          </button>
        </div>
      </form>
    </div>
  </div>
{/if}
