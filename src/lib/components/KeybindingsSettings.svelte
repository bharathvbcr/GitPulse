<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import {
    AlertTriangle,
    Check,
    Copy,
    Download,
    Keyboard,
    RotateCcw,
    Upload,
  } from "@lucide/svelte";
  import { hostPlatform } from "../stores/platformStore";
  import { isMacOS } from "../platform";
  import {
    KEY_ACTION_CATALOG,
    canonicalAction,
    chordToKeyTokens,
    eventToConfigChord,
    keymapStore,
    type KeymapPresetId,
  } from "../stores/keymapStore";
  import { validateScopedRebind } from "../keyboard/keymapEditing";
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

  type EditableScope = "global" | "diff" | "terminal" | "tasks" | "leader";
  let selectedScope = $state<EditableScope>("global");
  let recordingAction = $state<string | null>(null);
  let recordError = $state<string | null>(null);

  let exportCopied = $state(false);
  let importJsonText = $state("");
  let importStatus = $state<string | null>(null);
  let importError = $state<string | null>(null);

  const PRESET_OPTIONS: readonly { value: KeymapPresetId; label: string; title: string }[] = [
    { value: "default", label: "Default", title: "Standard Waylode keymap with Git workflow and triage chords" },
    { value: "vim-triage", label: "Vim Triage", title: "Opt-in Vim triage preset (j/k hunks, gd definition, Space leader)" },
    { value: "git-keyboard", label: "Git Keyboard", title: "Keyboard-first Git workflow preset (j/k commit graph, Git leader keys)" },
  ];

  const ALL_SCOPE_OPTIONS: readonly { value: EditableScope; label: string }[] = [
    { value: "global", label: "Global" },
    { value: "diff", label: "Diff" },
    { value: "terminal", label: "Terminal" },
    { value: "tasks", label: "Tasks" },
    { value: "leader", label: "Leader" },
  ];

  function scopeHasActions(scope: EditableScope, keys: typeof $keymapStore.keys): boolean {
    if (KEY_ACTION_CATALOG.some((a) => a.scope === scope)) return true;
    const scopeMap = keys[scope] ?? {};
    return Object.values(scopeMap).some((raw) => {
      const act = canonicalAction(raw);
      return act !== "unbind" && act !== "terminal";
    });
  }

  const visibleScopeOptions = $derived(
    ALL_SCOPE_OPTIONS.filter((sc) => scopeHasActions(sc.value, $keymapStore.keys)),
  );

  const activeScope = $derived<EditableScope>(
    visibleScopeOptions.some((sc) => sc.value === selectedScope)
      ? selectedScope
      : (visibleScopeOptions[0]?.value ?? "global"),
  );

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
      recordError = null;
      return;
    }
    if (scope === "leader") {
      if (event.key.length === 1 && !event.metaKey && !event.ctrlKey && !event.altKey) {
        const verdict = validateScopedRebind(
          "leader",
          actionId,
          event.key,
          $keymapStore.keys.leader,
          $hostPlatform.os,
          canonicalAction,
        );
        if (!verdict.ok) {
          recordError = `${event.key} was not applied: ${verdict.reason}.`;
          return;
        }
        recordError = null;
        keymapStore.rebindAction("leader", actionId, event.key);
        recordingAction = null;
      }
      return;
    }
    const chord = eventToConfigChord(event, isMacOS());
    if (!chord) return;
    const verdict = validateScopedRebind(
      scope,
      actionId,
      chord,
      $keymapStore.keys[scope],
      $hostPlatform.os,
      canonicalAction,
    );
    if (!verdict.ok) {
      recordError = `${chord} was not applied: ${verdict.reason}.`;
      return;
    }
    recordError = null;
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
          onclick={() => {
            keymapStore.resetToDefaults();
            recordingAction = null;
            recordError = null;
          }}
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
            onselect={(preset) => {
              keymapStore.applyPreset(preset);
              recordingAction = null;
              recordError = null;
            }}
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

      {#if recordError}
        <div class="gp-notice" data-tone="warn" role="alert" data-testid="keybindings-record-error">
          <AlertTriangle size={13} class="shrink-0" />
          <div class="text-micro">{recordError}</div>
        </div>
      {/if}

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
        {#each visibleScopeOptions as sc (sc.value)}
          <button
            type="button"
            role="tab"
            aria-selected={activeScope === sc.value}
            data-testid="keybindings-scope-{sc.value}"
            class="gp-btn {activeScope === sc.value ? 'text-accent bg-accent/15 border-accent/35 font-semibold' : 'text-textMuted'}"
            data-size="sm"
            onclick={() => {
              selectedScope = sc.value;
              recordingAction = null;
              recordError = null;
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
