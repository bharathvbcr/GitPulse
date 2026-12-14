<script lang="ts">
  import {
    Check,
    Download,
    Plus,
    RefreshCw,
    ShieldAlert,
    Trash2,
    Upload,
    X,
  } from "@lucide/svelte";
  import { interfaceStore, type SavedInterfaceProfile } from "../../stores/interfaceStore";
  import { featureStore } from "../../features/featureStore";
  import { layoutStore } from "../../sidebar/layoutStore";
  import { panelModes } from "../../ui/panelMode";
  import { themeStore } from "../../stores/themeStore";
  import { repoStore } from "../../stores/repoStore";
  import {
    layoutEngineStore,
    type PendingLayoutConsent,
  } from "../../layouts/layoutEngineStore";
  import {
    PROFILE_SCHEMA_ID,
    WORKSPACE_PRESETS,
    buildSavedProfile,
    exportProfileDocument,
    validateProfileImport,
    type ProfileExternalState,
  } from "../../settings/profiles";
  import { exportToolsConfig, importToolsConfig } from "../../mods/modStore";
  import LayoutWireframe from "./LayoutWireframe.svelte";

  /**
   * Which card to draw. Settings stamps each card as its own catalog row (one
   * pill each); a card's status and error lines are its own.
   */
  let { part }: { part: "presets" | "portable" | "layouts" } = $props();

  let profileName = $state("My Workspace");
  let showSaveInput = $state(false);
  let newSavedName = $state("");
  let exportedJson = $state("");
  let importJson = $state("");
  let statusMsg = $state<string | null>(null);
  let errorMsg = $state<string | null>(null);

  const currentRepoPath = $derived($repoStore.currentPath ?? null);

  $effect(() => {
    if (part === "layouts") {
      void layoutEngineStore.refresh(currentRepoPath);
    }
  });

  /** The feature store's own refusal, or a fallback when it gave none. */
  function featureFailure(): string {
    return $featureStore.error ?? "Feature settings could not be saved.";
  }

  const repoLayouts = $derived($layoutEngineStore.repoPreview?.layouts ?? []);
  const totalLayoutCount = $derived($layoutEngineStore.userLayouts.length + repoLayouts.length);

  function currentExternalState(): ProfileExternalState {
    return {
      sidebarWidth: $layoutStore.width,
      sidebarCollapsed: $layoutStore.collapsed,
      panelModes: { ...$panelModes },
      themePreference: themeStore.preference(),
      layoutRef: $layoutEngineStore.activeLayoutRef,
    };
  }

  async function applyExternalValidation(res: ReturnType<typeof validateProfileImport>) {
    if (typeof res.sidebarWidth === "number") {
      layoutStore.setWidth(res.sidebarWidth);
    }
    if (typeof res.sidebarCollapsed === "boolean" && res.sidebarCollapsed !== $layoutStore.collapsed) {
      layoutStore.toggleCollapsed();
    }
    if (res.panelModes) {
      panelModes.set("sidebar", res.panelModes.sidebar);
      panelModes.set("dock", res.panelModes.dock);
    }
    if (res.themePreference) {
      themeStore.setPreference(res.themePreference);
    }
    if (res.layoutRef === null) {
      layoutEngineStore.clearActiveLayout();
    } else if (res.layoutRef) {
      await layoutEngineStore.applyLayout(
        res.layoutRef.source,
        res.layoutRef.name,
        $repoStore.currentPath ?? null,
      );
    }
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

  function saveCurrentProfile() {
    errorMsg = null;
    const trimmed = newSavedName.trim() || `Workspace ${$interfaceStore.savedProfiles.length + 1}`;
    const saved = buildSavedProfile(
      $interfaceStore,
      `saved-${Date.now()}`,
      trimmed,
      $featureStore.disabled,
      currentExternalState(),
    );
    interfaceStore.saveProfile(saved);
    newSavedName = "";
    showSaveInput = false;
    statusMsg = `Saved "${saved.name}" profile.`;
  }

  async function applySavedProfile(profile: SavedInterfaceProfile) {
    statusMsg = null;
    errorMsg = null;
    const res = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      name: profile.name,
      settings: profile.payload,
    });
    if (!res.ok) {
      errorMsg = res.errors.join("; ");
      return;
    }
    if (res.disabledFeatures !== null && !(await featureStore.save(res.disabledFeatures))) {
      errorMsg = `"${profile.name}" was not applied: ${featureFailure()}`;
      return;
    }
    interfaceStore.applySettingsPatch({ ...res.patch, activeProfileId: profile.id });
    await applyExternalValidation(res);
    statusMsg = `Applied "${profile.name}" profile.`;
  }

  function deleteSavedProfile(profile: SavedInterfaceProfile) {
    interfaceStore.deleteProfile(profile.id);
    statusMsg = `Deleted "${profile.name}" profile.`;
    errorMsg = null;
  }

  function exportProfile() {
    const doc = exportProfileDocument(
      $interfaceStore,
      profileName,
      $featureStore.disabled,
      currentExternalState(),
    );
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
      await applyExternalValidation(res);
      interfaceStore.saveProfile(
        buildSavedProfile(
          $interfaceStore,
          `import-${Date.now()}`,
          res.name,
          $featureStore.disabled,
          currentExternalState(),
        ),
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

  async function handleApplyLayout(source: "user" | "repo", layoutName: string) {
    statusMsg = null;
    errorMsg = null;
    const res = await layoutEngineStore.applyLayout(
      source,
      layoutName,
      $repoStore.currentPath ?? null,
    );
    if (!res) {
      errorMsg = $layoutEngineStore.error ?? `Failed to apply "${layoutName}".`;
      return;
    }
    if (
      res.verdict.status === "allowed_structural" ||
      res.verdict.status === "allowed_approved"
    ) {
      statusMsg = `Applied split layout "${res.layout.name}".`;
    } else if (res.verdict.status === "refused_by_gate") {
      errorMsg = `Layout pane "${res.verdict.pane_id}" refused by Manvi gate: ${res.verdict.reason}`;
    }
  }

  async function handleReviewRepoLayout(layoutName: string) {
    statusMsg = null;
    errorMsg = null;
    const repoPath = $repoStore.currentPath;
    if (!repoPath) {
      errorMsg = "Open a repository first to review .gitpulse/layouts.json.";
      return;
    }
    await layoutEngineStore.openConsentPreview(repoPath, layoutName);
  }

  async function handleApprovePending(pending: PendingLayoutConsent) {
    statusMsg = null;
    errorMsg = null;
    const res = await layoutEngineStore.approveAndApplyPending();
    if (!res) {
      errorMsg = $layoutEngineStore.error ?? `Could not approve "${pending.layoutName}".`;
      return;
    }
    if (
      res.verdict.status === "allowed_structural" ||
      res.verdict.status === "allowed_approved"
    ) {
      statusMsg = `Approved and applied "${res.layout.name}".`;
    } else if (res.verdict.status === "refused_by_gate") {
      errorMsg = `Layout pane "${res.verdict.pane_id}" refused by Manvi gate: ${res.verdict.reason}`;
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

    <section class="gp-card p-4 flex flex-col gap-3" data-purpose="saved-profiles-card">
      <div class="flex items-center justify-between gap-2">
        <h3 class="gp-label">Saved Profiles</h3>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => (showSaveInput = !showSaveInput)}
        >
          <Plus size={12} />
          <span>Save Current</span>
        </button>
      </div>

      {#if showSaveInput}
        <div class="flex flex-wrap items-center gap-2 p-2.5 rounded-xl border border-edge bg-background/50">
          <input
            type="text"
            bind:value={newSavedName}
            placeholder="Profile name (e.g. Deep Review)"
            class="gp-field text-xs flex-1 min-w-40"
            data-size="sm"
            onkeydown={(e) => {
              if (e.key === "Enter") saveCurrentProfile();
            }}
          />
          <button type="button" class="gp-btn" data-size="sm" data-tone="accent" onclick={saveCurrentProfile}>
            Save
          </button>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => (showSaveInput = false)}>
            Cancel
          </button>
        </div>
      {/if}

      {#if $interfaceStore.savedProfiles.length === 0}
        <p class="text-micro text-textMuted">
          No saved profiles yet. Save your current workspace geometry, theme, features, and split layout for one-click switching.
        </p>
      {:else}
        <div class="flex flex-col gap-2">
          {#each $interfaceStore.savedProfiles as profile (profile.id)}
            {@const active = $interfaceStore.activeProfileId === profile.id}
            <div
              class="flex items-center justify-between gap-2 px-3.5 py-2.5 rounded-xl border transition-colors {active
                ? 'border-accent bg-accent/10'
                : 'border-edge bg-background/40'}"
            >
              <div class="flex items-center gap-2.5 min-w-0">
                <span
                  aria-hidden="true"
                  class="w-2 h-2 rounded-full shrink-0 {active ? 'bg-accent' : 'bg-edge'}"
                ></span>
                <span class="text-xs font-semibold text-textPrimary truncate">{profile.name}</span>
                {#if active}
                  <span class="px-2 py-0.5 text-micro font-medium text-accent bg-accent/15 rounded-full">
                    Active
                  </span>
                {/if}
              </div>
              <div class="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="xs"
                  onclick={() => void applySavedProfile(profile)}
                >
                  Apply
                </button>
                <button
                  type="button"
                  class="gp-btn text-textMuted hover:text-danger"
                  data-size="xs"
                  aria-label="Delete {profile.name} profile"
                  onclick={() => deleteSavedProfile(profile)}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </section>
  </div>
{:else if part === "layouts"}
  <section class="gp-card p-4 flex flex-col gap-3" data-purpose="declarative-split-layouts-card">
    <div class="flex items-center justify-between gap-2">
      <div>
        <h3 class="gp-label">Declarative Split Layouts</h3>
        <p class="text-micro text-textMuted mt-0.5">
          User layouts from JSON files in <code>~/.config/waylode/layouts/</code> and repository layouts from <code>.gitpulse/layouts.json</code>.
        </p>
      </div>
      <div class="flex items-center gap-1.5 shrink-0">
        {#if $layoutEngineStore.activeLayout}
          <button
            type="button"
            class="gp-btn"
            data-size="xs"
            onclick={() => layoutEngineStore.clearActiveLayout()}
          >
            <X size={12} />
            <span>Exit Active</span>
          </button>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-size="xs"
          disabled={$layoutEngineStore.loading}
          onclick={() => void layoutEngineStore.refresh($repoStore.currentPath ?? null)}
        >
          <RefreshCw size={12} />
          <span>Refresh</span>
        </button>
      </div>
    </div>

    {#if totalLayoutCount === 0}
      <div class="rounded-xl border border-edge bg-background/40 p-4 text-micro text-textMuted">
        No declarative split layouts discovered yet. Add a <code>waylode-layout/1</code> JSON file under
        <code>~/.config/waylode/layouts/</code> or commit <code>.gitpulse/layouts.json</code> in your repository.
      </div>
    {:else}
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        {#each $layoutEngineStore.userLayouts as entry (entry.file)}
          {@const isActive =
            $layoutEngineStore.activeLayoutRef?.source === "user" &&
            $layoutEngineStore.activeLayoutRef?.name === entry.layout.name}
          <div
            class="rounded-xl border p-3.5 flex flex-col justify-between gap-3 {isActive
              ? 'border-accent bg-accent/5'
              : 'border-edge bg-background/40'}"
          >
            <div>
              <div class="mb-2">
                <div class="text-xs font-semibold text-textPrimary">{entry.layout.name}</div>
                <div class="text-micro text-textMuted">User layout · {entry.file}</div>
              </div>
              <div class="h-16 rounded-lg border border-edge bg-background/60 p-1.5 flex">
                <LayoutWireframe node={entry.layout.root} />
              </div>
            </div>
            <div class="flex items-center justify-between gap-2 pt-1">
              <span class="inline-flex items-center gap-1.5 text-micro font-medium text-ok bg-ok/10 border border-edge px-2 py-0.5 rounded-full">
                <span aria-hidden="true" class="w-1.5 h-1.5 rounded-full bg-ok"></span>
                {entry.has_executable ? "User · Manvi gated" : "Structural · Ready"}
              </span>
              <button
                type="button"
                class="gp-btn"
                data-size="xs"
                onclick={() => void handleApplyLayout("user", entry.layout.name)}
              >
                {isActive ? "Active" : "Apply Layout"}
              </button>
            </div>
          </div>
        {/each}

        {#each repoLayouts as doc (doc.name)}
          {@const preview = $layoutEngineStore.repoPreview}
          {@const needsApproval = Boolean(preview?.has_executable && !preview?.approved)}
          {@const isActive =
            $layoutEngineStore.activeLayoutRef?.source === "repo" &&
            $layoutEngineStore.activeLayoutRef?.name === doc.name}
          <div
            class="rounded-xl border p-3.5 flex flex-col justify-between gap-3 {isActive
              ? 'border-accent bg-accent/5'
              : 'border-edge bg-background/40'}"
          >
            <div>
              <div class="mb-2">
                <div class="text-xs font-semibold text-textPrimary">{doc.name}</div>
                <div class="text-micro text-textMuted">Repository layout from .gitpulse/layouts.json</div>
              </div>
              <div class="h-16 rounded-lg border border-edge bg-background/60 p-1.5 flex">
                <LayoutWireframe node={doc.root} />
              </div>
            </div>
            <div class="flex items-center justify-between gap-2 pt-1">
              {#if needsApproval}
                <span class="inline-flex items-center gap-1.5 text-micro font-medium text-warn bg-warn/10 border border-edge px-2 py-0.5 rounded-full">
                  <span aria-hidden="true" class="w-1.5 h-1.5 rounded-full bg-warn"></span>
                  Approval required
                </span>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="xs"
                  onclick={() => void handleReviewRepoLayout(doc.name)}
                >
                  Review &amp; Approve
                </button>
              {:else}
                <span class="inline-flex items-center gap-1.5 text-micro font-medium text-ok bg-ok/10 border border-edge px-2 py-0.5 rounded-full">
                  <span aria-hidden="true" class="w-1.5 h-1.5 rounded-full bg-ok"></span>
                  {preview?.has_executable ? "Approved · Ready" : "Structural · Ready"}
                </span>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="xs"
                  onclick={() => void handleApplyLayout("repo", doc.name)}
                >
                  {isActive ? "Active" : "Apply Layout"}
                </button>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    {/if}

    {#if $layoutEngineStore.pendingConsent}
      {@const pending = $layoutEngineStore.pendingConsent}
      <div
        class="rounded-xl border border-edge bg-surface p-4 flex flex-col gap-3"
        role="dialog"
        aria-label="Approve executable repository layout"
        data-purpose="layout-consent-dialog"
      >
        <div class="flex items-start justify-between gap-2">
          <div class="flex items-center gap-2">
            <ShieldAlert size={16} class="text-warn shrink-0" />
            <div>
              <h4 class="text-xs font-semibold text-textPrimary">
                Review &amp; Approve "{pending.layoutName}"
              </h4>
              <p class="text-micro text-textMuted">{pending.reason}</p>
            </div>
          </div>
          <button
            type="button"
            class="gp-btn"
            data-size="xs"
            aria-label="Close consent dialog"
            onclick={() => layoutEngineStore.dismissConsent()}
          >
            <X size={12} />
          </button>
        </div>

        <div class="text-micro text-textMuted flex flex-col gap-1">
          <div>
            <span class="font-medium text-textPrimary">File:</span>
            <code class="font-mono ml-1">{pending.file}</code>
          </div>
          <div class="break-all">
            <span class="font-medium text-textPrimary">SHA-256:</span>
            <code class="font-mono ml-1">{pending.sha256}</code>
          </div>
        </div>

        {#if pending.actions.length > 0}
          <div class="flex flex-col gap-1.5">
            <div class="text-micro font-medium text-textPrimary">Executable pane actions</div>
            {#each pending.actions as action (action.pane_id)}
              <div class="rounded-lg border border-edge bg-background/60 px-2.5 py-1.5 font-mono text-micro text-textPrimary">
                <span class="text-textMuted">[{action.pane_id}]</span>
                {#if action.agent}
                  <span class="ml-1">agent={action.agent}</span>
                {/if}
                {#if action.argv.length > 0}
                  <span class="ml-1">argv={JSON.stringify(action.argv)}</span>
                {/if}
              </div>
            {/each}
          </div>
        {/if}

        <div class="flex flex-col gap-1">
          <div class="text-micro font-medium text-textPrimary">Exact file bytes</div>
          <pre class="max-h-40 overflow-auto rounded-lg border border-edge bg-background/60 p-2 font-mono text-micro text-textPrimary">{pending.content}</pre>
        </div>

        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => layoutEngineStore.dismissConsent()}
          >
            Cancel
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-tone="accent"
            onclick={() => void handleApprovePending(pending)}
          >
            Approve &amp; Apply
          </button>
        </div>
      </div>
    {/if}

    {#if $layoutEngineStore.error}
      <div class="text-micro text-danger">{$layoutEngineStore.error}</div>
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
