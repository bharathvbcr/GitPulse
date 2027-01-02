<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Check from "@lucide/svelte/icons/check";
  import Copy from "@lucide/svelte/icons/copy";
  import Download from "@lucide/svelte/icons/download";
  import Keyboard from "@lucide/svelte/icons/keyboard";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Upload from "@lucide/svelte/icons/upload";
  import { hostPlatform } from "../stores/platformStore";
  import { isMacOS } from "../platform";
  import {
    KEY_ACTION_BY_ID,
    KEY_ACTION_CATALOG,
    canonicalAction,
    chordToKeyTokens,
    effectiveScopeMap,
    eventToConfigChord,
    isEscapeHatchEvent,
    keymapStore,
    type KeymapPresetId,
  } from "../stores/keymapStore";
  import { validateKeybindingsJson } from "../keyboard/keybindingsBridge";
  import { validateScopedRebind } from "../keyboard/keymapEditing";
  import type { KeyActionScope } from "../keyboard/keymap";
  import {
    exportWaylodeConfig,
    importWaylodeConfig,
    serializeWaylodeConfig,
  } from "../settings/configPortability";
  import {
    applyKeymapPresetWithUndo,
    confirmResetKeybindingsFile,
    resetKeymapWithUndo,
  } from "../settings/bulkResetUndo";
  import { copyText } from "../desktop/clipboard";
  import { formatError } from "../ui/formatError";
  import SettingSegment from "./SettingSegment.svelte";

  let {
    mode = "all",
  }: {
    mode?: "all" | "editor" | "portability";
  } = $props();

  type EditableScope = KeyActionScope;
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
    { value: "view:code", label: "Code" },
    { value: "tasks", label: "Tasks" },
    { value: "view:conflicts", label: "Conflicts" },
    { value: "view:github", label: "GitHub" },
    { value: "view:history", label: "History" },
    { value: "view:mavi", label: "Manvi" },
    { value: "terminal", label: "Terminal" },
    { value: "leader", label: "Leader" },
  ];

  const currentPlatformId = $derived(
    $hostPlatform.os === "macos" || $hostPlatform.os === "windows" || $hostPlatform.os === "linux"
      ? $hostPlatform.os
      : isMacOS()
        ? "macos"
        : "linux",
  );

  function actionsForScope(scope: EditableScope) {
    const scopeMap = effectiveScopeMap($keymapStore.keys, scope, currentPlatformId);
    const catalogForScope = KEY_ACTION_CATALOG.filter((a) => a.scope === scope);
    const seen = new Set(catalogForScope.map((a) => a.id));
    const extras = Object.values(scopeMap)
      .map((raw) => canonicalAction(raw))
      .filter((id) => id !== "unbind" && id !== "terminal" && !seen.has(id))
      .map((id) => ({
        id,
        label: id,
        scope,
        description: "Custom binding",
      }));

    return [...catalogForScope, ...extras].map((entry) => {
      const boundChord =
        Object.entries(scopeMap).find(([, act]) => canonicalAction(act) === entry.id)?.[0] ?? null;
      return { ...entry, boundChord };
    });
  }

  const visibleScopeOptions = $derived(
    ALL_SCOPE_OPTIONS.filter((sc) => actionsForScope(sc.value).length > 0),
  );

  const effectiveActiveScope = $derived<EditableScope>(
    visibleScopeOptions.some((sc) => sc.value === selectedScope)
      ? selectedScope
      : (visibleScopeOptions[0]?.value ?? "global"),
  );

  const conflicts = $derived(keymapStore.conflicts(isMacOS(), $hostPlatform.os));
  const scopedActions = $derived(actionsForScope(effectiveActiveScope));

  function handleRecordKeydown(event: KeyboardEvent, scope: EditableScope, actionId: string) {
    event.preventDefault();
    event.stopPropagation();
    recordError = null;
    if (event.key === "Escape" && !event.metaKey && !event.ctrlKey && !event.altKey && !event.shiftKey) {
      recordingAction = null;
      recordError = null;
      return;
    }
    if (isEscapeHatchEvent(event)) {
      recordError = "Ctrl+Alt+Shift+Escape is reserved as the recovery escape hatch.";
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
      effectiveScopeMap($keymapStore.keys, scope, currentPlatformId),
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

  async function handleApplyImport() {
    importStatus = null;
    importError = null;
    try {
      const trimmed = importJsonText.trim();
      // Validate standalone keybindings.json documents through the backend validator.
      const parsedPeek = JSON.parse(trimmed) as Record<string, unknown>;
      if (
        parsedPeek &&
        typeof parsedPeek === "object" &&
        !Array.isArray(parsedPeek) &&
        !("keybindings" in parsedPeek) &&
        ("global" in parsedPeek || "diff" in parsedPeek || "leader" in parsedPeek)
      ) {
        const check = await validateKeybindingsJson(trimmed);
        if (!check.valid) {
          importError = check.errors.join(" ");
          return;
        }
      }
      const summary = importWaylodeConfig(trimmed);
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
    await handleApplyImport();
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
            resetKeymapWithUndo();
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
              applyKeymapPresetWithUndo(
                preset,
                PRESET_OPTIONS.find((option) => option.value === preset)?.label,
              );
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

      {#if $keymapStore.errors.length > 0}
        <div class="gp-notice" data-tone="danger" role="alert" data-testid="keybindings-file-errors">
          <AlertTriangle size={13} class="shrink-0" />
          <div class="text-micro flex-1 space-y-1">
            <div class="font-semibold">Keybindings file has errors — active bindings are frozen until fixed or reset.</div>
            {#each $keymapStore.errors as err, idx (`${err.file}:${idx}`)}
              <div class="font-mono break-words">{err.file}: {err.message}</div>
            {/each}
          </div>
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            data-testid="keybindings-reset-file"
            onclick={() => void confirmResetKeybindingsFile()}
          >
            <RotateCcw size={11} />
            <span>Reset file to defaults</span>
          </button>
        </div>
      {/if}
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
            aria-selected={effectiveActiveScope === sc.value}
            data-testid="keybindings-scope-{sc.value}"
            class="gp-btn {effectiveActiveScope === sc.value ? 'text-accent bg-accent/15 border-accent/35 font-semibold' : 'text-textMuted'}"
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
                  aria-label="New shortcut for {entry.label}"
                  value="Press keys… (Esc cancels)"
                  class="gp-field w-44 text-center font-mono text-micro text-accent"
                  data-testid="keybindings-record-input"
                  onkeydown={(e) => handleRecordKeydown(e, effectiveActiveScope, entry.id)}
                  onblur={() => (recordingAction = null)}
                />
              {:else}
                <button
                  type="button"
                  class="gp-btn font-mono"
                  data-size="sm"
                  data-testid="keybindings-rebind-{entry.id}"
                  onclick={() => {
                    recordError = null;
                    recordingAction = entry.id;
                  }}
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
                  onclick={() => keymapStore.unbindAction(effectiveActiveScope, entry.id)}
                >
                  Unbind
                </button>
              {/if}
              <!-- Reset puts back the catalog chord, which belongs to one scope: a leader key for the same action has none. -->
              {#if KEY_ACTION_BY_ID.get(entry.id)?.scope === effectiveActiveScope && keymapStore.isActionOverridden(entry.id, $hostPlatform.os)}
                <button
                  type="button"
                  class="gp-btn text-textMuted"
                  data-variant="ghost"
                  data-size="sm"
                  data-testid="keybindings-reset-{entry.id}"
                  onclick={() => keymapStore.resetActionToDefault(entry.id)}
                >
                  Reset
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
        aria-label="Waylode config JSON to import"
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
          onclick={() => void handleApplyImport()}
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
