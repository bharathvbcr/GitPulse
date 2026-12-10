<script lang="ts">
  /**
   * Unified session configuration pill and anchored popover for Mavi threads
   * (new-thread hero, active thread composer, and ended/moved resume cards).
   *
   * Summarizes active permission mode, model, and reasoning effort in a single
   * `gp-chip` pill and exposes all three controls in one `gp-menu` popover,
   * disabling unsupported live fields with inline capability notes and keeping
   * the inline Bypass acknowledgement step when escalating a live session.
   */
  import {
    Check,
    ChevronDown,
    Eye,
    LoaderCircle,
    Pencil,
    ShieldAlert,
    ShieldCheck,
    ShieldQuestion,
    Sparkles,
  } from "@lucide/svelte";
  import {
    MAVI_MODES,
    MAVI_SSH_MODE_NOTE,
    maviModesFor,
    type MaviModeId,
    type SessionConfigPatch,
  } from "../../mavi/client";
  import type { MaviCapabilities } from "../../mavi/types";
  import { EFFORT_LEVELS, HANDOFF_MODEL_CHOICES, isModelId } from "../../terminal/agentDefaults";
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { popover, popoverExit, restoreFocusTo, type PopoverOptions } from "../../ui/popover";
  import Checkbox from "../Checkbox.svelte";

  const MODE_ICONS: Record<MaviModeId, typeof Eye> = {
    inspect: Eye,
    ask: ShieldQuestion,
    edit: Pencil,
    auto_review: Sparkles,
    preapproved: ShieldCheck,
    bypass: ShieldAlert,
  };

  let {
    mode,
    model = null,
    effort = null,
    capabilities = null,
    disabled = false,
    busy = false,
    place = "below",
    requireBypassAck = false,
    remote = false,
    showModel = true,
    showEffort = true,
    testId,
    onUpdate,
  }: {
    mode: MaviModeId;
    model?: string | null;
    effort?: string | null;
    capabilities?: MaviCapabilities | null;
    disabled?: boolean;
    busy?: boolean;
    place?: "above" | "below";
    requireBypassAck?: boolean;
    /** The thread runs over ssh: only the modes a remote thread may use are offered. */
    remote?: boolean;
    showModel?: boolean;
    showEffort?: boolean;
    testId?: string;
    onUpdate: (patch: SessionConfigPatch) => void | Promise<void>;
  } = $props();

  const uid = $props.id();

  let open = $state(false);
  let triggerEl: HTMLButtonElement | undefined = $state();
  let confirmingBypass = $state(false);
  let bypassAck = $state(false);
  let submitting = $state(false);
  let localError = $state<string | null>(null);
  let customModelDraft = $state("");

  let modeInfo = $derived(MAVI_MODES.find((m) => m.id === mode) ?? MAVI_MODES[1]);
  let modes = $derived(maviModesFor(remote));
  let ModeIcon = $derived(MODE_ICONS[modeInfo.id]);
  let isBusy = $derived(busy || submitting);

  let liveModeEnabled = $derived(capabilities ? capabilities.live_mode : true);
  let liveModelEnabled = $derived(capabilities ? capabilities.live_model : true);
  let liveEffortEnabled = $derived(capabilities ? capabilities.live_effort : true);

  let claudeCatalogState = $derived($agentModelCatalogs.claude);
  let modelChoices = $derived.by(() => {
    const catalog =
      claudeCatalogState?.status === "ready"
        ? claudeCatalogState.catalog
        : claudeCatalogState?.previous ?? null;
    const fromCatalog = catalog?.models.map((m) => ({ id: m.id, label: m.label ?? m.id })) ?? [];
    const fallback = (HANDOFF_MODEL_CHOICES.claude?.model ?? ["opus", "sonnet", "haiku"]).map((id) => ({
      id,
      label: id,
    }));
    const list = fromCatalog.length > 0 ? fromCatalog : fallback;
    const current = model?.trim() ?? "";
    if (current && !list.some((item) => item.id === current)) {
      return [{ id: current, label: current }, ...list];
    }
    return list.slice(0, 8);
  });

  let activeModelLabel = $derived(model?.trim() || "");
  let activeEffortLabel = $derived(effort?.trim() || "");

  let pillTitle = $derived.by(() => {
    const parts = [`Mode: ${modeInfo.label} — ${modeInfo.hint}`];
    if (showModel) parts.push(`Model: ${activeModelLabel || "Default"}`);
    if (showEffort) parts.push(`Effort: ${activeEffortLabel || "Default"}`);
    return parts.join(" · ");
  });

  let popoverOptions: PopoverOptions = $derived({
    anchor: { kind: "element", element: triggerEl, gap: 6, place, align: "start" },
    inset: 8,
    revision: `${confirmingBypass}:${localError ?? ""}:${activeModelLabel}:${activeEffortLabel}`,
    dismiss: {
      inside: `[data-mavi-config-pop="${uid}"]`,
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

  function close() {
    open = false;
    confirmingBypass = false;
    bypassAck = false;
    localError = null;
  }

  function toggle() {
    if (disabled || isBusy) return;
    if (open) {
      close();
    } else {
      confirmingBypass = false;
      bypassAck = false;
      localError = null;
      customModelDraft = model?.trim() ?? "";
      open = true;
      if (showModel && !$agentModelCatalogs.claude) {
        void loadAgentModels("claude").catch(() => {});
      }
    }
  }

  async function applyPatch(patch: SessionConfigPatch, closeOnSuccess = false) {
    if (disabled || isBusy) return;
    submitting = true;
    localError = null;
    try {
      await onUpdate(patch);
      if (closeOnSuccess) {
        close();
        restoreFocusTo(triggerEl);
      }
    } catch (e) {
      localError = e instanceof Error ? e.message : String(e);
    } finally {
      submitting = false;
    }
  }

  async function pickMode(next: MaviModeId) {
    if (disabled || isBusy || !liveModeEnabled) return;
    if (next === mode) return;
    if (next === "bypass" && requireBypassAck) {
      confirmingBypass = true;
      bypassAck = false;
      localError = null;
      return;
    }
    await applyPatch({ mode: next, acknowledged: false }, false);
  }

  async function confirmBypass() {
    if (!bypassAck || isBusy) return;
    await applyPatch({ mode: "bypass", acknowledged: true }, true);
  }

  async function pickModel(next: string) {
    if (disabled || isBusy || !liveModelEnabled) return;
    const trimmed = next.trim();
    if (trimmed && !isModelId(trimmed)) {
      localError = "Model name must start with a letter or number and contain no spaces.";
      return;
    }
    if (trimmed === activeModelLabel) return;
    customModelDraft = trimmed;
    await applyPatch({ model: trimmed }, false);
  }

  async function pickEffort(next: string) {
    if (disabled || isBusy || !liveEffortEnabled) return;
    if (next === activeEffortLabel) return;
    await applyPatch({ effort: next }, false);
  }
</script>

<div class="relative shrink-0" data-mavi-config-pop={uid}>
  <button
    type="button"
    bind:this={triggerEl}
    class="gp-chip px-2.5 py-1 text-xs gap-1.5 max-w-full"
    class:cursor-pointer={!disabled && !isBusy}
    data-tone={modeInfo.id === "bypass" ? "danger" : "neutral"}
    disabled={disabled || isBusy}
    aria-expanded={open}
    aria-haspopup="dialog"
    title={pillTitle}
    data-testid={testId}
    onclick={toggle}
  >
    {#if isBusy}
      <LoaderCircle size={12} class="animate-spin text-textMuted shrink-0" aria-hidden="true" />
    {:else}
      <ModeIcon
        size={12}
        class="shrink-0 {modeInfo.id === 'bypass' ? 'text-danger' : 'text-textMuted'}"
        aria-hidden="true"
      />
    {/if}
    <span class="shrink-0 {modeInfo.id === 'bypass' ? 'text-danger font-medium' : 'text-textPrimary'}">
      {modeInfo.label}
    </span>
    {#if showModel && activeModelLabel}
      <span class="text-textMuted/65 shrink-0" aria-hidden="true">·</span>
      <span class="text-textMuted truncate max-w-28 font-mono text-micro">{activeModelLabel}</span>
    {/if}
    {#if showEffort && activeEffortLabel}
      <span class="text-textMuted/65 shrink-0" aria-hidden="true">·</span>
      <span class="text-textMuted shrink-0 text-micro">{activeEffortLabel}</span>
    {/if}
    <ChevronDown size={11} class="text-textMuted shrink-0" aria-hidden="true" />
  </button>

  {#if open}
    <div
      use:portal={"body"}
      use:popover={popoverOptions}
      in:popupEnter
      out:popoverExit
      data-mavi-config-pop={uid}
      class="mavi-config-popover fixed gp-menu w-80"
      style:z-index={LAYERS.MENU}
      role="dialog"
      aria-label="Session settings"
    >
      {#if confirmingBypass}
        <div class="p-2.5 flex flex-col gap-2.5">
          <div class="gp-notice mx-0 flex flex-col gap-2" data-tone="danger">
            <div class="flex items-center gap-1.5 text-xs font-medium text-danger">
              <ShieldAlert size={13} class="shrink-0" aria-hidden="true" />
              <span>Switch to Bypass</span>
            </div>
            <Checkbox
              label="I understand the agent will run any command and edit any file without asking."
              checked={bypassAck}
              disabled={isBusy}
              onchange={(next) => (bypassAck = next)}
            />
          </div>
          {#if localError}
            <p class="text-meta text-danger" role="alert">{localError}</p>
          {/if}
          <div class="flex items-center justify-end gap-1.5">
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              disabled={isBusy}
              onclick={() => {
                confirmingBypass = false;
                bypassAck = false;
                localError = null;
              }}
            >
              Cancel
            </button>
            <button
              type="button"
              class="gp-btn"
              data-variant="danger"
              data-size="sm"
              disabled={!bypassAck || isBusy}
              data-testid="mavi-mode-confirm-bypass"
              onclick={() => void confirmBypass()}
            >
              {#if isBusy}<LoaderCircle size={11} class="animate-spin" aria-hidden="true" />{/if}
              <span>Switch to Bypass</span>
            </button>
          </div>
        </div>
      {:else}
        <div class="p-1.5 flex flex-col gap-1">
          {#if localError}
            <p class="px-2 py-1 text-meta text-danger" role="alert">{localError}</p>
          {/if}

          <!-- Permission mode -->
          <div class="flex flex-col gap-0.5">
            <span class="px-2 pt-0.5 pb-0.5 text-micro font-medium text-textMuted">Permission mode</span>
            {#each modes as m (m.id)}
              {@const Icon = MODE_ICONS[m.id]}
              {@const modeAllowed = !capabilities?.allowed_modes?.length || capabilities.allowed_modes.includes(m.id)}
              <button
                type="button"
                class="gp-menu-item items-start py-1.5"
                class:bg-surfaceHover={modeInfo.id === m.id}
                disabled={isBusy || !liveModeEnabled || !modeAllowed}
                data-mode={m.id}
                onclick={() => void pickMode(m.id)}
              >
                <Icon
                  size={13}
                  class="mt-0.5 shrink-0 {m.id === 'bypass'
                    ? 'text-danger'
                    : modeInfo.id === m.id
                      ? 'text-accent'
                      : 'text-textMuted'}"
                  aria-hidden="true"
                />
                <span class="min-w-0 flex-1 flex flex-col gap-0.5">
                  <span class="text-xs font-medium {m.id === 'bypass' ? 'text-danger' : 'text-textPrimary'}">
                    {m.label}
                  </span>
                  <span class="text-micro text-textMuted leading-snug">{m.hint}</span>
                </span>
                {#if modeInfo.id === m.id}
                  <Check size={12} class="mt-0.5 text-accent shrink-0" aria-hidden="true" />
                {/if}
              </button>
            {/each}
            {#if !liveModeEnabled && capabilities?.mode_note}
              <p class="px-2 pt-0.5 text-micro text-textMuted leading-snug" data-testid="mavi-config-mode-note">
                {capabilities.mode_note}
              </p>
            {/if}
            {#if remote}
              <p class="px-2 pt-0.5 text-micro text-textMuted leading-snug" data-testid="mavi-mode-remote-note">
                {MAVI_SSH_MODE_NOTE}
              </p>
            {/if}
          </div>

          <!-- Model -->
          {#if showModel}
            <div class="rounded-lg bg-background/50 p-2 mt-1 flex flex-col gap-1.5">
              <span class="text-micro font-medium text-textMuted">Model</span>
              <div class="flex flex-wrap gap-1">
                <button
                  type="button"
                  class="gp-chip px-2 py-0.5 text-micro"
                  class:cursor-pointer={liveModelEnabled && !isBusy}
                  data-tone={!activeModelLabel ? "accent" : "neutral"}
                  disabled={isBusy || !liveModelEnabled}
                  data-testid="mavi-config-model-default"
                  onclick={() => void pickModel("")}
                >
                  Default
                </button>
                {#each modelChoices as choice (choice.id)}
                  <button
                    type="button"
                    class="gp-chip px-2 py-0.5 text-micro font-mono"
                    class:cursor-pointer={liveModelEnabled && !isBusy}
                    data-tone={activeModelLabel === choice.id ? "accent" : "neutral"}
                    disabled={isBusy || !liveModelEnabled}
                    data-model={choice.id}
                    onclick={() => void pickModel(choice.id)}
                  >
                    {choice.label}
                  </button>
                {/each}
              </div>
              <form
                class="flex items-center gap-1"
                onsubmit={(e) => {
                  e.preventDefault();
                  void pickModel(customModelDraft);
                }}
              >
                <input
                  type="text"
                  bind:value={customModelDraft}
                  class="gp-field text-micro font-mono flex-1 min-w-0"
                  data-size="sm"
                  placeholder="Custom model id…"
                  aria-label="Custom model id"
                  disabled={isBusy || !liveModelEnabled}
                />
                <button
                  type="submit"
                  class="gp-btn shrink-0"
                  data-variant="secondary"
                  data-size="sm"
                  disabled={isBusy || !liveModelEnabled || customModelDraft.trim() === activeModelLabel}
                >
                  Apply
                </button>
              </form>
              {#if !liveModelEnabled && capabilities?.model_note}
                <p class="text-micro text-textMuted leading-snug" data-testid="mavi-config-model-note">
                  {capabilities.model_note}
                </p>
              {/if}
            </div>
          {/if}

          <!-- Reasoning effort -->
          {#if showEffort}
            <div class="rounded-lg bg-background/50 p-2 mt-1 flex flex-col gap-1.5">
              <span class="text-micro font-medium text-textMuted">Reasoning effort</span>
              <div class="gp-segmented w-full" role="group" aria-label="Reasoning effort">
                <button
                  type="button"
                  class="flex-1 text-micro"
                  data-active={!activeEffortLabel}
                  disabled={isBusy || !liveEffortEnabled}
                  data-effort=""
                  onclick={() => void pickEffort("")}
                >
                  Default
                </button>
                {#each EFFORT_LEVELS as level (level)}
                  <button
                    type="button"
                    class="flex-1 text-micro"
                    data-active={activeEffortLabel === level}
                    disabled={isBusy || !liveEffortEnabled}
                    data-effort={level}
                    onclick={() => void pickEffort(level)}
                  >
                    {level}
                  </button>
                {/each}
              </div>
              {#if !liveEffortEnabled && capabilities?.effort_note}
                <p class="text-micro text-textMuted leading-snug" data-testid="mavi-config-effort-note">
                  {capabilities.effort_note}
                </p>
              {/if}
            </div>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .mavi-config-popover {
    max-height: min(76vh, 34rem);
    overflow-y: auto;
  }
</style>
