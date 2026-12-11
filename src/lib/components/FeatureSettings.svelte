<script lang="ts">
  import Checkbox from "./Checkbox.svelte";
  import { featureStore } from "../features/featureStore";
  import { interfaceStore, type InterfacePrefs } from "../stores/interfaceStore";
  import {
    FEATURE_CATALOG,
    PINNED_FEATURES,
    PINNED_SURFACES,
    type FeatureKind,
    type GlobalSurfaceName,
  } from "../features/catalog";
  import { isFeatureDisabled } from "../features/clamp";
  import type { ViewTab } from "../repos/persist";

  /**
   * One group of Settings → Features. Turning a feature off closes every door
   * to it (header, palette, menu, shortcuts), unlike Settings → Views, which
   * only removes the header tab.
   */
  type Group = "views" | "sections" | "surfaces" | "hide" | "background";
  let {
    group,
    onOpenViews,
  }: {
    group: Group;
    onOpenViews?: () => void;
  } = $props();

  const KIND: Record<Group, FeatureKind> = {
    views: "view",
    sections: "section",
    surfaces: "surface",
    hide: "hide",
    background: "background",
  };

  /**
   * Status-bar widget visibility moved to Settings → Layout (`statusBarWidgets`).
   * Keep these ids in the catalog for `tools.json` compatibility, but omit their
   * duplicate checkboxes here; `hide:terminal` stays because it gates palette,
   * menu and shortcut doors.
   */
  const RETIRED_HIDE_IDS: ReadonlySet<string> = new Set(["hide:manvi", "hide:host-load"]);

  const COPY: Record<Group, { title: string; blurb: string }> = {
    views: {
      title: "Views",
      blurb:
        "A view that is turned off is gone from the header, the command palette, the View menu and the shortcut list. Work cannot be turned off: the conflict editor lives there.",
    },
    sections: {
      title: "Sections",
      blurb:
        "A section that is turned off leaves its view's section bar and loses its keyboard shortcut. Each view's first section is its landing page and stays on.",
    },
    surfaces: {
      title: "Surfaces",
      blurb:
        "A surface that is turned off is gone from the header, the command palette, the menu and the shortcut list.",
    },
    hide: {
      title: "Hide interface elements",
      blurb:
        "Removes the terminal dock toggle from the palette, menu and shortcut list. Sessions and agent hooks keep running. Status-bar widgets are managed in Settings → Layout.",
    },
    background: {
      title: "Background work",
      blurb:
        "Work Waylode does on its own, with no window open. Turning one off stops it in the app itself, so it holds for agents too.",
    },
  };

  const entries = $derived(
    FEATURE_CATALOG.filter(
      (entry) => entry.kind === KIND[group] && !RETIRED_HIDE_IDS.has(entry.id),
    ),
  );
  const pinned = $derived(
    PINNED_FEATURES.filter((entry) =>
      group === "views" ? entry.id.startsWith("view:") : group === "sections" ? entry.id.startsWith("section:") : false,
    ),
  );
  const features = $derived($featureStore);
  let saving = $state(false);

  function isHiddenInViews(id: string, prefs: InterfacePrefs): boolean {
    if (id.startsWith("view:")) {
      return prefs.hiddenViews.includes(id.slice("view:".length) as ViewTab);
    }
    if (id.startsWith("section:")) {
      return prefs.hiddenSections.includes(id.slice("section:".length));
    }
    if (id.startsWith("surface:")) {
      return prefs.hiddenSurfaces.includes(id.slice("surface:".length) as GlobalSurfaceName);
    }
    return false;
  }

  async function toggle(id: string, on: boolean) {
    if (saving) return;
    saving = true;
    try {
      await featureStore.setFeature(id, on);
    } finally {
      saving = false;
    }
  }
</script>

<h3 class="gp-label">{COPY[group].title}</h3>
<p class="text-textMuted text-micro leading-relaxed">{COPY[group].blurb}</p>

{#if features.unreadable}
  <p class="text-micro text-warning" role="alert">
    The features block in tools.json couldn't be read, so everything is on and changes are
    refused until it is fixed or removed.{features.error ? ` ${features.error}` : ""}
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
    onclick={() => void featureStore.load()}
  >
    Read feature settings again
  </button>
{/if}

<div class="grid grid-cols-1 sm:grid-cols-2 gap-x-6 gap-y-1">
  {#each pinned as entry (entry.id)}
    {@const hiddenInViews = isHiddenInViews(entry.id, $interfaceStore)}
    <div data-feature-id={entry.id} data-locked="true" class="flex flex-col gap-0.5">
      <Checkbox
        label={entry.id.startsWith("view:") ? "Work" : entry.id.replace("section:", "").replace(":", " → ")}
        description={`Always on. ${entry.reason}`}
        checked={true}
        disabled={true}
      />
      {#if hiddenInViews}
        <div
          class="flex items-center gap-1.5 pl-6 text-micro text-textMuted"
          data-cross-panel-badge="hidden-in-views"
        >
          <span>Hidden in Views</span>
          {#if onOpenViews}
            <button
              type="button"
              class="underline text-accent hover:text-textPrimary cursor-pointer"
              onclick={onOpenViews}
            >
              Open Views
            </button>
          {/if}
        </div>
      {/if}
    </div>
  {/each}
  {#each entries as entry (entry.id)}
    {@const enabled = !isFeatureDisabled(entry.id, features.disabled)}
    {@const hiddenInViews = enabled && isHiddenInViews(entry.id, $interfaceStore)}
    <div data-feature-id={entry.id} class="flex flex-col gap-0.5">
      <Checkbox
        label={entry.label}
        description={entry.summary}
        checked={enabled}
        disabled={!features.loaded || features.unreadable || saving}
        onchange={(picked) => void toggle(entry.id, picked)}
      />
      {#if hiddenInViews}
        <div
          class="flex items-center gap-1.5 pl-6 text-micro text-textMuted"
          data-cross-panel-badge="hidden-in-views"
        >
          <span>Hidden in Views</span>
          {#if onOpenViews}
            <button
              type="button"
              class="underline text-accent hover:text-textPrimary cursor-pointer"
              onclick={onOpenViews}
            >
              Open Views
            </button>
          {/if}
        </div>
      {/if}
    </div>
  {/each}
</div>

{#if group === "views"}
  <p class="text-textMuted text-micro">
    {PINNED_SURFACES.join(", ")} can never be turned off.
  </p>
{/if}
