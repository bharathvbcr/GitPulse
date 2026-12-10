<script lang="ts">
  /**
   * Compact inline Claude model pill and anchored popover for the active
   * Mavi composer toolbar. Mirrors `MaviModePicker.svelte` primitives.
   */
  import { Check, ChevronDown, Cpu, LoaderCircle, RefreshCw } from "@lucide/svelte";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { HANDOFF_MODEL_CHOICES } from "../../terminal/agentDefaults";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";

  const FALLBACK_MODELS = HANDOFF_MODEL_CHOICES.claude?.model ?? ["fable", "opus", "sonnet", "haiku"];

  let {
    model = null,
    disabled = false,
    busy = false,
    place = "above",
    disabledReason,
    testId,
    onSelect,
  }: {
    model?: string | null;
    disabled?: boolean;
    busy?: boolean;
    place?: "above" | "below";
    disabledReason?: string;
    testId?: string;
    onSelect: (model: string | null) => void | Promise<void>;
  } = $props();

  const uid = $props.id();

  let open = $state(false);
  let triggerEl: HTMLButtonElement | undefined = $state();
  let customModel = $state("");
  let submitting = $state(false);
  let requestedCatalog = false;

  let isBusy = $derived(busy || submitting);
  let activeModel = $derived(model?.trim() || null);
  let catalogState = $derived($agentModelCatalogs.claude);
  let catalogLoading = $derived(catalogState?.status === "loading");
  let catalogModels = $derived.by(() => {
    const raw =
      catalogState?.status === "ready"
        ? catalogState.catalog.models
        : catalogState?.previous?.models ?? [];
    const seen = new Set<string>();
    const out: { id: string; label: string }[] = [];
    for (const entry of raw) {
      const id = entry.id.trim();
      if (!id || seen.has(id)) continue;
      seen.add(id);
      out.push({ id, label: entry.label?.trim() || id });
    }
    for (const alias of FALLBACK_MODELS) {
      if (!seen.has(alias)) {
        seen.add(alias);
        out.push({ id: alias, label: alias });
      }
    }
    return out;
  });

  let popoverOptions: PopoverOptions = $derived({
    anchor: { kind: "element", element: triggerEl, gap: 6, place, align: "start" },
    inset: 8,
    revision: `${catalogModels.length}:${catalogLoading}`,
    dismiss: {
      inside: `[data-mavi-model-pop="${uid}"]`,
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
    if (open) {
      open = false;
      return;
    }
    customModel = activeModel ?? "";
    open = true;
    if (!requestedCatalog) {
      requestedCatalog = true;
      void loadAgentModels("claude").catch(() => {});
    }
  }

  async function pick(next: string | null) {
    if (disabled || isBusy) return;
    const normalized = next?.trim() || null;
    if (normalized === activeModel) {
      open = false;
      restoreFocusTo(triggerEl);
      return;
    }
    open = false;
    restoreFocusTo(triggerEl);
    submitting = true;
    try {
      await onSelect(normalized);
    } catch {
      /* caller displays the error banner */
    } finally {
      submitting = false;
    }
  }

  function submitCustom(event: Event) {
    event.preventDefault();
    void pick(customModel.trim() || null);
  }
</script>

<div class="relative shrink-0" data-mavi-model-pop={uid}>
  <button
    type="button"
    bind:this={triggerEl}
    class="gp-chip px-2.5 py-1 text-xs gap-1.5 max-w-36"
    class:cursor-pointer={!disabled && !isBusy}
    data-tone="neutral"
    disabled={disabled || isBusy}
    aria-expanded={open}
    aria-haspopup="dialog"
    title={disabledReason || (activeModel ? `Model: ${activeModel}` : "Model: Default")}
    data-testid={testId}
    onclick={toggle}
  >
    {#if isBusy}
      <LoaderCircle size={12} class="animate-spin text-textMuted shrink-0" aria-hidden="true" />
    {:else}
      <Cpu size={12} class="text-textMuted shrink-0" aria-hidden="true" />
    {/if}
    <span class="truncate font-mono text-textPrimary">{activeModel ?? "Default"}</span>
    <ChevronDown size={11} class="text-textMuted shrink-0" aria-hidden="true" />
  </button>

  {#if open}
    <div
      use:portal={"body"}
      use:popover={popoverOptions}
      in:popupEnter
      out:popoverExit
      data-mavi-model-pop={uid}
      class="fixed gp-menu w-72"
      style:z-index={LAYERS.MENU}
      role="dialog"
      aria-label="Claude model"
    >
      <div class="p-2 flex flex-col gap-2">
        <div class="flex items-center justify-between gap-2 px-1">
          <span class="gp-label">Model</span>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            disabled={catalogLoading}
            aria-label="Refresh models"
            title="Refresh model list"
            onclick={() => void loadAgentModels("claude", true)}
          >
            <RefreshCw size={11} class={catalogLoading ? "animate-spin" : ""} aria-hidden="true" />
            <span>Refresh</span>
          </button>
        </div>

        <div class="flex flex-col gap-0.5 max-h-52 overflow-y-auto">
          <button
            type="button"
            class="gp-menu-item justify-between"
            class:bg-surfaceHover={!activeModel}
            data-model=""
            onclick={() => void pick(null)}
          >
            <span class="text-xs text-textPrimary">Default</span>
            {#if !activeModel}<Check size={12} class="text-accent shrink-0" aria-hidden="true" />{/if}
          </button>

          {#each catalogModels as opt (opt.id)}
            <button
              type="button"
              class="gp-menu-item justify-between"
              class:bg-surfaceHover={activeModel === opt.id}
              data-model={opt.id}
              onclick={() => void pick(opt.id)}
            >
              <span class="min-w-0 flex-1 truncate text-xs font-mono text-textPrimary">{opt.label}</span>
              {#if activeModel === opt.id}<Check size={12} class="text-accent shrink-0" aria-hidden="true" />{/if}
            </button>
          {/each}
        </div>

        <form class="flex items-center gap-1.5" onsubmit={submitCustom}>
          <input
            class="gp-field font-mono flex-1 min-w-0"
            data-size="sm"
            bind:value={customModel}
            placeholder="Custom model id…"
            aria-label="Custom model id"
            spellcheck="false"
          />
          <button type="submit" class="gp-btn shrink-0" data-variant="secondary" data-size="sm">
            Apply
          </button>
        </form>
      </div>
    </div>
  {/if}
</div>
