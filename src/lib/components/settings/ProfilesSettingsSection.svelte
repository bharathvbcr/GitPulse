<script lang="ts">
  import { Download, Upload, Check, Trash2 } from "@lucide/svelte";
  import { interfaceStore, type SavedInterfaceProfile } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import {
    PROFILE_FEATURES_KEY,
    WORKSPACE_PRESETS,
    buildSavedProfile,
    exportProfileDocument,
    validateProfileImport,
  } from "../../settings/profiles";
  import { exportToolsConfig, importToolsConfig } from "../../mods/modStore";

  /**
   * Which card to draw. Settings stamps each card as its own catalog row (one
   * pill each); a card's status and error lines are its own.
   */
  let { part }: { part: "presets" | "saved" | "portable" } = $props();

  let profileName = $state("My Workspace");
  let exportedJson = $state("");
  let importJson = $state("");
  let statusMsg = $state<string | null>(null);
  let errorMsg = $state<string | null>(null);

  const savedDateFormatter = new Intl.DateTimeFormat("en-US", {
    month: "short",
    day: "numeric",
    year: "numeric",
  });

  function formatSavedDate(timestamp: number): string {
    if (!Number.isFinite(timestamp) || timestamp <= 0) return "";
    return savedDateFormatter.format(new Date(timestamp));
  }

  function summarizeSavedProfile(profile: SavedInterfaceProfile): string {
    const rawDisabled = profile.payload?.[PROFILE_FEATURES_KEY];
    if (!Array.isArray(rawDisabled) || rawDisabled.length === 0) {
      return "All modules and background workers enabled";
    }
    const ids = rawDisabled.filter((item): item is string => typeof item === "string");
    if (ids.length === 0) {
      return "All modules and background workers enabled";
    }
    const views = ids.filter((id) => id.startsWith("view:")).length;
    const sections = ids.filter((id) => id.startsWith("section:")).length;
    const surfaces = ids.filter((id) => id.startsWith("surface:")).length;
    const workers = ids.filter((id) => id.startsWith("bg:")).length;
    const parts: string[] = [];
    if (views > 0) parts.push(`${views} ${views === 1 ? "view" : "views"} off`);
    if (sections > 0) parts.push(`${sections} ${sections === 1 ? "section" : "sections"} off`);
    if (surfaces > 0) parts.push(`${surfaces} ${surfaces === 1 ? "surface" : "surfaces"} off`);
    if (workers > 0) parts.push(`${workers} ${workers === 1 ? "background worker" : "background workers"} paused`);
    return parts.length > 0 ? parts.join(", ") : `${ids.length} ${ids.length === 1 ? "feature" : "features"} off`;
  }

  /** The feature store's own refusal, or a fallback when it gave none. */
  function featureFailure(): string {
    return $featureStore.error ?? "Feature settings could not be saved.";
  }

  async function applyPreset(id: string) {
    const preset = WORKSPACE_PRESETS.find((p) => p.id === id);
    if (!preset) return;
    statusMsg = null;
    errorMsg = null;
    // What is turned off is Rust's to store, so it goes first: when it is
    // refused nothing of the preset is applied, and the person is told.
    if (!(await featureStore.save(preset.disabledFeatures))) {
      errorMsg = `"${preset.name}" was not applied: ${featureFailure()}`;
      return;
    }
    interfaceStore.applySettingsPatch(preset.prefsPatch);
    statusMsg = `Applied "${preset.name}" preset.`;
  }

  async function applySavedProfile(profile: SavedInterfaceProfile) {
    statusMsg = null;
    errorMsg = null;
    const res = validateProfileImport({
      schema: profile.schema,
      name: profile.name,
      settings: profile.payload,
    });
    if (!res.ok) {
      errorMsg = `"${profile.name}" could not be applied: ${res.errors.join("; ")}`;
      return;
    }
    if (res.disabledFeatures !== null && !(await featureStore.save(res.disabledFeatures))) {
      errorMsg = `"${profile.name}" was not applied: ${featureFailure()}`;
      return;
    }
    interfaceStore.applySettingsPatch(res.patch);
    interfaceStore.setActiveProfile(profile.id);
    statusMsg =
      res.skippedFields.length > 0
        ? `Applied "${profile.name}" (skipped ${res.skippedFields.join(", ")}).`
        : `Applied "${profile.name}".`;
  }

  function deleteSavedProfile(profile: SavedInterfaceProfile) {
    statusMsg = null;
    errorMsg = null;
    interfaceStore.deleteProfile(profile.id);
    statusMsg = `Deleted "${profile.name}".`;
  }

  function exportProfile() {
    const doc = exportProfileDocument($interfaceStore, profileName, $featureStore.disabled);
    exportedJson = JSON.stringify(doc, null, 2);
    statusMsg = "Exported allow-listed waylode-profile/1 JSON below.";
    errorMsg = null;
  }

  async function importProfile() {
    errorMsg = null;
    statusMsg = null;
    try {
      const parsed = JSON.parse(importJson);
      const res = validateProfileImport(parsed);
      if (!res.ok) {
        errorMsg = res.errors.join("; ");
        return;
      }
      if (res.disabledFeatures !== null && !(await featureStore.save(res.disabledFeatures))) {
        errorMsg = `"${res.name}" was not imported: ${featureFailure()}`;
        return;
      }
      interfaceStore.applySettingsPatch(res.patch);
      interfaceStore.saveProfile(
        buildSavedProfile($interfaceStore, `import-${Date.now()}`, res.name, $featureStore.disabled),
      );
      statusMsg =
        res.skippedFields.length > 0
          ? `Imported "${res.name}" (skipped ${res.skippedFields.join(", ")}).`
          : `Imported "${res.name}".`;
    } catch (e) {
      errorMsg = e instanceof Error ? e.message : String(e);
    }
  }

  async function handleExportTools() {
    errorMsg = null;
    try {
      const doc = await exportToolsConfig();
      exportedJson = JSON.stringify(doc, null, 2);
      statusMsg =
        "Exported portable tools.json settings. Secrets and protection modes are not included.";
    } catch (e) {
      errorMsg = e instanceof Error ? e.message : String(e);
    }
  }

  async function handleImportTools() {
    errorMsg = null;
    try {
      const parsed = JSON.parse(importJson) as Record<string, unknown>;
      await importToolsConfig(parsed);
      statusMsg = "Imported portable tools.json settings. Protection modes are never imported.";
    } catch (e) {
      errorMsg = e instanceof Error ? e.message : String(e);
    }
  }
</script>

{#snippet feedback()}
  {#if statusMsg}<div class="text-micro text-ok">{statusMsg}</div>{/if}
  {#if errorMsg}<div class="text-micro text-danger">{errorMsg}</div>{/if}
{/snippet}

{#if part === "presets"}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Workspace Presets</h3>
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
      {#each WORKSPACE_PRESETS as preset (preset.id)}
        {@const active = $interfaceStore.activeProfileId === preset.id}
        <button
          type="button"
          class="text-left p-3 rounded-xl border transition-colors cursor-pointer {active
            ? 'border-accent bg-accent/10'
            : 'border-edge bg-background/40 hover:border-border'}"
          onclick={() => void applyPreset(preset.id)}
        >
          <div class="flex items-center justify-between gap-1 text-xs font-semibold text-textPrimary">
            <span>{preset.name}</span>
            {#if active}<Check size={12} class="text-accent" />{/if}
          </div>
          <p class="text-micro text-textMuted mt-1 leading-snug">{preset.summary}</p>
        </button>
      {/each}
    </div>
    {@render feedback()}
  </section>
{:else if part === "saved"}
  <section class="gp-card p-4 flex flex-col gap-3" data-saved-profiles>
    <h3 class="gp-label">Saved Profiles</h3>
    {#if $interfaceStore.savedProfiles.length === 0}
      <p class="text-micro text-textMuted">
        No saved profiles yet. Import a <span class="font-mono">waylode-profile/1</span> JSON profile below to save and switch between workspace setups.
      </p>
    {:else}
      <div class="flex flex-col gap-2">
        {#each $interfaceStore.savedProfiles as profile (profile.id)}
          {@const active = $interfaceStore.activeProfileId === profile.id}
          {@const savedDate = formatSavedDate(profile.createdAt)}
          <div
            class="px-3 py-2.5 rounded-xl border flex items-center justify-between gap-4 {active
              ? 'border-accent bg-accent/10'
              : 'border-edge bg-background/40'}"
            data-saved-profile={profile.id}
          >
            <div class="min-w-0">
              <div class="flex flex-wrap items-center gap-2">
                <span class="text-xs font-semibold text-textPrimary truncate">{profile.name}</span>
                {#if savedDate}
                  <span class="text-micro text-textMuted">· Saved {savedDate}</span>
                {/if}
                {#if active}
                  <span class="inline-flex items-center gap-1 px-2 py-0.5 rounded-full border border-accent bg-accent/10 text-accent text-micro font-medium">
                    <Check size={11} />
                    <span>Active</span>
                  </span>
                {/if}
              </div>
              <p class="text-micro text-textMuted mt-0.5">{summarizeSavedProfile(profile)}</p>
            </div>
            <div class="flex items-center gap-2 shrink-0">
              {#if !active}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  onclick={() => void applySavedProfile(profile)}
                >
                  Apply
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                aria-label="Delete {profile.name}"
                onclick={() => deleteSavedProfile(profile)}
              >
                <Trash2 size={12} />
                <span>Delete</span>
              </button>
            </div>
          </div>
        {/each}
      </div>
    {/if}
    {@render feedback()}
  </section>
{:else}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Portable Profile Export &amp; Import</h3>
    <div class="flex flex-wrap items-center gap-2">
      <input
        type="text"
        bind:value={profileName}
        placeholder="Profile name"
        class="gp-field text-xs w-44"
        data-size="sm"
      />
      <button type="button" class="gp-btn" data-size="sm" onclick={exportProfile}>
        <Download size={12} />
        <span>Export UI Profile</span>
      </button>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleExportTools()}>
        <Download size={12} />
        <span>Export tools.json</span>
      </button>
    </div>

    {#if exportedJson}
      <textarea
        readonly
        value={exportedJson}
        rows={6}
        class="w-full rounded-lg border border-edge bg-background/60 p-2 font-mono text-micro text-textPrimary"
      ></textarea>
    {/if}

    <textarea
      bind:value={importJson}
      rows={4}
      placeholder="Paste waylode-profile/1 or waylode-tools-export/1 JSON to import…"
      class="w-full rounded-lg border border-edge bg-background/60 p-2 font-mono text-micro text-textPrimary"
    ></textarea>
    <div class="flex items-center gap-2">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={!importJson.trim()}
        onclick={() => void importProfile()}
      >
        <Upload size={12} />
        <span>Import UI Profile</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={!importJson.trim()}
        onclick={() => void handleImportTools()}
      >
        <Upload size={12} />
        <span>Import tools.json</span>
      </button>
    </div>
    {@render feedback()}
  </section>
{/if}
