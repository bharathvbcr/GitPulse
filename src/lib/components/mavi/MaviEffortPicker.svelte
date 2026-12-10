<script lang="ts">
  /**
   * Compact inline reasoning-effort pill and anchored popover for the active
   * Mavi composer toolbar. Mirrors `MaviModePicker.svelte` primitives.
   */
  import { Check, ChevronDown, Gauge, LoaderCircle } from "@lucide/svelte";
  import { EFFORT_LEVELS, type EffortLevel } from "../../terminal/agentDefaults";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";

  const EFFORT_META: Record<EffortLevel, { label: string; hint: string }> = {
    low: { label: "Low", hint: "Fastest responses with minimal reasoning." },
    medium: { label: "Medium", hint: "Balanced speed and reasoning depth." },
    high: { label: "High", hint: "Deeper reasoning for complex changes." },
    xhigh: { label: "Extra high", hint: "Extended reasoning for hard problems." },
    max: { label: "Max", hint: "Maximum reasoning budget per turn." },
  };

  let {
    effort = null,
    disabled = false,
    busy = false,
    place = "above",
    disabledReason,
    testId,
    onSelect,
  }: {
    effort?: EffortLevel | null;
    disabled?: boolean;
    busy?: boolean;
    place?: "above" | "below";
    disabledReason?: string;
    testId?: string;
    onSelect: (effort: EffortLevel) => void | Promise<void>;
  } = $props();

  const uid = $props.id();

  let open = $state(false);
  let triggerEl: HTMLButtonElement | undefined = $state();
  let submitting = $state(false);

  let isBusy = $derived(busy || submitting);
  let activeLabel = $derived(effort ? EFFORT_META[effort].label : "Effort");

  let popoverOptions: PopoverOptions = $derived({
    anchor: { kind: "element", element: triggerEl, gap: 6, place, align: "start" },
    inset: 8,
    dismiss: {
      inside: `[data-mavi-effort-pop="${uid}"]`,
      escape: "capture",
      resize: true,
    },
    onDismiss: (reason) => {
      if (isBusy) return;
      open = false;
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });

  $effect(() => {
    if (disabled && open) open = false;
  });

  function toggle() {
    if (disabled || isBusy) return;
    open = !open;
  }

  async function pick(next: EffortLevel) {
    if (disabled || isBusy) return;
    if (next === effort) {
      open = false;
      restoreFocusTo(triggerEl);
      return;
    }
    open = false;
    restoreFocusTo(triggerEl);
    submitting = true;
    try {
      await onSelect(next);
    } catch {
      /* caller displays the error banner */
    } finally {
      submitting = false;
    }
  }
</script>

<div class="relative shrink-0" data-mavi-effort-pop={uid}>
  <button
    type="button"
    bind:this={triggerEl}
    class="gp-chip px-2.5 py-1 text-xs gap-1.5"
    class:cursor-pointer={!disabled && !isBusy}
    data-tone="neutral"
    disabled={disabled || isBusy}
    aria-expanded={open}
    aria-haspopup="dialog"
    title={disabledReason || (effort ? `Reasoning effort: ${EFFORT_META[effort].label}` : "Reasoning effort: CLI default")}
    data-testid={testId}
    onclick={toggle}
  >
    {#if isBusy}
      <LoaderCircle size={12} class="animate-spin text-textMuted shrink-0" aria-hidden="true" />
    {:else}
      <Gauge size={12} class="text-textMuted shrink-0" aria-hidden="true" />
    {/if}
    <span class={effort ? "text-textPrimary" : "text-textMuted"}>{activeLabel}</span>
    <ChevronDown size={11} class="text-textMuted shrink-0" aria-hidden="true" />
  </button>

  {#if open}
    <div
      use:portal={"body"}
      use:popover={popoverOptions}
      in:popupEnter
      out:popoverExit
      data-mavi-effort-pop={uid}
      class="fixed gp-menu w-64"
      style:z-index={LAYERS.MENU}
      role="dialog"
      aria-label="Reasoning effort"
    >
      <div class="p-1.5 flex flex-col gap-0.5">
        <div class="px-2 py-1">
          <span class="gp-label">Reasoning effort</span>
        </div>
        {#each EFFORT_LEVELS as level (level)}
          {@const meta = EFFORT_META[level]}
          <button
            type="button"
            class="gp-menu-item items-start py-1.5"
            class:bg-surfaceHover={effort === level}
            data-effort={level}
            onclick={() => void pick(level)}
          >
            <span class="min-w-0 flex-1 flex flex-col gap-0.5">
              <span class="text-xs font-medium text-textPrimary">{meta.label}</span>
              <span class="text-micro text-textMuted leading-snug">{meta.hint}</span>
            </span>
            {#if effort === level}
              <Check size={12} class="mt-0.5 text-accent shrink-0" aria-hidden="true" />
            {/if}
          </button>
        {/each}
      </div>
    </div>
  {/if}
</div>
