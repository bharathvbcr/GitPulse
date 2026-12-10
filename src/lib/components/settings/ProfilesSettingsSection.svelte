<script lang="ts">
  import { BookmarkPlus, Check, Download, Pin, PinOff, Trash2, Upload } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { repoStore } from "../../stores/repoStore";
  import { displayName } from "../../repos/paths";
  import {
    PROFILE_SCHEMA_ID,
    WORKSPACE_PRESETS,
    buildSavedProfile,
    describeProfileGeometry,
    exportProfileDocument,
    validateProfileImport,
  } from "../../settings/profiles";
  import { layoutCoordinator } from "../../settings/layoutCoordinator";
  import { exportToolsConfig, importToolsConfig } from "../../mods/modStore";

  /**
   * Which card to draw. Settings stamps each card as its own catalog row (one
   * pill each); a card's status and error lines are its own.
   */
  let { part }: { part: "presets" | "portable" } = $props();

  let profileName = $state("My Workspace");
  let newSavedName = $state("");
  let exportedJson = $state("");
  let importJson = $state("");
  let statusMsg = $state<string | null>(null);
  let errorMsg = $state<string | null>(null);

  const activeTab = $derived(
    $repoStore.activeTabId && $repoStore.currentPath
      ? { id: $repoStore.activeTabId, label: displayName($repoStore.currentPath) }
      : null,
  );
  const pinnedProfileId = $derived($layoutCoordinator.pinnedProfileId);

  /** The feature store's own refusal, or a fallback when it gave none. */
  function featureFailure(): string {
    return $featureStore.error ?? "Feature settings could not be saved.";
  }

  async function applyPreset(id: string) {
    const preset = WORKSPACE_PRESETS.find((p) => p.id === id);
    if (!preset) return;
    statusMsg = null;
    errorMsg = null;
    const res = await layoutCoordinator.applyProfileGlobally(preset.id);
    if (!res.ok) {
      errorMsg = `"${preset.name}" was not applied: ${res.error ?? featureFailure()}`;
      return;
    }
    statusMsg = `Applied "${preset.name}" preset globally.`;
  }

  function togglePin(id: string, name: string) {
    if (!activeTab) return;
    statusMsg = null;
    errorMsg = null;
    if (pinnedProfileId === id) {
      layoutCoordinator.pinProfileToActiveRepo(null);
      statusMsg = `Unpinned "${name}" from ${activeTab.label}.`;
    } else {
      layoutCoordinator.pinProfileToActiveRepo(id);
      statusMsg = `Pinned "${name}" layout to ${activeTab.label}.`;
    }
  }

  function saveCurrentProfile() {
    statusMsg = null;
    errorMsg = null;
    const name = newSavedName.trim();
    if (!name) {
      errorMsg = "Enter a name for the profile first.";
      return;
    }
    const id = `saved-${Date.now()}`;
    const saved = buildSavedProfile($interfaceStore, id, name, $featureStore.disabled);
    interfaceStore.saveProfile(saved);
    newSavedName = "";
    statusMsg = `Saved "${saved.name}" to your profiles.`;
  }

  async function applySavedProfile(id: string, name: string) {
    statusMsg = null;
    errorMsg = null;
    const res = await layoutCoordinator.applyProfileGlobally(id);
    if (!res.ok) {
      errorMsg = `"${name}" was not applied: ${res.error ?? featureFailure()}`;
      return;
    }
    statusMsg = `Applied "${name}" globally.`;
  }

  function deleteSavedProfile(id: string, name: string) {
    statusMsg = null;
    errorMsg = null;
    layoutCoordinator.deleteSavedProfile(id);
    statusMsg = `Deleted "${name}" and cleared any repository pins.`;
  }

  function savedGeometryPills(payload: Record<string, unknown>, name: string): string[] {
    const validated = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      name,
      settings: payload,
    });
    if (!validated.ok) return [];
    return describeProfileGeometry(validated.patch);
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
  <div class="flex flex-col gap-4">
    <section class="gp-card p-4 flex flex-col gap-3">
      <div class="flex items-center justify-between gap-2">
        <h3 class="gp-label">Workspace Presets</h3>
        {#if activeTab && pinnedProfileId}
          <span class="text-micro text-accent font-medium">
            Pinned on {activeTab.label}: {$layoutCoordinator.pinnedProfileName}
          </span>
        {/if}
      </div>
      <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
        {#each WORKSPACE_PRESETS as preset (preset.id)}
          {@const active = $interfaceStore.activeProfileId === preset.id}
          {@const pinned = pinnedProfileId === preset.id}
          <div
            class="p-3 rounded-xl border transition-colors flex flex-col justify-between gap-2 {active ||
            pinned
              ? 'border-accent bg-accent/10'
              : 'border-edge bg-background/40 hover:border-border'}"
          >
            <div>
              <div class="flex items-center justify-between gap-1 text-xs font-semibold text-textPrimary">
                <span>{preset.name}</span>
                {#if active}<Check size={12} class="text-accent" />{/if}
              </div>
              <p class="text-micro text-textMuted mt-1 leading-snug">{preset.summary}</p>
              <div class="flex flex-wrap gap-1 mt-2">
                {#each describeProfileGeometry(preset.prefsPatch) as pill (pill)}
                  <span class="px-1.5 py-0.5 rounded bg-background/70 border border-edge text-micro text-textMuted">
                    {pill}
                  </span>
                {/each}
              </div>
            </div>
            <div class="flex flex-wrap items-center gap-1.5 pt-1">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="preset-apply-{preset.id}"
                onclick={() => void applyPreset(preset.id)}
              >
                Apply globally
              </button>
              {#if activeTab}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="preset-pin-{preset.id}"
                  onclick={() => togglePin(preset.id, preset.name)}
                >
                  {#if pinned}
                    <PinOff size={11} />
                    <span>Unpin</span>
                  {:else}
                    <Pin size={11} />
                    <span>Pin to repository</span>
                  {/if}
                </button>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    </section>

    <section class="gp-card p-4 flex flex-col gap-3" data-testid="saved-profiles-shelf">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 class="gp-label">Saved Profiles</h3>
          <p class="text-micro text-textMuted mt-0.5">
            Save the current layout geometry and preferences as a reusable profile for the header
            switcher and Command Palette.
          </p>
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-2">
        <input
          type="text"
          bind:value={newSavedName}
          placeholder="New profile name (e.g. Docs Review)…"
          aria-label="New profile name"
          data-testid="saved-profile-name-input"
          class="gp-field text-xs flex-1 min-w-44"
          data-size="sm"
          onkeydown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              saveCurrentProfile();
            }
          }}
        />
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="saved-profile-create-btn"
          disabled={!newSavedName.trim()}
          onclick={saveCurrentProfile}
        >
          <BookmarkPlus size={12} />
          <span>Save Current Workspace</span>
        </button>
      </div>

      {#if $interfaceStore.savedProfiles.length === 0}
        <p class="text-micro text-textMuted py-2" data-testid="saved-profiles-empty">
          No saved profiles yet. Save your current layout above or import a profile JSON below.
        </p>
      {:else}
        <div class="flex flex-col gap-2" data-testid="saved-profiles-list">
          {#each $interfaceStore.savedProfiles as profile (profile.id)}
            {@const isGlobalActive = $interfaceStore.activeProfileId === profile.id}
            {@const isPinned = pinnedProfileId === profile.id}
            {@const pills = savedGeometryPills(profile.payload, profile.name)}
            <div
              class="rounded-xl border p-3 flex flex-col gap-2 {isGlobalActive || isPinned
                ? 'border-accent bg-accent/10'
                : 'border-edge bg-background/40'}"
              data-testid="saved-profile-card-{profile.id}"
            >
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-2 min-w-0">
                  <span class="text-xs font-semibold text-textPrimary truncate">{profile.name}</span>
                  {#if isGlobalActive}
                    <span class="text-micro text-accent font-medium">Global</span>
                  {/if}
                  {#if isPinned && activeTab}
                    <span class="text-micro text-accent font-medium">
                      Pinned to {activeTab.label}
                    </span>
                  {/if}
                </div>
                <div class="flex flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="saved-profile-apply-{profile.id}"
                    onclick={() => void applySavedProfile(profile.id, profile.name)}
                  >
                    Apply globally
                  </button>
                  {#if activeTab}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="saved-profile-pin-{profile.id}"
                      onclick={() => togglePin(profile.id, profile.name)}
                    >
                      {#if isPinned}
                        <PinOff size={11} />
                        <span>Unpin</span>
                      {:else}
                        <Pin size={11} />
                        <span>Pin to repository</span>
                      {/if}
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-icon-btn text-textMuted hover:text-danger"
                    data-testid="saved-profile-delete-{profile.id}"
                    title="Delete {profile.name}"
                    aria-label="Delete {profile.name}"
                    onclick={() => deleteSavedProfile(profile.id, profile.name)}
                  >
                    <Trash2 size={13} aria-hidden="true" />
                  </button>
                </div>
              </div>
              {#if pills.length > 0}
                <div class="flex flex-wrap gap-1">
                  {#each pills as pill (pill)}
                    <span class="px-1.5 py-0.5 rounded bg-background/70 border border-edge text-micro text-textMuted">
                      {pill}
                    </span>
                  {/each}
                </div>
              {/if}
            </div>
          {/each}
        </div>
      {/if}

      {@render feedback()}
    </section>
  </div>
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
