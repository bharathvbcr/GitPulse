<script lang="ts">
  import { onMount } from "svelte";
  import { Plus, RefreshCw, Save, Terminal, Trash2 } from "@lucide/svelte";
  import { launcherRegistry } from "../../launchers/registry.svelte";
  import {
    listCustomLaunchers,
    saveCustomLaunchers,
    validateCustomLauncherProfile,
    type CustomLauncherMode,
    type CustomLauncherProfile,
  } from "../../settings/platformOps";
  import { formatError } from "../../ui/formatError";

  let { active = false }: { active?: boolean } = $props();

  interface EnvEntry {
    uid: number;
    key: string;
    value: string;
  }

  let envUid = 1;
  let profiles = $state<CustomLauncherProfile[]>([]);
  let selectedIndex = $state<number | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let loaded = false;

  // Editor form state (bound to either the selected profile or a new draft when selectedIndex === null)
  let draftId = $state("");
  let draftLabel = $state("");
  let draftBinary = $state("");
  let draftArgs = $state("");
  let draftMode = $state<CustomLauncherMode>("terminal");
  let draftReadyPattern = $state("");
  let draftEnv = $state<EnvEntry[]>([]);

  function envRecordToEntries(env: Record<string, string> | undefined): EnvEntry[] {
    if (!env) return [];
    return Object.entries(env).map(([key, value]) => ({ uid: envUid++, key, value }));
  }

  function entriesToEnvRecord(entries: readonly EnvEntry[]): Record<string, string> {
    const out: Record<string, string> = {};
    for (const entry of entries) {
      const k = entry.key.trim();
      if (k) out[k] = entry.value;
    }
    return out;
  }

  function loadDraftFromProfile(profile: CustomLauncherProfile) {
    draftId = profile.id;
    draftLabel = profile.label;
    draftBinary = profile.binary;
    draftArgs = profile.args.join(" ");
    draftMode = profile.mode;
    draftReadyPattern = profile.ready_pattern ?? "";
    draftEnv = envRecordToEntries(profile.env);
  }

  function resetDraftForNew() {
    selectedIndex = null;
    draftId = "";
    draftLabel = "";
    draftBinary = "";
    draftArgs = "";
    draftMode = "terminal";
    draftReadyPattern = "";
    draftEnv = [];
    error = null;
  }

  function buildCandidateFromDraft(): CustomLauncherProfile {
    return {
      id: draftId.trim(),
      label: draftLabel.trim(),
      binary: draftBinary.trim(),
      args: draftArgs.trim() ? draftArgs.trim().split(/\s+/) : [],
      env: entriesToEnvRecord(draftEnv),
      mode: draftMode,
      ready_pattern: draftReadyPattern.trim() ? draftReadyPattern.trim() : null,
    };
  }

  function syncDraftIntoSelected() {
    if (selectedIndex === null) return;
    if (selectedIndex < 0 || selectedIndex >= profiles.length) return;
    const next = [...profiles];
    next[selectedIndex] = buildCandidateFromDraft();
    profiles = next;
  }

  function selectProfile(index: number) {
    syncDraftIntoSelected();
    const target = profiles[index];
    if (!target) return;
    selectedIndex = index;
    loadDraftFromProfile(target);
    error = null;
    notice = null;
  }

  function startNewLauncher() {
    syncDraftIntoSelected();
    resetDraftForNew();
    notice = null;
  }

  async function load() {
    loading = true;
    error = null;
    try {
      const [fetched] = await Promise.all([listCustomLaunchers(), launcherRegistry.reload()]);
      profiles = fetched;
      loaded = true;
      if (profiles.length > 0) {
        const keep = selectedIndex !== null && selectedIndex < profiles.length ? selectedIndex : 0;
        selectedIndex = keep;
        loadDraftFromProfile(profiles[keep]!);
      } else {
        resetDraftForNew();
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (active && !loaded && !loading) void load();
  });

  onMount(() => {
    void launcherRegistry.init();
    if (active && !loaded && !loading) void load();
  });

  function hasNewDraftInput(): boolean {
    return Boolean(
      draftId.trim() ||
        draftLabel.trim() ||
        draftBinary.trim() ||
        draftArgs.trim() ||
        draftReadyPattern.trim() ||
        draftEnv.some((e) => e.key.trim() || e.value.trim()),
    );
  }

  function commitNewDraft(): boolean {
    const candidate = buildCandidateFromDraft();
    const err = validateCustomLauncherProfile(candidate);
    if (err) {
      error = err;
      return false;
    }
    if (profiles.some((p) => p.id === candidate.id)) {
      error = `A custom launcher with id "${candidate.id}" already exists.`;
      return false;
    }
    error = null;
    notice = null;
    profiles = [...profiles, candidate];
    selectedIndex = profiles.length - 1;
    loadDraftFromProfile(candidate);
    return true;
  }

  function handleFormSubmit(event: SubmitEvent) {
    event.preventDefault();
    if (selectedIndex === null) {
      commitNewDraft();
    } else {
      syncDraftIntoSelected();
    }
  }

  function addEnvRow() {
    draftEnv = [...draftEnv, { uid: envUid++, key: "", value: "" }];
    syncDraftIntoSelected();
  }

  function removeEnvRow(uid: number) {
    draftEnv = draftEnv.filter((entry) => entry.uid !== uid);
    syncDraftIntoSelected();
  }

  function deleteSelectedProfile() {
    if (selectedIndex === null) {
      resetDraftForNew();
      return;
    }
    const next = profiles.filter((_, idx) => idx !== selectedIndex);
    profiles = next;
    notice = null;
    error = null;
    if (next.length > 0) {
      const nextIdx = Math.min(selectedIndex, next.length - 1);
      selectedIndex = nextIdx;
      loadDraftFromProfile(next[nextIdx]!);
    } else {
      resetDraftForNew();
    }
  }

  async function handleSave() {
    if (selectedIndex !== null) {
      syncDraftIntoSelected();
    } else if (hasNewDraftInput()) {
      if (!commitNewDraft()) return;
    }

    const seen = new Set<string>();
    for (const p of profiles) {
      const invalid = validateCustomLauncherProfile(p);
      if (invalid) {
        error = `${p.id || "(unnamed)"}: ${invalid}`;
        return;
      }
      if (seen.has(p.id)) {
        error = `Duplicate launcher id "${p.id}".`;
        return;
      }
      seen.add(p.id);
    }

    saving = true;
    error = null;
    notice = null;
    try {
      const saved = await saveCustomLaunchers(profiles);
      profiles = saved;
      await launcherRegistry.reload();
      if (profiles.length > 0) {
        const idx = selectedIndex !== null && selectedIndex < profiles.length ? selectedIndex : 0;
        selectedIndex = idx;
        loadDraftFromProfile(profiles[idx]!);
      } else {
        resetDraftForNew();
      }
      notice = `Saved ${profiles.length} custom launcher profile(s) to tools.json.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }

  function binaryStatusFor(id: string): "found" | "missing" | "unsaved" {
    const desc = launcherRegistry.byId(id);
    if (!desc || desc.isBuiltin) return "unsaved";
    return desc.binaryFound ? "found" : "missing";
  }

  let availabilityLabel = $derived(
    draftMode === "acp" ? "Mavi composer (local worktrees)" : "Terminal dock & quick launch",
  );
</script>

<div class="flex flex-col gap-3" data-testid="custom-launchers-editor">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div>
      <h4 class="gp-label flex items-center gap-1.5">
        <Terminal size={12} class="text-accent" />
        <span>Custom CLI Launchers (<code class="font-mono">tools.json</code>)</span>
      </h4>
      <p class="text-micro text-textMuted">
        Define BYO CLI tools (OpenCode, Gemini CLI, Goose, Cursor Agent, or ACP stdio servers).
      </p>
    </div>
    <div class="flex items-center gap-1.5">
      <button type="button" class="gp-btn" data-size="sm" disabled={loading} onclick={() => void load()}>
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Reload</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={startNewLauncher}
        data-testid="launcher-new-btn"
      >
        <Plus size={11} />
        <span>New launcher</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={saving}
        onclick={() => void handleSave()}
        data-testid="custom-launchers-save-btn"
      >
        <Save size={11} />
        <span>Save</span>
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  <div class="grid grid-cols-1 md:grid-cols-[240px_1fr] gap-3">
    <!-- Left column: Profiles list -->
    <div class="gp-card flex flex-col bg-background/40 p-2 gap-2">
      <div class="flex items-center justify-between px-2 pt-1">
        <span class="gp-label">Profiles</span>
        <span class="text-micro font-mono text-textMuted">{profiles.length}</span>
      </div>

      {#if profiles.length > 0}
        <ul class="flex flex-col gap-1 max-h-96 overflow-y-auto" role="listbox" aria-label="Custom launcher profiles">
          {#each profiles as p, idx (idx)}
            {@const status = binaryStatusFor(p.id)}
            {@const isSelected = selectedIndex === idx}
            <li data-testid="custom-launcher-row">
              <button
                type="button"
                role="option"
                aria-selected={isSelected}
                class="w-full text-left rounded-lg px-2.5 py-2 transition-colors border {isSelected
                  ? 'bg-surfaceHover border-accent/65'
                  : 'bg-transparent border-transparent hover:bg-surfaceHover/60'}"
                onclick={() => selectProfile(idx)}
              >
                <div class="flex items-center justify-between gap-2">
                  <span class="text-xs font-medium text-textPrimary truncate">{p.label || p.id || "Untitled"}</span>
                  <span
                    class="gp-chip text-micro font-mono shrink-0"
                    data-tone={p.mode === "acp" ? "accent" : "neutral"}
                  >
                    {p.mode}
                  </span>
                </div>
                <div class="text-micro font-mono text-textMuted truncate mt-0.5">{p.id || "(unsaved)"}</div>
                <div class="flex items-center gap-1.5 mt-1.5 text-micro">
                  {#if status === "found"}
                    <span class="inline-block w-1.5 h-1.5 rounded-full bg-ok shrink-0" aria-hidden="true"></span>
                    <span class="text-ok">Found on PATH</span>
                  {:else if status === "missing"}
                    <span class="inline-block w-1.5 h-1.5 rounded-full bg-warn shrink-0" aria-hidden="true"></span>
                    <span class="text-warn">Binary not found</span>
                  {:else}
                    <span class="inline-block w-1.5 h-1.5 rounded-full bg-textMuted shrink-0" aria-hidden="true"></span>
                    <span class="text-textMuted">Unsaved</span>
                  {/if}
                </div>
              </button>
            </li>
          {/each}
        </ul>
      {:else}
        <div class="px-3 py-6 text-center">
          <p class="text-micro text-textMuted">No custom CLI launchers configured.</p>
        </div>
      {/if}
    </div>

    <!-- Right column: Detail editor -->
    <form class="gp-card flex flex-col justify-between p-4 gap-4 bg-background/40" onsubmit={handleFormSubmit}>
      <div class="flex flex-col gap-4">
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="flex flex-col gap-1 min-w-0">
            <span class="text-micro font-medium text-textSecondary">Launcher ID</span>
            <input
              type="text"
              class="gp-field font-mono"
              placeholder="e.g. opencode"
              bind:value={draftId}
              oninput={syncDraftIntoSelected}
              aria-label="Launcher ID"
              data-testid="launcher-id-input"
              spellcheck="false"
            />
          </label>

          <label class="flex flex-col gap-1 min-w-0">
            <span class="text-micro font-medium text-textSecondary">Label</span>
            <input
              type="text"
              class="gp-field"
              placeholder="e.g. OpenCode"
              bind:value={draftLabel}
              oninput={syncDraftIntoSelected}
              aria-label="Launcher label"
              data-testid="launcher-label-input"
            />
          </label>

          <label class="flex flex-col gap-1 min-w-0">
            <span class="text-micro font-medium text-textSecondary">Binary</span>
            <input
              type="text"
              class="gp-field font-mono"
              placeholder="e.g. opencode"
              bind:value={draftBinary}
              oninput={syncDraftIntoSelected}
              aria-label="Launcher binary"
              data-testid="launcher-binary-input"
              spellcheck="false"
            />
          </label>

          <label class="flex flex-col gap-1 min-w-0">
            <span class="text-micro font-medium text-textSecondary">Args</span>
            <input
              type="text"
              class="gp-field font-mono"
              placeholder="Space-separated arguments"
              bind:value={draftArgs}
              oninput={syncDraftIntoSelected}
              aria-label="Launcher args"
              spellcheck="false"
            />
          </label>

          <label class="flex flex-col gap-1 min-w-0">
            <span class="text-micro font-medium text-textSecondary">Mode</span>
            <select
              class="gp-select"
              bind:value={draftMode}
              onchange={syncDraftIntoSelected}
              aria-label="Launcher mode"
              data-testid="launcher-mode-select"
            >
              <option value="terminal">Interactive Terminal (PTY)</option>
              <option value="acp">ACP stdio JSON-RPC</option>
            </select>
          </label>

          <label class="flex flex-col gap-1 min-w-0">
            <span class="text-micro font-medium text-textSecondary">Ready regex</span>
            <input
              type="text"
              class="gp-field font-mono"
              placeholder="Optional regex"
              bind:value={draftReadyPattern}
              oninput={syncDraftIntoSelected}
              aria-label="Ready pattern"
              spellcheck="false"
            />
          </label>
        </div>

        <!-- Environment variables table -->
        <div class="flex flex-col gap-2">
          <div class="flex items-center justify-between gap-2">
            <span class="text-micro font-medium text-textSecondary">Environment variables</span>
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              onclick={addEnvRow}
              data-testid="launcher-add-env-btn"
            >
              <Plus size={11} />
              <span>Add variable</span>
            </button>
          </div>

          <div class="rounded-lg border border-border/35 bg-background/50 p-2 flex flex-col gap-1.5">
            {#if draftEnv.length > 0}
              <div class="grid grid-cols-[1fr_1fr_auto] gap-2 px-1 text-micro text-textMuted font-medium">
                <span>Key</span>
                <span>Value</span>
                <span class="sr-only">Remove</span>
              </div>
              <div class="flex flex-col gap-1.5">
                {#each draftEnv as entry (entry.uid)}
                  <div class="grid grid-cols-[1fr_1fr_auto] gap-2 items-center" data-testid="launcher-env-row">
                    <input
                      type="text"
                      class="gp-field font-mono text-xs"
                      placeholder="KEY"
                      bind:value={entry.key}
                      oninput={syncDraftIntoSelected}
                      aria-label="Environment variable key"
                      spellcheck="false"
                    />
                    <input
                      type="text"
                      class="gp-field font-mono text-xs"
                      placeholder="value"
                      bind:value={entry.value}
                      oninput={syncDraftIntoSelected}
                      aria-label="Environment variable value"
                      spellcheck="false"
                    />
                    <button
                      type="button"
                      class="gp-icon-btn"
                      data-size="sm"
                      data-tone="danger"
                      aria-label="Remove environment variable"
                      onclick={() => removeEnvRow(entry.uid)}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                {/each}
              </div>
            {:else}
              <p class="px-3 py-2.5 text-micro text-textMuted">No environment variables configured.</p>
            {/if}
          </div>
        </div>
      </div>

      <!-- Footer: capability preview + delete/add action -->
      <div class="flex flex-wrap items-center justify-between gap-2 pt-2">
        <div class="flex items-center gap-2 text-micro text-textMuted">
          <span>Available in:</span>
          <span class="gp-chip" data-tone={draftMode === "acp" ? "accent" : "neutral"} data-testid="launcher-availability-pill">
            {availabilityLabel}
          </span>
        </div>

        {#if selectedIndex !== null}
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            data-tone="danger"
            onclick={deleteSelectedProfile}
            data-testid="launcher-delete-btn"
          >
            <Trash2 size={11} />
            <span>Delete launcher</span>
          </button>
        {:else}
          <button type="submit" class="gp-btn" data-size="sm" data-testid="launcher-add-btn">
            <Plus size={11} />
            <span>Add launcher</span>
          </button>
        {/if}
      </div>
    </form>
  </div>
</div>
