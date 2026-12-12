<script lang="ts">
  import { get } from "svelte/store";
  import { Download, Upload, Check } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS } from "../../settings/profiles";
  import { exportToolsConfig, importToolsConfig } from "../../mods/modStore";
  import {
    createProfilesSettingsController,
    profilesBusy,
  } from "./profilesSettingsController";

  /**
   * Which card to draw. Settings stamps each card as its own catalog row (one
   * pill each); a card's status and error lines are its own.
   */
  let { part }: { part: "presets" | "portable" } = $props();

  let profileName = $state("My Workspace");
  let exportedJson = $state("");
  let importJson = $state("");
  let statusMsg = $state<string | null>(null);
  let errorMsg = $state<string | null>(null);

  const actions = createProfilesSettingsController({
    busyStore: profilesBusy,
    featureStore: {
      getState: () => get(featureStore),
      save: (disabled) => featureStore.save(disabled),
    },
    interfaceStore: {
      getPrefs: () => get(interfaceStore),
      applySettingsPatch: (patch) => interfaceStore.applySettingsPatch(patch),
      saveProfile: (profile) => interfaceStore.saveProfile(profile),
    },
    toolsConfig: {
      exportToolsConfig,
      importToolsConfig,
    },
    state: {
      setExportedJson: (value) => {
        exportedJson = value;
      },
      setStatus: (value) => {
        statusMsg = value;
      },
      setError: (value) => {
        errorMsg = value;
      },
    },
  });

  function applyPreset(id: string) {
    return actions.applyPreset(id);
  }

  function exportProfile() {
    actions.exportProfile(profileName);
  }

  function importProfile() {
    return actions.importProfile(importJson);
  }

  function handleExportTools() {
    return actions.handleExportTools();
  }

  function handleImportTools() {
    return actions.handleImportTools(importJson);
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
          disabled={$profilesBusy}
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
      <button type="button" class="gp-btn" data-size="sm" disabled={$profilesBusy} onclick={exportProfile}>
        <Download size={12} />
        <span>Export UI Profile</span>
      </button>
      <button type="button" class="gp-btn" data-size="sm" disabled={$profilesBusy} onclick={() => void handleExportTools()}>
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
        disabled={$profilesBusy || !importJson.trim()}
        onclick={() => void importProfile()}
      >
        <Upload size={12} />
        <span>Import UI Profile</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={$profilesBusy || !importJson.trim()}
        onclick={() => void handleImportTools()}
      >
        <Upload size={12} />
        <span>Import tools.json</span>
      </button>
    </div>
    {@render feedback()}
  </section>
{/if}
