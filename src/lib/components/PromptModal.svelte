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
  const formId = `prompt-form-${uid}`;
  let inputEl: HTMLInputElement | undefined = $state();
  let confirmEl: HTMLButtonElement | undefined = $state();
  let value = $state("");

  let pending = $derived($promptState);
  let options = $derived(pending?.options ?? null);
  let isConfirm = $derived(options?.mode === "confirm");
  let isSelect = $derived(options?.mode === "select");
  let selectedChoice = $derived(
    options?.mode === "select"
      ? options.options.find((opt) => opt.value === value) ?? null
      : null,
  );
  let isDestructive = $derived(
    (options?.mode === "confirm" && options.destructive) ||
      (options?.mode === "select" && (options.destructive || selectedChoice?.destructive)),
  );
  // A refusal from `validate` replaces the opening error; typing clears both.
  let typed = $state(false);
  let problem = $derived(
    typed ? null : $promptError ?? (options?.mode === "text" ? options.error ?? null : null),
  );

  $effect(() => {
    const current = pending;
    if (!current) return;
    value =
      current.options.mode === "text"
        ? current.options.initialValue ?? ""
        : current.options.mode === "select"
          ? current.options.initialValue
          : "";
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

<Dialog
  open={Boolean(pending && options)}
  size="md"
  layer={LAYERS.PROMPT}
  title={options?.title ?? ""}
  onclose={cancelPrompt}
  initialFocus={() => (isConfirm || isSelect ? confirmEl ?? null : inputEl ?? null)}
>
  {#if options}
    <form id={formId} class="space-y-3" onsubmit={submit}>
      {#if options.message}
        <p class="text-textMuted leading-relaxed whitespace-pre-wrap wrap-break-word">{options.message}</p>
      {/if}

      {#if isSelect && options.mode === "select"}
        <div role="radiogroup" aria-label={options.title} class="space-y-1.5">
          {#each options.options as choice (choice.value)}
            {@const checked = value === choice.value}
            <label
              class="flex cursor-pointer items-start gap-2.5 rounded-xl border p-2.5 transition-colors {checked
                ? choice.destructive
                  ? 'border-danger bg-danger/10'
                  : 'border-accent bg-accent/10'
                : 'border-edge bg-background hover:bg-surfaceHover/60'}"
            >
              <input
                type="radio"
                name="prompt-select-choice"
                value={choice.value}
                checked={checked}
                onchange={() => (value = choice.value)}
                class="mt-0.5 shrink-0 accent-accent"
              />
              <span class="min-w-0 flex-1">
                <span class="block font-semibold {choice.destructive ? 'text-danger' : 'text-textPrimary'}">
                  {choice.label}
                </span>
                {#if choice.description}
                  <span class="block text-micro text-textMuted leading-snug mt-0.5">
                    {choice.description}
                  </span>
                {/if}
              </span>
            </label>
          {/each}
        </div>
      {:else if !isConfirm}
        <input
          bind:this={inputEl}
          bind:value
          type="text"
          placeholder={options.mode === "text" ? options.placeholder ?? "" : ""}
          aria-label={options.title}
          class="gp-field w-full"
          aria-invalid={problem ? "true" : undefined}
          oninput={() => {
            typed = true;
            promptError.set(null);
          }}
        />
        {#if problem}
          <div role="alert" class="gp-notice leading-relaxed wrap-break-word" data-tone="danger">{problem}</div>
        {/if}
      {/if}
    </form>
  {/if}

  {#snippet footer()}
    {#if options}
      <button type="button" onclick={cancelPrompt} class="gp-btn">
        {options.cancelLabel ?? "Cancel"}
      </button>
      {#if options.mode === "confirm" && options.alternateLabel}
        <button type="button" onclick={() => completePrompt(ALTERNATE_ANSWER)} class="gp-btn" data-variant="danger">
          {options.alternateLabel}
        </button>
      {/if}
      <button
        bind:this={confirmEl}
        type="submit"
        form={formId}
        class="gp-btn"
        data-variant={isDestructive ? "danger" : "primary"}
      >
        {options.confirmLabel ?? "OK"}
      </button>
    {/if}
  {/snippet}
</Dialog>
