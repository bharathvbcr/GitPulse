<script lang="ts">
  import { ArrowDown, ArrowUp, Lock } from "@lucide/svelte";
  import Checkbox from "./Checkbox.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { VIEW_NAV } from "../views/viewNav";
  import { REGISTERED_VIEWS } from "../views/viewRegistry";
  import type { ViewTab } from "../repos/persist";
  import { featureStore } from "../features/featureStore";
  import {
    HIDE_FEATURES,
    PINNED_SURFACES,
    isPinned,
    pinnedReason,
    sectionFeatureId,
    surfaceFeatureId,
    viewFeatureId,
    type GlobalSurfaceName,
  } from "../features/catalog";
  import { isFeatureDisabled } from "../features/clamp";

  export type VisibilityGateState = "shown" | "hidden" | "disabled";

  const SURFACES: readonly { id: GlobalSurfaceName; label: string; summary: string }[] = [
    { id: "fleet", label: "Fleet", summary: "Cross-repository overview grid." },
    { id: "agents", label: "Agents", summary: "Live agent sessions, worktrees, and attention queue." },
    { id: "tasks", label: "Tasks", summary: "Global and workspace Kanban boards." },
  ];

  const terminalHideEntry = HIDE_FEATURES.find((entry) => entry.id === "hide:terminal");

  const features = $derived($featureStore);
  const hiddenViews = $derived($interfaceStore.hiddenViews);
  const hiddenSections = $derived($interfaceStore.hiddenSections);
  const hiddenSurfaces = $derived($interfaceStore.hiddenSurfaces);
  const featureWriteLocked = $derived(!features.loaded || features.unreadable || saving);
  let saving = $state(false);

  function stateFor(featureId: string, isCosmeticallyHidden: boolean): VisibilityGateState {
    if (isFeatureDisabled(featureId, features.disabled)) return "disabled";
    if (isCosmeticallyHidden) return "hidden";
    return "shown";
  }

  function optionsFor(featureId: string, current: VisibilityGateState) {
    const pinned = isPinned(featureId);
    const reason = pinned ? (pinnedReason(featureId) ?? "Always enabled.") : null;
    const disableDisabledOption = pinned || featureWriteLocked;
    const disableLeavingDisabled = current === "disabled" && featureWriteLocked;
    return [
      {
        value: "shown" as const,
        label: "Shown",
        title: "Listed in the header and reachable everywhere.",
        disabled: disableLeavingDisabled,
      },
      {
        value: "hidden" as const,
        label: "Hidden",
        title: "Removed from the header only; stays reachable from the command palette and View menu.",
        disabled: disableLeavingDisabled,
      },
      {
        value: "disabled" as const,
        label: "Disabled",
        title: reason
          ? `Always enabled. ${reason}`
          : "Turned off everywhere: header, command palette, menu, and shortcuts.",
        disabled: disableDisabledOption,
      },
    ];
  }

  async function applyTriState(
    featureId: string,
    next: VisibilityGateState,
    setCosmeticHidden: (hidden: boolean) => void,
  ) {
    if (saving) return;
    const wasDisabled = isFeatureDisabled(featureId, features.disabled);
    if (next === "disabled") {
      if (isPinned(featureId) || featureWriteLocked) return;
      saving = true;
      try {
        await featureStore.setFeature(featureId, false);
      } finally {
        saving = false;
      }
      return;
    }

    if (wasDisabled) {
      if (featureWriteLocked) return;
      saving = true;
      try {
        const ok = await featureStore.setFeature(featureId, true);
        if (!ok) return;
      } finally {
        saving = false;
      }
    }
    setCosmeticHidden(next === "hidden");
  }

  async function toggleTerminalHide(checked: boolean) {
    if (saving || featureWriteLocked) return;
    saving = true;
    try {
      await featureStore.setFeature("hide:terminal", checked);
    } finally {
      saving = false;
    }
  }

  function moveViewOrder(index: number, delta: -1 | 1) {
    const order = [...$interfaceStore.viewOrder];
    const target = index + delta;
    if (target < 0 || target >= order.length) return;
    [order[index], order[target]] = [order[target], order[index]];
    interfaceStore.setViewOrder(order);
  }

  function reloadFeatures() {
    void featureStore.load().then(() => {
      if (features.loaded && !features.unreadable) {
        interfaceStore.reconcileLegacyFeatureHides(features.disabled);
      }
    });
  }
</script>

<div class="flex flex-col gap-5">
  <div>
    <h3 class="gp-label">Modules &amp; visibility</h3>
    <p class="text-textMuted text-micro mt-1 leading-relaxed">
      Pick <strong class="text-textPrimary font-medium">Shown</strong> to list a module in the header,
      <strong class="text-textPrimary font-medium">Hidden</strong> to drop it from the header while
      keeping it reachable from the command palette ({shortcutTextLabel("⌘K", $hostPlatform.os)}) and
      the View menu, or <strong class="text-textPrimary font-medium">Disabled</strong> to close every
      door to it. The active view always shows, and Work reappears on its own while conflicts are
      unresolved — its Overview leads with the conflict editor until they are.
    </p>
  </div>

  {#if features.unreadable}
    <p class="text-micro text-warning" role="alert">
      The features block in tools.json couldn't be read, so everything is on and disablement changes
      are refused until it is fixed or removed.{features.error ? ` ${features.error}` : ""}
    </p>
  {:else if features.error}
    <p class="text-micro text-warning" role="alert">{features.error}</p>
  {/if}
  {#if !features.loaded && features.error}
    <button
      type="button"
      class="gp-btn self-start"
      data-variant="secondary"
      data-size="sm"
      onclick={reloadFeatures}
    >
      Read feature settings again
    </button>
  {/if}

  <!-- Repository views -->
  <div class="flex flex-col gap-2">
    <div class="flex items-center justify-between gap-2">
      <h4 class="gp-label">Repository views</h4>
      {#if hiddenViews.length > 0}
        <button
          type="button"
          onclick={() => interfaceStore.showAllViews()}
          class="gp-btn shrink-0"
          data-size="sm"
        >
          Show all views
        </button>
      {/if}
    </div>
    <div class="flex flex-col gap-1.5">
      {#each VIEW_NAV as item (item.id)}
        {@const featureId = viewFeatureId(item.id)}
        {@const pinned = isPinned(featureId)}
        {@const reason = pinned ? pinnedReason(featureId) : null}
        {@const current = stateFor(featureId, hiddenViews.includes(item.id))}
        <div
          class="flex items-center justify-between gap-3 py-1.5 px-2.5 rounded-lg bg-background/40 border border-edge"
          data-feature-id={featureId}
          data-locked={pinned ? "true" : undefined}
        >
          <div class="min-w-0">
            <div class="flex items-center gap-1.5 text-xs font-medium text-textPrimary">
              <span>{item.label}</span>
              {#if pinned}
                <span class="inline-flex items-center gap-1 text-micro font-normal text-textMuted">
                  <Lock size={10} />
                  Always enabled
                </span>
              {/if}
            </div>
            {#if reason}
              <p class="text-micro text-textMuted">{reason}</p>
            {/if}
          </div>
          <SettingSegment
            size="sm"
            ariaLabel="{item.label} view visibility"
            options={optionsFor(featureId, current)}
            value={current}
            onselect={(next) =>
              void applyTriState(featureId, next, (hidden) =>
                interfaceStore.setViewHidden(item.id, hidden),
              )}
          />
        </div>
      {/each}
    </div>
  </div>

  <!-- Global surfaces -->
  <div class="flex flex-col gap-2">
    <h4 class="gp-label">Global surfaces</h4>
    <div class="flex flex-col gap-1.5">
      {#each SURFACES as surf (surf.id)}
        {@const featureId = surfaceFeatureId(surf.id)}
        {@const current = stateFor(featureId, hiddenSurfaces.includes(surf.id))}
        <div
          class="flex items-center justify-between gap-3 py-1.5 px-2.5 rounded-lg bg-background/40 border border-edge"
          data-feature-id={featureId}
        >
          <div class="min-w-0">
            <div class="text-xs font-medium text-textPrimary">{surf.label}</div>
            <p class="text-micro text-textMuted">{surf.summary}</p>
          </div>
          <SettingSegment
            size="sm"
            ariaLabel="{surf.label} surface visibility"
            options={optionsFor(featureId, current)}
            value={current}
            onselect={(next) =>
              void applyTriState(featureId, next, (hidden) =>
                interfaceStore.setSurfaceHidden(surf.id, hidden),
              )}
          />
        </div>
      {/each}
    </div>
  </div>

  <!-- View sections -->
  <div class="flex flex-col gap-2">
    <div class="flex items-center justify-between gap-2">
      <h4 class="gp-label">View sections</h4>
      {#if hiddenSections.length > 0}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          onclick={() => interfaceStore.showAllSections()}
        >
          Show all sections
        </button>
      {/if}
    </div>
    <div class="flex flex-col gap-1.5">
      {#each Object.values(REGISTERED_VIEWS) as view (view.id)}
        {#each view.sections ?? [] as section (section.id)}
          {@const featureId = sectionFeatureId(view.id, section.id)}
          {@const pinned = isPinned(featureId)}
          {@const reason = pinned ? pinnedReason(featureId) : null}
          {@const key = `${view.id}:${section.id}`}
          {@const current = stateFor(featureId, hiddenSections.includes(key))}
          <div
            class="flex items-center justify-between gap-3 py-1.5 px-2.5 rounded-lg bg-background/40 border border-edge"
            data-feature-id={featureId}
            data-locked={pinned ? "true" : undefined}
          >
            <div class="min-w-0">
              <div class="flex items-center gap-1.5 text-xs font-medium text-textPrimary">
                <span>{view.label} → {section.label}</span>
                {#if pinned}
                  <span class="inline-flex items-center gap-1 text-micro font-normal text-textMuted">
                    <Lock size={10} />
                    Landing section
                  </span>
                {/if}
              </div>
              {#if reason}
                <p class="text-micro text-textMuted">{reason}</p>
              {/if}
            </div>
            <SettingSegment
              size="sm"
              ariaLabel="{view.label} {section.label} section visibility"
              options={optionsFor(featureId, current)}
              value={current}
              onselect={(next) =>
                void applyTriState(featureId, next, (hidden) =>
                  interfaceStore.setSectionHidden(view.id as ViewTab, section.id, hidden),
                )}
            />
          </div>
        {/each}
      {/each}
    </div>
  </div>

  <!-- Header view order -->
  <div class="flex flex-col gap-1.5">
    <h4 class="gp-label">Header view order</h4>
    <div class="flex flex-col gap-1">
      {#each $interfaceStore.viewOrder as tab, idx (tab)}
        {@const label = VIEW_NAV.find((v) => v.id === tab)?.label ?? tab}
        <div class="flex items-center justify-between py-1 px-2 rounded-lg bg-background/40 border border-edge">
          <span class="text-xs text-textPrimary">{label}</span>
          <div class="flex items-center gap-1">
            <button
              type="button"
              class="gp-icon-btn"
              disabled={idx === 0}
              onclick={() => moveViewOrder(idx, -1)}
              aria-label="Move {label} earlier"
            >
              <ArrowUp size={12} />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              disabled={idx === $interfaceStore.viewOrder.length - 1}
              onclick={() => moveViewOrder(idx, 1)}
              aria-label="Move {label} later"
            >
              <ArrowDown size={12} />
            </button>
          </div>
        </div>
      {/each}
    </div>
  </div>

  <!-- Terminal dock toggle (UI-only rule) -->
  {#if terminalHideEntry}
    <div class="flex flex-col gap-1.5 pt-2" data-feature-id={terminalHideEntry.id}>
      <h4 class="gp-label">Terminal dock toggle (UI-only rule)</h4>
      <Checkbox
        label="Show terminal dock toggle"
        description={`UI-only dock toggle rule. ${terminalHideEntry.summary}`}
        checked={!isFeatureDisabled(terminalHideEntry.id, features.disabled)}
        disabled={featureWriteLocked}
        onchange={(picked) => void toggleTerminalHide(picked)}
      />
    </div>
  {/if}

  <p class="text-textMuted text-micro">
    {PINNED_SURFACES.join(", ")} can never be turned off.
  </p>
</div>
