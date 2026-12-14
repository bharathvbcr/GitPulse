<script lang="ts">
  import Checkbox from "./Checkbox.svelte";
  import { featureStore } from "../features/featureStore";
  import { FEATURE_CATALOG, type FeatureEntry } from "../features/catalog";
  import { isFeatureDisabled } from "../features/clamp";

  /**
   * Tier 2 Optional Modules card inside Settings → Workspace & Modules.
   * Turning a module off closes every door to it (header, palette, menu,
   * shortcuts) and stops its Rust background workers.
   */
  const PRIMARY_MODULES: readonly { readonly id: string; readonly label: string }[] = [
    { id: "view:insights", label: "Insights" },
    { id: "section:code:map", label: "Code Map" },
    { id: "surface:fleet", label: "Fleet" },
    { id: "surface:tasks", label: "Tasks" },
    { id: "bg:ci-watch", label: "CI watch" },
    { id: "bg:devmap-live-refresh", label: "Code map live refresh" },
  ];

  const PRIMARY_IDS: ReadonlySet<string> = new Set(PRIMARY_MODULES.map((entry) => entry.id));

  const catalogById = new Map<string, FeatureEntry>(
    FEATURE_CATALOG.map((entry) => [entry.id, entry]),
  );

  const primaryEntries = PRIMARY_MODULES.flatMap((spec) => {
    const entry = catalogById.get(spec.id);
    return entry ? [{ ...entry, label: spec.label }] : [];
  });

  const secondaryEntries = FEATURE_CATALOG.filter((entry) => !PRIMARY_IDS.has(entry.id));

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

<div>
  <h3 class="text-sm font-semibold text-textPrimary">Optional modules — full on or off</h3>
  <p class="text-textMuted text-micro mt-1 leading-relaxed">
    Turning a module off removes every door and stops its background work.
  </p>
</div>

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

<div class="grid grid-cols-1 sm:grid-cols-2 gap-x-8 gap-y-1.5">
  {#each primaryEntries as entry (entry.id)}
    <div data-feature-id={entry.id}>
      <Checkbox
        label={entry.label}
        ariaLabel="Enable {entry.label}"
        checked={!isFeatureDisabled(entry.id, features.disabled)}
        disabled={!features.loaded || features.unreadable || saving}
        onchange={(picked) => void toggle(entry.id, picked)}
      />
    </div>
  {/each}
</div>

{#if secondaryEntries.length > 0}
  <details class="pt-2">
    <summary class="cursor-pointer text-micro font-medium text-textMuted hover:text-textPrimary select-none">
      More sections &amp; status-bar elements
    </summary>
    <div class="mt-3 grid grid-cols-1 sm:grid-cols-2 gap-x-6 gap-y-1">
      {#each secondaryEntries as entry (entry.id)}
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
  </details>
{/if}
