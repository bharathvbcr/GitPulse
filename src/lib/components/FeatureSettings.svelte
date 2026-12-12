<script lang="ts">
  import Checkbox from "./Checkbox.svelte";
  import { featureStore } from "../features/featureStore";
  import {
    FEATURE_CATALOG,
    PINNED_FEATURES,
    PINNED_SURFACES,
    type FeatureKind,
  } from "../features/catalog";
  import { isFeatureDisabled } from "../features/clamp";

  /**
   * One group of Settings → Features. Turning a feature off closes every door
   * to it (header, palette, menu, shortcuts), unlike Settings → Views, which
   * only removes the header tab.
   */
  type Group = "views" | "sections" | "surfaces" | "hide" | "background";
  let { group }: { group: Group } = $props();

  const KIND: Record<Group, FeatureKind> = {
    views: "view",
    sections: "section",
    surfaces: "surface",
    hide: "hide",
    background: "background",
  };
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
        "These only hide something that is drawn. Nothing underneath is turned off: sessions, policy checks and sampling keep running.",
    },
    background: {
      title: "Background work",
      blurb:
        "Work Waylode does on its own, with no window open. Turning one off stops it in the app itself, so it holds for agents too.",
    },
  };

  const entries = $derived(FEATURE_CATALOG.filter((entry) => entry.kind === KIND[group]));
  const pinned = $derived(
    PINNED_FEATURES.filter((entry) =>
      group === "views" ? entry.id.startsWith("view:") : group === "sections" ? entry.id.startsWith("section:") : false,
    ),
  );
  const features = $derived($featureStore);
  let saving = $state(false);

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
    <div data-feature-id={entry.id} data-locked="true">
      <Checkbox
        label={entry.id.startsWith("view:") ? "Work" : entry.id.replace("section:", "").replace(":", " → ")}
        description={`Always on. ${entry.reason}`}
        checked={true}
        disabled={true}
      />
    </div>
  {/each}
  {#each entries as entry (entry.id)}
    <div data-feature-id={entry.id}>
      <Checkbox
        label={entry.label}
        description={entry.summary}
        checked={!isFeatureDisabled(entry.id, features.disabled)}
        disabled={!features.loaded || features.unreadable || saving}
        onchange={(picked) => void toggle(entry.id, picked)}
      />
    </div>
  {/each}
</div>

{#if group === "views"}
  <p class="text-textMuted text-micro">
    {PINNED_SURFACES.join(", ")} can never be turned off.
  </p>
{:else if group === "surfaces"}
  <p class="text-textMuted text-micro leading-relaxed pt-1">
    Unified control: turning off Embedded browser also pauses agent MCP browser tools while keeping
    tools.json mcp.browser overrides intact.
  </p>
{/if}
