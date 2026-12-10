<script lang="ts">
  import { Download, Upload, Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { themeStore } from "../../stores/themeStore";
  import { layoutStore } from "../../sidebar/layoutStore";
  import { panelModes } from "../../ui/panelMode";
  import { featureStore } from "../../features/featureStore";
  import {
    WORKSPACE_PRESETS,
    buildSavedProfile,
    exportProfileDocument,
    validateProfileImport,
  } from "../../settings/profiles";
  import { exportToolsConfig, importToolsConfig } from "../../mods/modStore";
  import { formatError } from "../../ui/formatError";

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
    const preset = WORKSPACE_PRESETS.find((p) => p.id === id);
    if (!preset) return;
    busy = true;
    statusMsg = null;
    errorMsg = null;
    try {
      // What is turned off is Rust's to store, so it goes first: when it is
      // refused nothing of the preset is applied, and the person is told.
      if (!(await featureStore.save(preset.disabledFeatures))) {
        errorMsg = `"${preset.name}" was not applied: ${featureFailure()}`;
        return;
      }
      interfaceStore.applySettingsPatch(preset.prefsPatch);
      statusMsg = `Applied "${preset.name}" preset.`;
    } catch (e) {
      errorMsg = formatError(e, "profiles");
    } finally {
      busy = false;
    }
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
    );
    exportedJson = JSON.stringify(doc, null, 2);
    statusMsg = "Exported allow-listed waylode-profile/1 JSON below.";
    errorMsg = null;
  }

  async function importProfile() {
    if (busy) return;
    busy = true;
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
      errorMsg = formatError(e, "profiles");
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
      errorMsg = formatError(e, "profiles");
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
      const parsed = JSON.parse(importJson) as Record<string, unknown>;
      await importToolsConfig(parsed);
      statusMsg = "Imported portable tools.json settings. Protection modes are never imported.";
    } catch (e) {
      errorMsg = formatError(e, "profiles");
    } finally {
      busy = false;
    }
  }
</script>

{#snippet feedback()}
  {#if statusMsg}<div class="text-micro text-ok" role="status">{statusMsg}</div>{/if}
  {#if errorMsg}<div class="text-micro text-danger" role="alert">{errorMsg}</div>{/if}
{/snippet}

{#if part === "presets"}
  <section class="gp-card p-4 flex flex-col gap-3">
    <h3 class="gp-label">Workspace Presets</h3>
    <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
      {#each WORKSPACE_PRESETS as preset (preset.id)}
        {@const active = $interfaceStore.activeProfileId === preset.id}
        <button
          type="button"
          class="text-left p-3 rounded-xl border transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed {active
            ? 'border-accent bg-accent/10'
            : 'border-edge bg-background/40 hover:border-border'}"
          disabled={busy}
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
    {@render feedback()}
  </section>
{/if}
