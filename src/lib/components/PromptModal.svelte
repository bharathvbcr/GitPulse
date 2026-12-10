<script lang="ts">
  import { tick } from "svelte";
  import Dialog from "./Dialog.svelte";
  import { LAYERS } from "../ui/layers";
  import {
    ALTERNATE_ANSWER,
    cancelPrompt,
    completePrompt,
    promptError,
    promptState,
  } from "../stores/modalStore";

  const uid = $props.id();
  const formId = `prompt-modal-form-${uid}`;
  let inputEl: HTMLInputElement | undefined = $state();
  let confirmEl: HTMLButtonElement | undefined = $state();
  let value = $state("");

  let pending = $derived($promptState);
  let options = $derived(pending?.options ?? null);
  let isConfirm = $derived(options?.mode === "confirm");
  // A refusal from `validate` replaces the opening error; typing clears both.
  let typed = $state(false);
  let problem = $derived(
    typed ? null : $promptError ?? (options?.mode === "text" ? options.error ?? null : null),
  );

  $effect(() => {
    const current = pending;
    if (!current) return;
    value = current.options.mode === "text" ? current.options.initialValue ?? "" : "";
    typed = false;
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
</script>

{#if pending && options}
  <Dialog
    open={true}
    layer={LAYERS.PROMPT}
    size="md"
    title={options.title}
    onclose={cancelPrompt}
    initialFocus={() => (isConfirm ? (confirmEl ?? null) : (inputEl ?? null))}
  >
    <form id={formId} class="space-y-3" onsubmit={submit}>
      {#if options.message}
        <p class="text-textMuted leading-relaxed whitespace-pre-wrap wrap-break-word">{options.message}</p>
      {/if}

      {#if !isConfirm}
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
    </form>

    {#snippet footer()}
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
        form={formId}
        type="submit"
        class={isConfirm && options.mode === "confirm" && options.destructive ? "gp-btn-danger" : "gp-btn-primary"}
      >
        {options.confirmLabel ?? "OK"}
      </button>
    {/snippet}
  </Dialog>
{/if}
