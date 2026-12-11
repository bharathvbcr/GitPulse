<script lang="ts">
  import { Check, Copy, Download, Upload } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { WORKSPACE_PRESETS } from "../../settings/profiles";
  import {
    exportWorkspaceBundle,
    importUnifiedWorkspaceJson,
  } from "../../settings/configPortability";
  import { exportToolsConfig, importToolsConfig } from "../../mods/modStore";
  import { copyText } from "../../desktop/clipboard";

  /**
   * Which card to draw. Settings stamps each card as its own catalog row (one
   * pill each); a card's status and error lines are its own.
   */
  let { part }: { part: "presets" | "portable" } = $props();

  let profileName = $state("My Workspace");
  let exportedJson = $state("");
  let exportedFilename = $state("waylode-workspace.json");
  let exportedKind = $state<"workspace" | "tools" | null>(null);
  let exportSeq = 0;
  let exportCopied = $state(false);
  let importJson = $state("");
  let importing = $state(false);
  let statusMsg = $state<string | null>(null);
  let errorMsg = $state<string | null>(null);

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

  function buildWorkspaceJson(): string {
    const doc = exportWorkspaceBundle(profileName, $featureStore.disabled);
    return JSON.stringify(doc, null, 2);
  }

  function exportWorkspace() {
    exportSeq += 1;
    exportedJson = buildWorkspaceJson();
    exportedFilename = "waylode-workspace.json";
    exportedKind = "workspace";
    statusMsg =
      "Exported unified waylode-profile/1 workspace JSON (UI profile, keybindings, editor, notifications, and terminal recipes).";
    errorMsg = null;
  }

  function resolveExportPayload(): { payload: string; filename: string } {
    if (exportedKind === "tools" && exportedJson) {
      return { payload: exportedJson, filename: exportedFilename };
    }
    exportSeq += 1;
    const payload = buildWorkspaceJson();
    exportedJson = payload;
    exportedFilename = "waylode-workspace.json";
    exportedKind = "workspace";
    return { payload, filename: exportedFilename };
  }

  async function handleCopyJson() {
    errorMsg = null;
    const { payload } = resolveExportPayload();
    if (await copyText(payload)) {
      exportCopied = true;
      setTimeout(() => (exportCopied = false), 1800);
    } else {
      errorMsg = "Couldn't copy JSON to the clipboard.";
    }
  }

  function handleDownloadJson() {
    errorMsg = null;
    const { payload, filename } = resolveExportPayload();
    const blob = new Blob([payload], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = filename;
    a.click();
    URL.revokeObjectURL(url);
  }

  async function handleExportTools() {
    const seq = ++exportSeq;
    errorMsg = null;
    try {
      const doc = await exportToolsConfig();
      if (seq !== exportSeq) return;
      exportedJson = JSON.stringify(doc, null, 2);
      exportedFilename = "waylode-tools.json";
      exportedKind = "tools";
      statusMsg =
        "Exported portable tools.json settings. Secrets and protection modes are not included.";
    } catch (e) {
      if (seq !== exportSeq) return;
      errorMsg = e instanceof Error ? e.message : String(e);
    }
  }

  async function handleUnifiedImport() {
    if (importing) return;
    importing = true;
    errorMsg = null;
    statusMsg = null;
    try {
      const result = await importUnifiedWorkspaceJson(importJson, {
        saveDisabledFeatures: (ids) => featureStore.save(ids),
        getFeatureError: () => $featureStore.error,
        getCurrentDisabledFeatures: () => $featureStore.disabled,
        importTools: (payload) => importToolsConfig(payload),
      });
      if (result.ok) {
        statusMsg = result.message;
      } else {
        errorMsg = result.error;
      }
    } finally {
      importing = false;
    }
  }

  async function handleImportFile(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    if (!file || importing) {
      input.value = "";
      return;
    }
    importJson = await file.text();
    await handleUnifiedImport();
    input.value = "";
  }
</script>

{#snippet feedback()}
  {#if statusMsg}<div class="text-micro text-ok" role="status" data-testid="workspace-import-status">{statusMsg}</div>{/if}
  {#if errorMsg}<div class="text-micro text-danger" role="alert" data-testid="workspace-import-error">{errorMsg}</div>{/if}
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
{:else}
  <section class="gp-card p-4 flex flex-col gap-3">
    <div>
      <h3 class="gp-label">Portable Workspace Export &amp; Import</h3>
      <p class="text-micro text-textMuted mt-0.5">
        Export or import your UI profile, keybindings, editor preference, notification routing, and terminal split recipes
        as one JSON file, or export/import portable tools.json.
      </p>
    </div>
    <div class="flex flex-wrap items-center gap-2">
      <input
        type="text"
        bind:value={profileName}
        placeholder="Profile name"
        class="gp-field text-xs w-44"
        data-size="sm"
      />
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="workspace-export-generate"
        onclick={exportWorkspace}
      >
        <Download size={12} />
        <span>Export Workspace</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="workspace-export-copy"
        onclick={() => void handleCopyJson()}
      >
        {#if exportCopied}<Check size={12} class="text-ok" />{:else}<Copy size={12} />{/if}
        <span>{exportCopied ? "Copied JSON" : "Copy JSON"}</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="workspace-export-download"
        onclick={handleDownloadJson}
      >
        <Download size={12} />
        <span>Export file</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="tools-export-generate"
        onclick={() => void handleExportTools()}
      >
        <Download size={12} />
        <span>Export tools.json</span>
      </button>
    </div>

    {#if exportedJson}
      <textarea
        readonly
        value={exportedJson}
        rows={6}
        class="gp-field-multi w-full font-mono text-micro"
      ></textarea>
    {/if}

    <textarea
      bind:value={importJson}
      rows={4}
      placeholder="Paste waylode-profile/1, legacy Waylode config, or waylode-tools-export/1 JSON to import…"
      class="gp-field-multi w-full font-mono text-micro"
      data-testid="workspace-import-textarea"
    ></textarea>
    <div class="flex flex-wrap items-center gap-2">
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={!importJson.trim() || importing}
        data-testid="workspace-import-apply"
        onclick={() => void handleUnifiedImport()}
      >
        <Upload size={12} />
        <span>Import JSON</span>
      </button>
      <label class="gp-btn cursor-pointer" data-size="sm">
        <span>Load .json file…</span>
        <input
          type="file"
          accept="application/json,.json"
          class="sr-only"
          data-testid="workspace-import-file"
          onchange={(e) => void handleImportFile(e)}
        />
      </label>
    </div>
    {@render feedback()}
  </section>
{/if}
