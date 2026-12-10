<script lang="ts">
  /**
   * Combined Model and Reasoning Effort pill + anchored popover for an active
   * Claude Code Mavi thread. Applying a change stops the idle session and
   * relaunches it in place with `--resume`, preserving conversation history.
   */
  import { Check, ChevronDown, LoaderCircle, RefreshCw, RotateCcw, SlidersHorizontal } from "@lucide/svelte";
  import { EFFORT_LEVELS, type EffortLevel } from "../../terminal/agentDefaults";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { buildAgentModelOptions } from "../../mavi/composerTriggers";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";

  const EFFORT_LABELS: Record<EffortLevel, string> = {
    low: "Low",
    medium: "Med",
    high: "High",
    xhigh: "XHigh",
    max: "Max",
  };

  let {
    model = null,
    detectedModel = null,
    effort = null,
    disabled = false,
    busy = false,
    blockedReason = null,
    place = "above",
    testId = "mavi-composer-model-effort-pill",
    onApply,
  }: {
    /** Explicit model override stored on the thread record (`null` = CLI default). */
    model?: string | null;
    /** Runtime model reported by Claude's init message, shown when no explicit override is set. */
    detectedModel?: string | null;
    /** Explicit reasoning effort level stored on the thread record (`null` = CLI default). */
    effort?: EffortLevel | null;
    disabled?: boolean;
    busy?: boolean;
    /** When set, explains why reconfiguring is blocked right now and disables Apply. */
    blockedReason?: string | null;
    place?: "above" | "below";
    testId?: string;
    onApply: (next: { model: string | null; effort: EffortLevel | null }) => void | Promise<void>;
  } = $props();

  const uid = $props.id();

  let open = $state(false);
  let triggerEl: HTMLButtonElement | undefined = $state();
  let draftModel = $state("");
  let draftEffort = $state<EffortLevel | "">("");
  let submitting = $state(false);
  let localError = $state<string | null>(null);
  let catalogRequested = false;

  let isBusy = $derived(busy || submitting);
  let activeModelLabel = $derived(model?.trim() || detectedModel?.trim() || "Default");
  let activeEffortLabel = $derived(effort ? EFFORT_LABELS[effort] : null);

  let claudeCatalogState = $derived($agentModelCatalogs.claude);
  let claudeCatalogLoading = $derived(claudeCatalogState?.status === "loading");
  let claudeCatalogError = $derived(claudeCatalogState?.status === "failed" ? claudeCatalogState.message : null);
  let claudeCatalogModels = $derived(
    claudeCatalogState?.status === "ready"
      ? claudeCatalogState.catalog.models
      : claudeCatalogState?.previous?.models ?? [],
  );
  let pickerModels = $derived(
    buildAgentModelOptions({ claude: claudeCatalogModels, agy: [] }).filter(
      (opt) => opt.agent === "claude" && !opt.isAgentDefault,
    ),
  );

  let normalizedDraftModel = $derived(draftModel.trim() || null);
  let normalizedDraftEffort = $derived<EffortLevel | null>(draftEffort || null);
  let hasChanges = $derived(normalizedDraftModel !== (model?.trim() || null) || normalizedDraftEffort !== (effort ?? null));

  let popoverOptions: PopoverOptions = $derived({
    anchor: { kind: "element", element: triggerEl, gap: 6, place, align: "start" },
    inset: 8,
    revision: `${blockedReason ?? ""}:${localError ?? ""}:${hasChanges}:${pickerModels.length}`,
    dismiss: {
      inside: `[data-mavi-model-pop="${uid}"]`,
      escape: "capture",
      resize: true,
    },
    onDismiss: (reason) => {
      if (isBusy) return;
      close();
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });

  $effect(() => {
    if (disabled && open) close();
  });

  function ensureCatalog() {
    if (catalogRequested) return;
    catalogRequested = true;
    void loadAgentModels("claude").catch(() => {});
  }

  function close() {
    open = false;
    localError = null;
  }

  function toggle() {
    if (disabled || isBusy) return;
    if (open) {
      close();
    } else {
      draftModel = model?.trim() ?? "";
      draftEffort = effort ?? "";
      localError = null;
      open = true;
      ensureCatalog();
    }
  }

  async function apply() {
    if (disabled || isBusy || blockedReason || !hasChanges) return;
    submitting = true;
    localError = null;
    try {
      await onApply({ model: normalizedDraftModel, effort: normalizedDraftEffort });
      close();
      restoreFocusTo(triggerEl);
    } catch (e) {
      localError = e instanceof Error ? e.message : String(e);
    } finally {
      submitting = false;
    }
  }
</script>

<div class="relative shrink-0" data-mavi-model-pop={uid}>
  <button
    type="button"
    bind:this={triggerEl}
    class="gp-chip px-2.5 py-1 text-xs gap-1.5"
    class:cursor-pointer={!disabled && !isBusy}
    data-tone="neutral"
    disabled={disabled || isBusy}
    aria-expanded={open}
    aria-haspopup="dialog"
    title={blockedReason ?? "Switch Claude model or reasoning effort (reconnects idle session with --resume)"}
    data-testid={testId}
    onclick={toggle}
  >
    {#if isBusy}
      <LoaderCircle size={12} class="animate-spin text-textMuted" aria-hidden="true" />
    {:else}
      <SlidersHorizontal size={12} class="text-textMuted" aria-hidden="true" />
    {/if}
    <span class="font-mono text-textPrimary truncate max-w-28">{activeModelLabel}</span>
    {#if activeEffortLabel}
      <span class="text-textMuted">· {activeEffortLabel}</span>
    {/if}
    <ChevronDown size={11} class="text-textMuted" aria-hidden="true" />
  </button>

  {#if open}
    <div
      use:portal={"body"}
      use:popover={popoverOptions}
      in:popupEnter
      out:popoverExit
      data-mavi-model-pop={uid}
      class="mavi-model-popover fixed gp-menu w-80"
      style:z-index={LAYERS.MENU}
      role="dialog"
      aria-label="Model and reasoning effort"
    >
      <div class="p-2.5 flex flex-col gap-2.5">
        <div class="flex items-center justify-between gap-2 px-1">
          <span class="gp-label">Model</span>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            disabled={claudeCatalogLoading}
            aria-label="Refresh models"
            title="Refresh model list"
            onclick={() => void loadAgentModels("claude", true)}
          >
            <RefreshCw size={11} class={claudeCatalogLoading ? "animate-spin" : ""} aria-hidden="true" />
            <span>Refresh</span>
          </button>
        </div>

        <div class="flex flex-col gap-0.5 max-h-40 overflow-y-auto">
          <button
            type="button"
            class="gp-menu-item justify-between"
            class:bg-surfaceHover={!draftModel.trim()}
            onclick={() => (draftModel = "")}
          >
            <span class="text-xs text-textPrimary">Default</span>
            {#if !draftModel.trim()}<Check size={12} class="text-accent shrink-0" aria-hidden="true" />{/if}
          </button>

          {#if claudeCatalogLoading && pickerModels.length === 0}
            <div class="flex items-center gap-1.5 px-2.5 py-1.5 text-micro text-textMuted">
              <LoaderCircle size={11} class="animate-spin shrink-0" aria-hidden="true" />
              <span>Loading models…</span>
            </div>
          {:else if claudeCatalogError && pickerModels.length === 0}
            <p class="px-2.5 py-1.5 text-micro text-warn leading-snug">{claudeCatalogError}</p>
          {/if}

          {#each pickerModels as opt (opt.id)}
            <button
              type="button"
              class="gp-menu-item justify-between"
              class:bg-surfaceHover={draftModel.trim() === opt.model}
              onclick={() => (draftModel = opt.model ?? "")}
            >
              <span class="min-w-0 flex-1 truncate text-xs font-mono text-textPrimary">{opt.label}</span>
              {#if draftModel.trim() === opt.model}<Check size={12} class="text-accent shrink-0" aria-hidden="true" />{/if}
            </button>
          {/each}
        </div>

        <div class="flex items-center gap-1.5">
          <input
            class="gp-field font-mono flex-1 min-w-0"
            data-size="sm"
            bind:value={draftModel}
            placeholder="Custom model id…"
            aria-label="Custom model id"
            spellcheck="false"
            disabled={isBusy}
          />
          {#if draftModel.trim() !== (model?.trim() ?? "")}
            <button
              type="button"
              class="gp-icon-btn shrink-0"
              data-size="sm"
              title="Reset model"
              aria-label="Reset model"
              onclick={() => (draftModel = model?.trim() ?? "")}
            >
              <RotateCcw size={11} aria-hidden="true" />
            </button>
          {/if}
        </div>

        <div class="flex flex-col gap-1.5 pt-1">
          <div class="flex items-center justify-between gap-2 px-1">
            <span class="gp-label">Reasoning effort</span>
            {#if draftEffort}
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                disabled={isBusy}
                onclick={() => (draftEffort = "")}
              >
                Default
              </button>
            {/if}
          </div>
          <div class="gp-segmented w-full" data-size="sm" role="group" aria-label="Reasoning effort">
            {#each EFFORT_LEVELS as level (level)}
              <button
                type="button"
                class="gp-seg-btn flex-1"
                data-active={draftEffort === level}
                aria-pressed={draftEffort === level}
                data-effort={level}
                disabled={isBusy}
                onclick={() => (draftEffort = draftEffort === level ? "" : level)}
              >
                {EFFORT_LABELS[level]}
              </button>
            {/each}
          </div>
        </div>

        {#if blockedReason}
          <p class="gp-notice mx-0 text-micro leading-snug" data-tone="warn" role="status" data-testid="mavi-model-effort-blocked">
            {blockedReason}
          </p>
        {:else if hasChanges}
          <p class="gp-notice mx-0 text-micro leading-snug" data-tone="info" role="status">
            Applies by reconnecting this idle session with <span class="font-mono">--resume</span>, keeping your conversation history.
          </p>
        {/if}

        {#if localError}
          <p class="text-meta text-danger" role="alert">{localError}</p>
        {/if}

        <div class="flex items-center justify-end gap-1.5 pt-0.5">
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            disabled={isBusy}
            onclick={() => {
              close();
              restoreFocusTo(triggerEl);
            }}
          >
            Cancel
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={!hasChanges || Boolean(blockedReason) || isBusy}
            data-testid="mavi-model-effort-apply"
            onclick={() => void apply()}
          >
            {#if isBusy}<LoaderCircle size={11} class="animate-spin" aria-hidden="true" />{/if}
            <span>Apply &amp; reconnect</span>
          </button>
        </div>
      </div>
    </div>
  {/if}
</div>

<style>
  .mavi-model-popover {
    max-height: min(76vh, 30rem);
    overflow-y: auto;
  }
</style>
