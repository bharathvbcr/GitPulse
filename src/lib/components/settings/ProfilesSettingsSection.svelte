<script lang="ts">
  import { BookmarkPlus, Check, Download, Play, Trash, Upload } from "@lucide/svelte";
  import { interfaceStore, type SavedInterfaceProfile } from "../../stores/interfaceStore";
  import { themeStore } from "../../stores/themeStore";
  import { layoutStore } from "../../sidebar/layoutStore";
  import { panelModes } from "../../ui/panelMode";
  import { featureStore } from "../../features/featureStore";
  import {
    PROFILE_SCHEMA_ID,
    WORKSPACE_PRESETS,
    applyProfileKeymapOverrides,
    buildSavedProfile,
    describeLayoutErgonomics,
    exportProfileDocument,
    validateProfileImport,
    type ProfileDocument,
  } from "../../settings/profiles";
  import { applySavedProfile, applyWorkspacePreset } from "../../settings/applyWorkspacePreset";
  import { hostPlatform } from "../../stores/platformStore";
  import { exportToolsConfig, importToolsConfig } from "../../mods/modStore";
  import { formatError } from "../../ui/formatError";
  import ErrorNotice from "../ErrorNotice.svelte";
  import FormField from "../FormField.svelte";

  /**
   * Which card to draw. Settings stamps each card as its own catalog row (one
   * pill each); a card's status and error lines are its own.
   */
  let { part }: { part: "presets" | "portable" } = $props();

  let profileName = $state("My Workspace");
  let exportedJson = $state("");
  let importJson = $state("");
  let busy = $state(false);
  let statusMsg = $state<string | null>(null);
  let errorMsg = $state<string | null>(null);

  /** The feature store's own refusal, or a fallback when it gave none. */
  function featureFailure(): string {
    return $featureStore.error ?? "Feature settings could not be saved.";
  }

  async function applyPreset(id: string) {
    if (busy) return;
    busy = true;
    statusMsg = null;
    errorMsg = null;
    try {
      const res = await applyWorkspacePreset(id);
      if (!res.ok) {
        errorMsg = res.error ?? "Preset could not be applied.";
        return;
      }
      statusMsg = `Applied "${res.name}" preset.`;
    } catch (e) {
      errorMsg = formatError(e, "settings:profiles");
    } finally {
      busy = false;
    }
  }

  function saveCurrentProfile() {
    errorMsg = null;
    const trimmed = profileName.trim() || "Custom Profile";
    const id = `profile-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
    const saved = buildSavedProfile($interfaceStore, id, trimmed, $featureStore.disabled, currentCrossStoreSnapshot());
    interfaceStore.saveProfile(saved);
    statusMsg = `Saved "${saved.name}" to your Saved Profiles shelf.`;
  }

  async function applyProfile(profile: SavedInterfaceProfile) {
    statusMsg = null;
    errorMsg = null;
    const res = await applySavedProfile(profile);
    if (!res.ok) {
      errorMsg = res.error ?? `"${profile.name}" could not be applied.`;
      return;
    }
    statusMsg =
      res.skippedFields.length > 0
        ? `Applied "${res.name}" (skipped ${res.skippedFields.join(", ")}).`
        : `Applied saved profile "${res.name}".`;
  }

  function exportSavedProfile(profile: SavedInterfaceProfile) {
    const doc: ProfileDocument = {
      schema: PROFILE_SCHEMA_ID,
      name: profile.name,
      exportedAt: profile.createdAt || Date.now(),
      settings: { ...profile.payload },
    };
    exportedJson = JSON.stringify(doc, null, 2);
    statusMsg = `Exported "${profile.name}" as waylode-profile/1 JSON below.`;
    errorMsg = null;
  }

  function deleteSavedProfile(profile: SavedInterfaceProfile) {
    interfaceStore.deleteProfile(profile.id);
    statusMsg = `Deleted saved profile "${profile.name}".`;
    errorMsg = null;
  }

  function currentCrossStoreSnapshot() {
    return {
      themePreference: themeStore.preference(),
      sidebarLayout: $layoutStore,
      panelModes: $panelModes,
    };
  }

  function exportProfile() {
    const doc = exportProfileDocument(
      $interfaceStore,
      profileName,
      $featureStore.disabled,
      currentCrossStoreSnapshot(),
      $hostPlatform.os,
    );
    exportedJson = JSON.stringify(doc, null, 2);
    statusMsg = "Exported allow-listed waylode-profile/1 JSON below.";
    errorMsg = null;
  }

  function parseImportJson(): { ok: true; value: unknown } | { ok: false; error: string } {
    try {
      return { ok: true, value: JSON.parse(importJson) };
    } catch (e) {
      return {
        ok: false,
        error: e instanceof SyntaxError ? `Invalid JSON: ${e.message}` : formatError(e, "settings:profiles"),
      };
    }
  }

  async function importProfile() {
    if (busy) return;
    busy = true;
    errorMsg = null;
    statusMsg = null;
    try {
      const parsed = parseImportJson();
      if (!parsed.ok) {
        errorMsg = parsed.error;
        return;
      }
      const res = validateProfileImport(parsed.value);
      if (!res.ok) {
        errorMsg = res.errors.join("; ");
        return;
      }
      if (res.disabledFeatures !== null && !(await featureStore.save(res.disabledFeatures))) {
        errorMsg = `"${res.name}" was not imported: ${featureFailure()}`;
        return;
      }
      interfaceStore.applySettingsPatch(res.patch);
      if (res.themePreference !== null) {
        themeStore.setPreference(res.themePreference);
      }
      if (res.sidebarLayout !== null) {
        if (res.sidebarLayout.width !== undefined) {
          layoutStore.setWidth(res.sidebarLayout.width);
        }
        if (res.sidebarLayout.collapsed !== undefined) {
          layoutStore.setCollapsed(res.sidebarLayout.collapsed);
        }
      }
      if (res.panelModes !== null) {
        if (res.panelModes.sidebar !== undefined) {
          panelModes.set("sidebar", res.panelModes.sidebar);
        }
        if (res.panelModes.dock !== undefined) {
          panelModes.set("dock", res.panelModes.dock);
        }
      }
      if (res.patch.keymapOverrides) {
        applyProfileKeymapOverrides(res.patch.keymapOverrides, $hostPlatform.os);
      }
      interfaceStore.saveProfile(
        buildSavedProfile(
          $interfaceStore,
          `import-${Date.now()}`,
          res.name,
          $featureStore.disabled,
          currentCrossStoreSnapshot(),
        ),
      );
      statusMsg =
        res.skippedFields.length > 0
          ? `Imported "${res.name}" (skipped ${res.skippedFields.join(", ")}).`
          : `Imported "${res.name}".`;
    } catch (e) {
      errorMsg = formatError(e, "settings:profiles");
    } finally {
      busy = false;
    }
  }

  async function handleExportTools() {
    if (busy) return;
    busy = true;
    errorMsg = null;
    statusMsg = null;
    try {
      const doc = await exportToolsConfig();
      exportedJson = JSON.stringify(doc, null, 2);
      statusMsg =
        "Exported portable tools.json settings. Secrets and protection modes are not included.";
    } catch (e) {
      errorMsg = formatError(e, "settings:profiles");
    } finally {
      busy = false;
    }
  }

  async function handleImportTools() {
    if (busy) return;
    busy = true;
    errorMsg = null;
    statusMsg = null;
    try {
      const parsed = parseImportJson();
      if (!parsed.ok) {
        errorMsg = parsed.error;
        return;
      }
      await importToolsConfig(parsed.value as Record<string, unknown>);
      statusMsg = "Imported portable tools.json settings. Protection modes are never imported.";
    } catch (e) {
      errorMsg = formatError(e, "settings:profiles");
    } finally {
      busy = false;
    }
  }
</script>

{#snippet feedback()}
  {#if statusMsg}<div class="text-micro text-ok" role="status">{statusMsg}</div>{/if}
  {#if errorMsg}
    <ErrorNotice message={errorMsg} compact onDismiss={() => (errorMsg = null)} testId="profiles-settings-error" />
  {/if}
{/snippet}

{#if part === "presets"}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Workspace Presets</h3>
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
      {#each WORKSPACE_PRESETS as preset (preset.id)}
        {@const active = $interfaceStore.activeProfileId === preset.id}
        {@const badges = describeLayoutErgonomics(preset.prefsPatch)}
        <button
          type="button"
          data-testid="preset-card-{preset.id}"
          class="text-left p-3 rounded-xl border transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed flex flex-col justify-between gap-2 {active
            ? 'border-accent bg-accent/10'
            : 'border-edge bg-background/40 hover:border-border'}"
          disabled={busy}
          onclick={() => void applyPreset(preset.id)}
        >
          <div>
            <div class="flex items-center justify-between gap-1 text-xs font-semibold text-textPrimary">
              <span>{preset.name}</span>
              {#if active}<Check size={12} class="text-accent shrink-0" />{/if}
            </div>
            <p class="text-micro text-textMuted mt-1 leading-snug">{preset.summary}</p>
          </div>
          {#if badges.length > 0}
            <div class="flex flex-wrap gap-1 pt-1">
              {#each badges as badge (badge.id)}
                <span class="text-micro px-1.5 py-0.5 rounded bg-surface/80 border border-edge text-textSecondary">
                  {badge.label}
                </span>
              {/each}
            </div>
          {/if}
        </button>
      {/each}
    </div>
    {@render feedback()}
  </section>
{:else}
  <section class="gp-card p-4 flex flex-col gap-4">
    <div class="flex flex-col gap-2.5" data-testid="saved-profiles-shelf">
      <div class="flex items-center justify-between gap-2">
        <h3 class="gp-label">Saved Profiles</h3>
        <span class="text-micro text-textMuted">{$interfaceStore.savedProfiles.length}/24</span>
      </div>
      <div class="flex flex-wrap items-end gap-2">
        <FormField label="Profile name">
          {#snippet children({ id })}
            <input
              {id}
              type="text"
              bind:value={profileName}
              placeholder="Profile name"
              class="gp-field text-xs w-48"
              data-size="sm"
            />
          {/snippet}
        </FormField>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="save-current-profile-btn"
          onclick={saveCurrentProfile}
        >
          <BookmarkPlus size={12} />
          <span>Save Current Profile</span>
        </button>
      </div>

      {#if $interfaceStore.savedProfiles.length === 0}
        <p class="text-micro text-textMuted">
          No saved profiles yet. Name your current layout above and click Save Current Profile to reuse it anytime.
        </p>
      {:else}
        <div class="flex flex-col gap-2">
          {#each $interfaceStore.savedProfiles as profile (profile.id)}
            {@const active = $interfaceStore.activeProfileId === profile.id}
            {@const badges = describeLayoutErgonomics(profile.payload)}
            <div
              data-testid="saved-profile-{profile.id}"
              class="rounded-xl border p-2.5 flex flex-col gap-2 transition-colors {active
                ? 'border-accent bg-accent/10'
                : 'border-edge bg-background/40'}"
            >
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-1.5 min-w-0">
                  <span class="text-xs font-semibold text-textPrimary truncate">{profile.name}</span>
                  {#if active}
                    <span class="inline-flex items-center gap-0.5 text-micro text-accent font-medium">
                      <Check size={11} />
                      <span>Active</span>
                    </span>
                  {/if}
                </div>
                <div class="flex items-center gap-1.5 shrink-0">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="saved-profile-apply-{profile.id}"
                    onclick={() => void applyProfile(profile)}
                  >
                    <Play size={11} />
                    <span>Apply</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="saved-profile-export-{profile.id}"
                    onclick={() => exportSavedProfile(profile)}
                  >
                    <Download size={11} />
                    <span>Export</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="saved-profile-delete-{profile.id}"
                    aria-label="Delete {profile.name}"
                    onclick={() => deleteSavedProfile(profile)}
                  >
                    <Trash size={11} />
                    <span>Delete</span>
                  </button>
                </div>
              </div>
              {#if badges.length > 0}
                <div class="flex flex-wrap gap-1">
                  {#each badges as badge (badge.id)}
                    <span class="text-micro px-1.5 py-0.5 rounded bg-surface/80 border border-edge text-textSecondary">
                      {badge.label}
                    </span>
                  {/each}
                </div>
              {/if}
            </div>
          {/each}
        </div>
      {/if}
    </div>

    <div class="pt-1 flex flex-col gap-3">
      <h3 class="gp-label">Portable Profile Export &amp; Import</h3>
      <div class="flex flex-wrap items-center gap-2">
        <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={exportProfile}>
          <Download size={12} />
          <span>Export UI Profile</span>
        </button>
        <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void handleExportTools()}>
          <Download size={12} />
          <span>Export tools.json</span>
        </button>
      </div>

      {#if exportedJson}
        <FormField label="Exported profile JSON">
          {#snippet children({ id })}
            <textarea
              {id}
              readonly
              value={exportedJson}
              rows={6}
              class="w-full rounded-lg border border-edge bg-background/60 p-2 font-mono text-micro text-textPrimary"
            ></textarea>
          {/snippet}
        </FormField>
      {/if}

      <FormField label="Import profile JSON">
        {#snippet children({ id })}
          <textarea
            {id}
            bind:value={importJson}
            rows={4}
            placeholder="Paste waylode-profile/1 or waylode-tools-export/1 JSON to import…"
            class="w-full rounded-lg border border-edge bg-background/60 p-2 font-mono text-micro text-textPrimary"
          ></textarea>
        {/snippet}
      </FormField>
      <div class="flex items-center gap-2">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy || !importJson.trim()}
          onclick={() => void importProfile()}
        >
          <Upload size={12} />
          <span>Import UI Profile</span>
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy || !importJson.trim()}
          onclick={() => void handleImportTools()}
        >
          <Upload size={12} />
          <span>Import tools.json</span>
        </button>
      </div>
    </div>
    {@render feedback()}
  </section>
{/if}
