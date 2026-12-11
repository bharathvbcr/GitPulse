<script lang="ts">
  import { onMount } from "svelte";
  import { Pencil, Plus, RefreshCw, Save, Terminal, Trash2, X } from "@lucide/svelte";
  import {
    listCustomLaunchers,
    notifyCustomLaunchersUpdated,
    saveCustomLaunchers,
    validateCustomLauncherEnvKey,
    validateCustomLauncherProfile,
    type CustomLauncherMode,
    type CustomLauncherProfile,
  } from "../../settings/platformOps";
  import { formatError } from "../../ui/formatError";

  interface EnvEntryRow {
    id: number;
    key: string;
    value: string;
  }

  let { active = false }: { active?: boolean } = $props();

  let profiles = $state<CustomLauncherProfile[]>([]);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let loaded = false;
  let nextEnvRowId = 1;

  // Draft row (add new profile)
  let draftId = $state("");
  let draftLabel = $state("");
  let draftBinary = $state("");
  let draftArgs = $state("");
  let draftMode = $state<CustomLauncherMode>("terminal");
  let draftReadyPattern = $state("");
  let draftEnvRows = $state<EnvEntryRow[]>([]);

  // Inline edit state for an existing profile
  let editingOriginalId = $state<string | null>(null);
  let editId = $state("");
  let editLabel = $state("");
  let editBinary = $state("");
  let editArgs = $state("");
  let editMode = $state<CustomLauncherMode>("terminal");
  let editReadyPattern = $state("");
  let editEnvRows = $state<EnvEntryRow[]>([]);

  function makeEnvRow(key = "", value = ""): EnvEntryRow {
    const row = { id: nextEnvRowId, key, value };
    nextEnvRowId += 1;
    return row;
  }

  function envMapToRows(env: Record<string, string> | undefined): EnvEntryRow[] {
    return Object.entries(env ?? {}).map(([key, value]) => makeEnvRow(key, value));
  }

  function buildEnvFromRows(
    rows: readonly EnvEntryRow[],
  ): { ok: true; env: Record<string, string> } | { ok: false; error: string } {
    const env: Record<string, string> = {};
    const seen = new Set<string>();
    for (const row of rows) {
      const key = row.key.trim();
      const value = row.value;
      if (!key && !value) continue;
      const keyErr = validateCustomLauncherEnvKey(key);
      if (keyErr) return { ok: false, error: keyErr };
      if (seen.has(key)) {
        return { ok: false, error: `Duplicate environment variable "${key}".` };
      }
      if (value.includes("\0")) {
        return { ok: false, error: `Environment value for "${key}" cannot contain NUL bytes.` };
      }
      seen.add(key);
      env[key] = value;
    }
    return { ok: true, env };
  }

  async function load() {
    loading = true;
    error = null;
    try {
      profiles = await listCustomLaunchers();
      editingOriginalId = null;
      loaded = true;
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
    if (active && !loaded && !loading) void load();
  });

  function startEdit(profile: CustomLauncherProfile) {
    error = null;
    notice = null;
    editingOriginalId = profile.id;
    editId = profile.id;
    editLabel = profile.label;
    editBinary = profile.binary;
    editArgs = profile.args.join(" ");
    editMode = profile.mode;
    editReadyPattern = profile.ready_pattern ?? "";
    editEnvRows = envMapToRows(profile.env);
  }

  function cancelEdit() {
    editingOriginalId = null;
    error = null;
  }

  function commitInlineEdit(): boolean {
    if (editingOriginalId === null) return true;
    const builtEnv = buildEnvFromRows(editEnvRows);
    if (!builtEnv.ok) {
      error = builtEnv.error;
      return false;
    }
    const candidate: CustomLauncherProfile = {
      id: editId.trim(),
      label: editLabel.trim(),
      binary: editBinary.trim(),
      args: editArgs.trim() ? editArgs.trim().split(/\s+/) : [],
      env: builtEnv.env,
      mode: editMode,
      ready_pattern: editReadyPattern.trim() ? editReadyPattern.trim() : null,
    };
    const err = validateCustomLauncherProfile(candidate);
    if (err) {
      error = err;
      return false;
    }
    if (
      candidate.id !== editingOriginalId &&
      profiles.some((p) => p.id === candidate.id)
    ) {
      error = `A custom launcher with id "${candidate.id}" already exists.`;
      return false;
    }
    profiles = profiles.map((p) => (p.id === editingOriginalId ? candidate : p));
    editingOriginalId = null;
    error = null;
    notice = null;
    return true;
  }

  function handleAddProfile(event: SubmitEvent) {
    event.preventDefault();
    const builtEnv = buildEnvFromRows(draftEnvRows);
    if (!builtEnv.ok) {
      error = builtEnv.error;
      return;
    }
    const candidate: CustomLauncherProfile = {
      id: draftId.trim(),
      label: draftLabel.trim(),
      binary: draftBinary.trim(),
      args: draftArgs.trim() ? draftArgs.trim().split(/\s+/) : [],
      env: builtEnv.env,
      mode: draftMode,
      ready_pattern: draftReadyPattern.trim() ? draftReadyPattern.trim() : null,
    };
    const err = validateCustomLauncherProfile(candidate);
    if (err) {
      error = err;
      return;
    }
    if (profiles.some((p) => p.id === candidate.id)) {
      error = `A custom launcher with id "${candidate.id}" already exists.`;
      return;
    }
    error = null;
    notice = null;
    profiles = [...profiles, candidate];
    draftId = "";
    draftLabel = "";
    draftBinary = "";
    draftArgs = "";
    draftReadyPattern = "";
    draftEnvRows = [];
  }

  function removeProfile(id: string) {
    if (editingOriginalId === id) editingOriginalId = null;
    profiles = profiles.filter((p) => p.id !== id);
  }

  async function handleSave() {
    if (editingOriginalId !== null && !commitInlineEdit()) {
      return;
    }
    for (const p of profiles) {
      const invalid = validateCustomLauncherProfile(p);
      if (invalid) {
        error = `${p.id || "(unnamed)"}: ${invalid}`;
        return;
      }
    }
    saving = true;
    error = null;
    notice = null;
    try {
      profiles = await saveCustomLaunchers(profiles);
      notifyCustomLaunchersUpdated(profiles);
      notice = `Saved ${profiles.length} custom launcher profile(s) to tools.json.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex flex-col gap-3" data-testid="custom-launchers-editor">
  <div class="flex items-center justify-between gap-2">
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

  {#if profiles.length > 0}
    <ul class="flex flex-col gap-2">
      {#each profiles as p (p.id)}
        {#if editingOriginalId === p.id}
          <li
            class="gp-card p-3 flex flex-col gap-3 bg-background/40 border-accent/65"
            data-testid="custom-launcher-edit-card"
          >
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-2 min-w-0">
                <span class="text-xs font-medium text-textPrimary truncate">{editLabel.trim() || p.label}</span>
                <span class="font-mono text-micro text-textMuted">({editId.trim() || p.id})</span>
              </div>
              <span class="gp-chip shrink-0" data-tone="accent">Editing</span>
            </div>

            <div class="grid grid-cols-1 sm:grid-cols-2 gap-x-3 gap-y-2">
              <label class="flex flex-col gap-1">
                <span class="text-micro text-textMuted">Launcher ID</span>
                <input
                  type="text"
                  class="gp-field font-mono"
                  bind:value={editId}
                  aria-label="Edit launcher ID"
                  data-testid="edit-launcher-id-input"
                />
              </label>
              <label class="flex flex-col gap-1">
                <span class="text-micro text-textMuted">Label</span>
                <input
                  type="text"
                  class="gp-field"
                  bind:value={editLabel}
                  aria-label="Edit launcher label"
                  data-testid="edit-launcher-label-input"
                />
              </label>
              <label class="flex flex-col gap-1">
                <span class="text-micro text-textMuted">Binary</span>
                <input
                  type="text"
                  class="gp-field font-mono"
                  bind:value={editBinary}
                  aria-label="Edit launcher binary"
                  data-testid="edit-launcher-binary-input"
                />
              </label>
              <label class="flex flex-col gap-1">
                <span class="text-micro text-textMuted">Args</span>
                <input
                  type="text"
                  class="gp-field font-mono"
                  placeholder="Space-separated arguments"
                  bind:value={editArgs}
                  aria-label="Edit launcher args"
                  data-testid="edit-launcher-args-input"
                />
              </label>
              <label class="flex flex-col gap-1">
                <span class="text-micro text-textMuted">Mode</span>
                <select class="gp-select" bind:value={editMode} aria-label="Edit launcher mode" data-testid="edit-launcher-mode-select">
                  <option value="terminal">Terminal PTY</option>
                  <option value="acp">ACP stdio</option>
                </select>
              </label>
              <label class="flex flex-col gap-1">
                <span class="text-micro text-textMuted">Ready regex</span>
                <input
                  type="text"
                  class="gp-field font-mono"
                  placeholder="Optional regex (e.g. ^ready>)"
                  bind:value={editReadyPattern}
                  aria-label="Edit ready pattern"
                  data-testid="edit-launcher-ready-input"
                />
              </label>
            </div>

            <div class="flex flex-col gap-1.5 pt-1">
              <span class="text-micro text-textMuted">Environment variables</span>
              {#if editEnvRows.length > 0}
                <div class="border border-border rounded-lg overflow-hidden bg-background/60" data-testid="edit-env-table">
                  <div class="grid grid-cols-[1fr_1fr_28px] items-center bg-surface/60 px-2 py-1 text-micro text-textMuted">
                    <span>Key</span>
                    <span>Value</span>
                    <span></span>
                  </div>
                  <div class="flex flex-col gap-1 py-1">
                  {#each editEnvRows as row (row.id)}
                    <div class="grid grid-cols-[1fr_1fr_28px] items-center gap-1.5 px-2 py-0.5" data-testid="edit-env-row">
                      <input
                        type="text"
                        class="gp-field font-mono text-micro"
                        data-size="sm"
                        placeholder="ENV_KEY"
                        aria-label="Environment variable key"
                        bind:value={row.key}
                      />
                      <input
                        type="text"
                        class="gp-field font-mono text-micro"
                        data-size="sm"
                        placeholder="value"
                        aria-label="Environment variable value"
                        bind:value={row.value}
                      />
                      <button
                        type="button"
                        class="gp-icon-btn"
                        data-size="sm"
                        data-tone="danger"
                        aria-label={`Remove environment variable ${row.key || "row"}`}
                        onclick={() => (editEnvRows = editEnvRows.filter((item) => item.id !== row.id))}
                      >
                        <X size={11} />
                      </button>
                    </div>
                  {/each}
                  </div>
                </div>
              {/if}
              <div class="flex items-center justify-between gap-2 pt-0.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="ghost"
                  data-size="sm"
                  data-testid="edit-add-env-btn"
                  onclick={() => (editEnvRows = [...editEnvRows, makeEnvRow()])}
                >
                  <Plus size={11} />
                  <span>Add variable</span>
                </button>
                <div class="flex items-center gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    data-testid="edit-cancel-btn"
                    onclick={cancelEdit}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-testid="edit-done-btn"
                    onclick={() => commitInlineEdit()}
                  >
                    Done
                  </button>
                </div>
              </div>
            </div>
          </li>
        {:else}
          <li class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40" data-testid="custom-launcher-row">
            <div class="min-w-0">
              <div class="flex flex-wrap items-center gap-1.5 text-xs font-medium text-textPrimary">
                <span>{p.label}</span>
                <span class="font-mono text-micro text-textMuted">({p.id})</span>
                <span class="gp-chip" data-tone="neutral">{p.mode}</span>
                {#if Object.keys(p.env ?? {}).length > 0}
                  <span class="gp-chip" data-tone="neutral">
                    {Object.keys(p.env).length} env
                  </span>
                {/if}
              </div>
              <div class="text-micro font-mono text-textMuted truncate">{p.binary} {p.args.join(" ")}</div>
            </div>
            <div class="flex items-center gap-1 shrink-0">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                aria-label={`Edit ${p.label}`}
                data-testid={`edit-launcher-btn-${p.id}`}
                onclick={() => startEdit(p)}
              >
                <Pencil size={11} />
                <span>Edit</span>
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                data-tone="danger"
                aria-label={`Remove ${p.label}`}
                onclick={() => removeProfile(p.id)}
              >
                <Trash2 size={12} />
              </button>
            </div>
          </li>
        {/if}
      {/each}
    </ul>
  {:else}
    <p class="text-micro text-textMuted">No custom CLI launchers configured.</p>
  {/if}

  <form class="flex flex-col gap-2 pt-1" onsubmit={handleAddProfile}>
    <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
      <input type="text" class="gp-field" placeholder="ID slug (e.g. opencode)" bind:value={draftId} aria-label="Launcher ID" data-testid="launcher-id-input" />
      <input type="text" class="gp-field" placeholder="Label (e.g. OpenCode)" bind:value={draftLabel} aria-label="Launcher label" data-testid="launcher-label-input" />
      <input type="text" class="gp-field" placeholder="Binary (e.g. opencode)" bind:value={draftBinary} aria-label="Launcher binary" data-testid="launcher-binary-input" />
      <input type="text" class="gp-field" placeholder="Args (space-separated)" bind:value={draftArgs} aria-label="Launcher args" />
      <select class="gp-select" bind:value={draftMode} aria-label="Launcher mode">
        <option value="terminal">Terminal PTY</option>
        <option value="acp">ACP stdio JSON-RPC</option>
      </select>
      <div class="flex items-center gap-2">
        <input type="text" class="gp-field flex-1" placeholder="Ready regex (optional)" bind:value={draftReadyPattern} aria-label="Ready pattern" />
        <button type="submit" class="gp-btn" data-size="sm" data-testid="launcher-add-btn">
          <Plus size={11} />
          <span>Add</span>
        </button>
      </div>
    </div>

    <div class="flex flex-col gap-1.5">
      {#if draftEnvRows.length > 0}
        <div class="border border-border rounded-lg overflow-hidden bg-background/60" data-testid="draft-env-table">
          <div class="grid grid-cols-[1fr_1fr_28px] items-center bg-surface/60 px-2 py-1 text-micro text-textMuted">
            <span>Env key</span>
            <span>Env value</span>
            <span></span>
          </div>
          <div class="flex flex-col gap-1 py-1">
          {#each draftEnvRows as row (row.id)}
            <div class="grid grid-cols-[1fr_1fr_28px] items-center gap-1.5 px-2 py-0.5" data-testid="draft-env-row">
              <input
                type="text"
                class="gp-field font-mono text-micro"
                data-size="sm"
                placeholder="ENV_KEY"
                aria-label="New environment variable key"
                bind:value={row.key}
              />
              <input
                type="text"
                class="gp-field font-mono text-micro"
                data-size="sm"
                placeholder="value"
                aria-label="New environment variable value"
                bind:value={row.value}
              />
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                data-tone="danger"
                aria-label={`Remove new environment variable ${row.key || "row"}`}
                onclick={() => (draftEnvRows = draftEnvRows.filter((item) => item.id !== row.id))}
              >
                <X size={11} />
              </button>
            </div>
          {/each}
          </div>
        </div>
      {/if}
      <div class="flex items-center">
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          data-testid="draft-add-env-btn"
          onclick={() => (draftEnvRows = [...draftEnvRows, makeEnvRow()])}
        >
          <Plus size={11} />
          <span>Add variable</span>
        </button>
      </div>
    </div>
  </form>
</div>
