<script lang="ts">
  import {
    AlertTriangle,
    Check,
    Copy,
    Download,
    GitBranch,
    Keyboard,
    RotateCcw,
    Upload,
  } from "@lucide/svelte";
  import { hostPlatform } from "../stores/platformStore";
  import { isMacOS } from "../platform";
  import { featureStore } from "../features/featureStore";
  import { featureReason } from "../features/clamp";
  import { interfaceStore } from "../stores/interfaceStore";
  import {
    KEYMAP_PRESETS,
    chordToDisplayTokens,
    getKeymapPreset,
    presetChordDiff,
    resolveKeymap,
    type BuiltinKeymapPresetId,
    type KeybindingActionId,
    type KeybindingCategory,
  } from "../keyboard/keymap";
  import {
    formatKeyboardEventAsChord,
    validateKeybinding,
  } from "../keyboard/keymapEditing";
  import {
    KEY_ACTION_CATALOG,
    canonicalAction,
    chordToKeyTokens,
    eventToConfigChord,
    keymapStore,
    type KeymapPresetId,
  } from "../stores/keymapStore";
  import {
    exportWaylodeConfig,
    importWaylodeConfig,
    serializeWaylodeConfig,
  } from "../settings/configPortability";
  import { copyText } from "../desktop/clipboard";
  import { formatError } from "../ui/formatError";
  import SettingSegment from "./SettingSegment.svelte";

  let {
    mode = "all",
  }: {
    mode?: "all" | "editor" | "portability";
  } = $props();

  type AppCategoryFilter = "All" | KeybindingCategory;
  let activeCategory = $state<AppCategoryFilter>("All");
  let recordingAppAction = $state<KeybindingActionId | null>(null);
  let appRecordError = $state<string | null>(null);

  const APP_PRESET_OPTIONS: readonly { value: BuiltinKeymapPresetId; label: string; title: string }[] =
    KEYMAP_PRESETS.map((preset) => ({
      value: preset.id,
      label: preset.name,
      title: preset.summary,
    }));

  const APP_CATEGORY_OPTIONS: readonly { value: AppCategoryFilter; label: string }[] = [
    { value: "All", label: "All" },
    { value: "Git", label: "Git" },
    { value: "Navigation", label: "Navigation" },
    { value: "Workspace", label: "Workspace" },
    { value: "Views", label: "Views" },
    { value: "Appearance", label: "Appearance" },
  ];

  const activeAppPresetSpec = $derived(getKeymapPreset($interfaceStore.keymapPreset));
  const activePresetDiff = $derived(
    presetChordDiff($interfaceStore.keymapPreset, $hostPlatform.os),
  );
  const resolvedAppBindings = $derived(
    resolveKeymap(
      $interfaceStore.keymapOverrides,
      $hostPlatform.os,
      {},
      $interfaceStore.keymapPreset,
    ).filter((b) => !b.feature || featureReason(b.feature, $featureStore.disabled) === undefined),
  );
  const filteredAppBindings = $derived(
    activeCategory === "All"
      ? resolvedAppBindings
      : resolvedAppBindings.filter((b) => b.category === activeCategory),
  );
  const overrideCount = $derived(Object.keys($interfaceStore.keymapOverrides).length);

  function handleRecordAppKeydown(event: KeyboardEvent, actionId: KeybindingActionId) {
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Escape" && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey) {
      recordingAppAction = null;
      return;
    }
    const chord = formatKeyboardEventAsChord(event, $hostPlatform.os);
    if (!chord) return;
    const verdict = validateKeybinding(
      actionId,
      chord,
      $interfaceStore.keymapOverrides,
      $hostPlatform.os,
      $interfaceStore.keymapPreset,
    );
    if (!verdict.ok) {
      appRecordError = `${chord} was not applied: ${verdict.reason}.`;
      return;
    }
    appRecordError = null;
    interfaceStore.setKeymapOverride(actionId, chord);
    recordingAppAction = null;
  }

  type EditableScope = "global" | "diff" | "terminal" | "tasks" | "leader";
  let activeScope = $state<EditableScope>("global");
  let recordingAction = $state<string | null>(null);

  let exportCopied = $state(false);
  let importJsonText = $state("");
  let importStatus = $state<string | null>(null);
  let importError = $state<string | null>(null);

  const PRESET_OPTIONS: readonly { value: KeymapPresetId; label: string; title: string }[] = [
    { value: "default", label: "Default", title: "Standard Waylode keymap with Wave-1 triage chords" },
    { value: "vim-triage", label: "Vim Triage", title: "Opt-in Vim triage preset (j/k hunks, gd definition, Space leader)" },
  ];

  const SCOPE_OPTIONS: readonly { value: EditableScope; label: string }[] = [
    { value: "global", label: "Global" },
    { value: "diff", label: "Diff" },
    { value: "terminal", label: "Terminal" },
    { value: "tasks", label: "Tasks" },
    { value: "leader", label: "Leader" },
  ];

  const conflicts = $derived(keymapStore.conflicts(isMacOS()));

  const scopedActions = $derived.by(() => {
    const scopeMap = $keymapStore.keys[activeScope] ?? {};
    const catalogForScope = KEY_ACTION_CATALOG.filter((a) => a.scope === activeScope);
    const seen = new Set(catalogForScope.map((a) => a.id));
    const extras = Object.values(scopeMap)
      .map((raw) => canonicalAction(raw))
      .filter((id) => id !== "unbind" && id !== "terminal" && !seen.has(id))
      .map((id) => ({
        id,
        label: id,
        scope: activeScope,
        description: "Custom binding",
      }));

    return [...catalogForScope, ...extras].map((entry) => {
      const boundChord =
        Object.entries(scopeMap).find(([, act]) => canonicalAction(act) === entry.id)?.[0] ?? null;
      return { ...entry, boundChord };
    });
  });

  function handleRecordKeydown(event: KeyboardEvent, scope: EditableScope, actionId: string) {
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Escape" && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey) {
      recordingAction = null;
      return;
    }
    if (scope === "leader") {
      if (event.key.length === 1 && !event.metaKey && !event.ctrlKey && !event.altKey) {
        keymapStore.rebindAction("leader", actionId, event.key);
        recordingAction = null;
      }
      return;
    }
    const chord = eventToConfigChord(event, isMacOS());
    if (!chord) return;
    keymapStore.rebindAction(scope, actionId, chord);
    recordingAction = null;
  }

  async function handleCopyConfig() {
    const json = serializeWaylodeConfig(exportWaylodeConfig());
    if (await copyText(json)) {
      exportCopied = true;
      setTimeout(() => (exportCopied = false), 1800);
    }
  }

  function handleDownloadConfig() {
    const json = serializeWaylodeConfig(exportWaylodeConfig());
    const blob = new Blob([json], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = "waylode-config.json";
    a.click();
    URL.revokeObjectURL(url);
  }

  function handleApplyImport() {
    importStatus = null;
    importError = null;
    try {
      const summary = importWaylodeConfig(importJsonText);
      const parts: string[] = [];
      if (summary.appliedKeybindings) parts.push("keybindings");
      if (summary.appliedEditor) parts.push("editor");
      if (summary.appliedNotifications) parts.push("notifications");
      if (summary.appliedRecipesCount > 0) {
        parts.push(`${summary.appliedRecipesCount} terminal recipe(s)`);
      }
      importStatus = parts.length > 0 ? `Imported ${parts.join(", ")}.` : "Config imported (no recognized sections).";
    } catch (err) {
      importError = formatError(err);
    }
  }

  async function handleImportFile(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    if (!file) return;
    importJsonText = await file.text();
    handleApplyImport();
    input.value = "";
  }
</script>

{#if mode === "all" || mode === "editor"}
  <div class="flex flex-col gap-5">
    <!-- App & Git Keymap (layered presets + personal overrides) -->
    <div class="flex flex-col gap-3" data-testid="app-keymap-section">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <h3 class="gp-label flex items-center gap-1.5">
          <GitBranch size={12} class="text-accent" />
          <span>Git &amp; Application Shortcuts</span>
        </h3>
        <div class="flex items-center gap-1.5">
          {#if overrideCount > 0}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="keymap-overrides-reset"
              onclick={() => {
                appRecordError = null;
                interfaceStore.resetKeymapOverrides();
              }}
            >
              <RotateCcw size={11} />
              <span>Reset overrides ({overrideCount})</span>
            </button>
          {/if}
          {#if $interfaceStore.keymapPreset !== "default"}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="keymap-preset-reset"
              onclick={() => {
                appRecordError = null;
                interfaceStore.setKeymapPreset("default");
              }}
            >
              <span>Default preset</span>
            </button>
          {/if}
        </div>
      </div>

      <div class="flex flex-col gap-1.5" data-testid="keymap-preset-selector">
        <span class="text-meta text-textMuted">Shortcut preset (personal overrides stay layered on top)</span>
        <SettingSegment
          ariaLabel="Application shortcut preset"
          options={APP_PRESET_OPTIONS}
          value={$interfaceStore.keymapPreset}
          onselect={(preset) => {
            appRecordError = null;
            interfaceStore.setKeymapPreset(preset);
          }}
        />
        <p class="text-micro text-textMuted">{activeAppPresetSpec.summary}</p>
      </div>

      {#if activePresetDiff.length > 0}
        <div
          class="rounded-xl bg-background/60 border border-edge p-2.5 flex flex-col gap-1.5"
          data-testid="keymap-preset-diff"
        >
          <div class="text-micro font-medium text-textPrimary">
            {activeAppPresetSpec.name} changes {activePresetDiff.length} shortcut{activePresetDiff.length === 1 ? "" : "s"} vs Waylode Default:
          </div>
          <div class="flex flex-wrap gap-1.5">
            {#each activePresetDiff as row (row.id)}
              <span class="inline-flex items-center gap-1 rounded-lg bg-surface border border-edge px-2 py-0.5 text-micro text-textMuted">
                <span class="text-textPrimary font-medium">{row.label}:</span>
                <span class="font-mono line-through opacity-70">{row.fromChord}</span>
                <span>→</span>
                <span class="font-mono text-accent">{row.toChord}</span>
              </span>
            {/each}
          </div>
        </div>
      {/if}

      {#if appRecordError}
        <div class="gp-notice" data-tone="warn" role="alert" data-testid="app-keybindings-error">
          <AlertTriangle size={13} class="shrink-0" />
          <span class="text-micro">{appRecordError}</span>
        </div>
      {/if}

      <div
        class="flex items-center gap-1.5 flex-wrap"
        role="tablist"
        aria-label="Shortcut categories"
        data-testid="keymap-category-filter"
      >
        {#each APP_CATEGORY_OPTIONS as cat (cat.value)}
          <button
            type="button"
            role="tab"
            aria-selected={activeCategory === cat.value}
            data-testid="keymap-category-{cat.value.toLowerCase()}"
            class="gp-btn {activeCategory === cat.value ? 'text-accent bg-accent/15 border-accent/35 font-semibold' : 'text-textMuted'}"
            data-size="sm"
            onclick={() => {
              activeCategory = cat.value;
              recordingAppAction = null;
            }}
          >
            {cat.label}
          </button>
        {/each}
      </div>

      <div class="rounded-xl bg-background p-1.5 space-y-1 max-h-72 overflow-y-auto" data-testid="app-keybindings-list">
        {#each filteredAppBindings as binding (binding.id)}
          {@const tokens = chordToDisplayTokens(binding.chord, $hostPlatform.os)}
          {@const isRecording = recordingAppAction === binding.id}
          <div
            class="flex items-center justify-between gap-2 px-2 py-1.5 rounded-lg hover:bg-surfaceHover text-meta"
            data-testid="app-keybinding-row-{binding.id}"
          >
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-1.5">
                <span class="font-medium text-textPrimary truncate">{binding.label}</span>
                <span class="text-micro text-textMuted px-1.5 py-0.25 rounded bg-surface border border-edge">
                  {binding.category}
                </span>
                {#if binding.overridden}
                  <span class="text-micro text-accent">Custom</span>
                {:else if binding.fromPreset}
                  <span class="text-micro text-textMuted">Preset</span>
                {/if}
              </div>
            </div>
            <div class="flex items-center gap-1.5 shrink-0">
              {#if isRecording}
                <input
                  type="text"
                  readonly
                  value="Press chord… (Esc cancels)"
                  class="gp-field w-44 text-center font-mono text-micro text-accent"
                  data-testid="app-keybindings-record-input"
                  onkeydown={(e) => handleRecordAppKeydown(e, binding.id)}
                  onblur={() => (recordingAppAction = null)}
                />
              {:else}
                <button
                  type="button"
                  class="gp-btn font-mono"
                  data-size="sm"
                  data-testid="app-keybindings-rebind-{binding.id}"
                  onclick={() => {
                    appRecordError = null;
                    recordingAppAction = binding.id;
                  }}
                >
                  <span class="inline-flex items-center gap-0.5">
                    {#each tokens as tok, i (`${binding.id}:${i}:${tok}`)}<span class="gp-keycap text-micro!">{tok}</span>{/each}
                  </span>
                </button>
              {/if}
              {#if binding.overridden}
                <button
                  type="button"
                  class="gp-btn text-textMuted"
                  data-variant="ghost"
                  data-size="sm"
                  data-testid="app-keybindings-reset-{binding.id}"
                  title="Reset to active preset"
                  onclick={() => {
                    appRecordError = null;
                    interfaceStore.setKeymapOverride(binding.id, null);
                  }}
                >
                  Reset
                </button>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    </div>

    <div class="flex flex-col gap-3">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <h3 class="gp-label flex items-center gap-1.5">
          <Keyboard size={12} class="text-accent" />
          <span>Keybindings &amp; Leader HUD</span>
        </h3>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="keybindings-reset-all"
          onclick={() => keymapStore.resetToDefaults()}
        >
          <RotateCcw size={11} />
          <span>Reset keymap</span>
        </button>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div class="flex flex-col gap-1">
          <span class="text-meta text-textMuted">Keymap preset</span>
          <SettingSegment
            ariaLabel="Keymap preset"
            options={PRESET_OPTIONS}
            value={$keymapStore.preset}
            onselect={(preset) => keymapStore.applyPreset(preset)}
          />
        </div>
        <label class="flex flex-col gap-1 text-meta text-textMuted">
          <span>Leader key chord</span>
          <input
            type="text"
            class="gp-field font-mono text-xs"
            value={$keymapStore.leaderKey}
            placeholder="Ctrl+Space"
            data-testid="keybindings-leader-input"
            onchange={(e) => keymapStore.setLeaderKey((e.currentTarget as HTMLInputElement).value)}
          />
        </label>
      </div>

      {#if conflicts.length > 0}
        <div class="gp-notice" data-tone="warn" role="alert" data-testid="keybindings-conflicts">
          <AlertTriangle size={13} class="shrink-0" />
          <div class="text-micro">
            <strong>{conflicts.length} keybinding conflict{conflicts.length === 1 ? "" : "s"}:</strong>
            {#each conflicts as c (`${c.scope}:${c.chord}`)}
              <span class="ml-1.5 font-mono">[{c.scope}] {c.chord} → {c.actions.join(" / ")}</span>
            {/each}
          </div>
        </div>
      {/if}

      <div class="flex items-center gap-1.5 flex-wrap" role="tablist" aria-label="Keybinding scopes">
        {#each SCOPE_OPTIONS as sc (sc.value)}
          <button
            type="button"
            role="tab"
            aria-selected={activeScope === sc.value}
            class="gp-btn {activeScope === sc.value ? 'text-accent bg-accent/15 border-accent/35 font-semibold' : 'text-textMuted'}"
            data-size="sm"
            onclick={() => {
              activeScope = sc.value;
              recordingAction = null;
            }}
          >
            {sc.label}
          </button>
        {/each}
      </div>

      <div class="rounded-xl bg-background p-1.5 space-y-1 max-h-64 overflow-y-auto" data-testid="keybindings-list">
        {#each scopedActions as entry (entry.id)}
          {@const tokens = entry.boundChord ? chordToKeyTokens(entry.boundChord, $hostPlatform.os) : []}
          {@const isRecording = recordingAction === entry.id}
          <div class="flex items-center justify-between gap-2 px-2 py-1.5 rounded-lg hover:bg-surfaceHover text-meta">
            <div class="min-w-0 flex-1">
              <div class="font-medium text-textPrimary truncate">{entry.label}</div>
              <div class="text-micro text-textMuted truncate">{entry.description}</div>
            </div>
            <div class="flex items-center gap-1.5 shrink-0">
              {#if isRecording}
                <input
                  type="text"
                  readonly
                  value="Press keys… (Esc cancels)"
                  class="gp-field w-44 text-center font-mono text-micro text-accent"
                  data-testid="keybindings-record-input"
                  onkeydown={(e) => handleRecordKeydown(e, activeScope, entry.id)}
                  onblur={() => (recordingAction = null)}
                />
              {:else}
                <button
                  type="button"
                  class="gp-btn font-mono"
                  data-size="sm"
                  data-testid="keybindings-rebind-{entry.id}"
                  onclick={() => (recordingAction = entry.id)}
                >
                  {#if tokens.length > 0}
                    <span class="inline-flex items-center gap-0.5">
                      {#each tokens as tok}<span class="gp-keycap text-micro!">{tok}</span>{/each}
                    </span>
                  {:else if entry.boundChord}
                    <span>{entry.boundChord}</span>
                  {:else}
                    <span class="text-textMuted">Unbound</span>
                  {/if}
                </button>
              {/if}
              {#if entry.boundChord}
                <button
                  type="button"
                  class="gp-btn text-textMuted"
                  data-variant="ghost"
                  data-size="sm"
                  onclick={() => keymapStore.unbindAction(activeScope, entry.id)}
                >
                  Unbind
                </button>
              {/if}
            </div>
          </div>
        {/each}
      </div>
    </div>
  </div>
{/if}

{#if mode === "all" || mode === "portability"}
  <div class="flex flex-col gap-2.5">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <div>
          <h3 class="gp-label">Dotfiles Config Export / Import</h3>
          <p class="text-micro text-textMuted mt-0.5">
            Portable JSON for keybindings, editor preference/template, notification routing, and saved terminal split recipes.
          </p>
        </div>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="config-export-copy"
            onclick={() => void handleCopyConfig()}
          >
            {#if exportCopied}<Check size={11} class="text-ok" />{:else}<Copy size={11} />{/if}
            <span>{exportCopied ? "Copied JSON" : "Copy JSON"}</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="config-export-download"
            onclick={handleDownloadConfig}
          >
            <Download size={11} />
            <span>Export file</span>
          </button>
        </div>
      </div>

      <textarea
        class="gp-field-multi w-full min-h-24 font-mono text-micro"
        placeholder="Paste Waylode config JSON here to import…"
        bind:value={importJsonText}
        data-testid="config-import-textarea"
      ></textarea>

      <div class="flex items-center gap-2 flex-wrap">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={!importJsonText.trim()}
          data-testid="config-import-apply"
          onclick={handleApplyImport}
        >
          <Upload size={11} />
          <span>Import JSON</span>
        </button>
        <label class="gp-btn cursor-pointer" data-size="sm">
          <span>Load .json file…</span>
          <input
            type="file"
            accept="application/json,.json"
            class="sr-only"
            onchange={(e) => void handleImportFile(e)}
          />
        </label>
      </div>

      {#if importStatus}
        <div class="gp-notice" data-tone="info" role="status" data-testid="config-import-status">
          {importStatus}
        </div>
      {/if}
      {#if importError}
        <div class="gp-notice" data-tone="danger" role="alert" data-testid="config-import-error">
          {importError}
        </div>
      {/if}
  </div>
{/if}
