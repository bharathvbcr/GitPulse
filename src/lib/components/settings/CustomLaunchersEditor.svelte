<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import Plus from "@lucide/svelte/icons/plus";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Save from "@lucide/svelte/icons/save";
  import Terminal from "@lucide/svelte/icons/terminal";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import {
    listCustomLaunchers,
    saveCustomLaunchers,
    validateCustomLauncherProfile,
    type CustomLauncherMode,
    type CustomLauncherProfile,
  } from "../../settings/platformOps";
  import { terminalLaunchers } from "../../terminal/customLaunchers";
  import { formatError } from "../../ui/formatError";

  let { active = false }: { active?: boolean } = $props();

  let profiles = $state<CustomLauncherProfile[]>([]);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let loaded = false;

  // Draft row
  let draftId = $state("");
  let draftLabel = $state("");
  let draftBinary = $state("");
  let draftArgs = $state("");
  let draftMode = $state<CustomLauncherMode>("terminal");
  let draftReadyPattern = $state("");

  async function load() {
    loading = true;
    error = null;
    try {
      profiles = await listCustomLaunchers();
      terminalLaunchers.publish(profiles);
      loaded = true;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    // A failed read waits for Reload: retrying on every rejection would loop forever.
    if (active && !loaded && !loading && !error) void load();
  });

  function handleAddProfile(event: SubmitEvent) {
    event.preventDefault();
    const candidate: CustomLauncherProfile = {
      id: draftId.trim(),
      label: draftLabel.trim(),
      binary: draftBinary.trim(),
      args: draftArgs.trim() ? draftArgs.trim().split(/\s+/) : [],
      env: {},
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
  }

  function removeProfile(id: string) {
    profiles = profiles.filter((p) => p.id !== id);
  }

  async function handleSave() {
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
      terminalLaunchers.publish(profiles);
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
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading}
        onclick={() => void load()}
        data-testid="custom-launchers-reload-btn"
      >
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

  {#if loading}
    <p class="text-micro text-textMuted" role="status" data-testid="custom-launchers-loading">
      Loading custom CLI launchers…
    </p>
  {:else if profiles.length > 0}
    <ul class="flex flex-col gap-1.5">
      {#each profiles as p (p.id)}
        <li class="gp-card p-2 flex items-center justify-between gap-2 bg-background/40" data-testid="custom-launcher-row">
          <div class="min-w-0">
            <div class="text-xs font-medium text-textPrimary">
              {p.label} <span class="font-mono text-micro text-textMuted">({p.id})</span>
              <span class="gp-chip ml-1" data-tone="neutral">{p.mode}</span>
            </div>
            <div class="text-micro font-mono text-textMuted truncate">{p.binary} {p.args.join(" ")}</div>
          </div>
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
        </li>
      {/each}
    </ul>
  {:else if !error}
    <p class="text-micro text-textMuted">No custom CLI launchers configured.</p>
  {/if}

  <form class="grid grid-cols-1 sm:grid-cols-2 gap-2 pt-1" onsubmit={handleAddProfile}>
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
  </form>
</div>
