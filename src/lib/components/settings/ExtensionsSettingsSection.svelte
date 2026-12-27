<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onMount } from "svelte";
  import Plus from "@lucide/svelte/icons/plus";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import CheckCircle2 from "@lucide/svelte/icons/check-circle-2";
  import { contributes, extensionStore } from "../../vscode/extensionStore";
  import { contributionLines, enableShown, useExtensionTheme } from "../../vscode/extensionActions";
  import type { ExtensionTheme, InstalledExtensionView } from "../../vscode/types";

  let source = $state("");
  let busy = $state(false);
  let feedback = $state("");
  let failure = $state("");

  onMount(() => {
    void extensionStore.refresh();
  });

  /** One change at a time; `work` answers with what to say when it is done. */
  async function run(work: () => Promise<string>) {
    if (busy) return;
    busy = true;
    feedback = "";
    failure = "";
    try {
      feedback = await work();
    } catch (error) {
      failure = error instanceof Error ? error.message : String(error);
    } finally {
      busy = false;
    }
  }

  const install = () =>
    run(async () => {
      await extensionStore.install(source.trim());
      source = "";
      return "Installed. It stays off until you enable it below.";
    });

  const enable = (extension: InstalledExtensionView) =>
    run(async () => {
      const refused = await enableShown(extension);
      if (refused) throw new Error(refused);
      return `${extension.contributions.display_name} is on.`;
    });

  const turnOff = (extension: InstalledExtensionView) =>
    run(async () => {
      await extensionStore.setEnabled(extension.contributions.id, false);
      return `${extension.contributions.display_name} is off.`;
    });

  const uninstall = (extension: InstalledExtensionView) =>
    run(async () => {
      await extensionStore.uninstall(extension.contributions.id);
      return `${extension.contributions.display_name} was uninstalled.`;
    });

  const applyTheme = (theme: ExtensionTheme) =>
    run(async () => {
      const used = await useExtensionTheme(theme);
      if (!used.ok) throw new Error(used.reason);
      return used.message;
    });
</script>

<div class="flex flex-col gap-4">
  <section class="gp-card p-4 flex flex-col gap-3">
    <div class="flex items-start justify-between gap-3">
      <div class="min-w-0">
        <h3 class="gp-label">Install from a .vsix file</h3>
        <p class="text-meta text-textPrimary mt-1" data-testid="extensions-scope">
          Waylode reads an extension's themes, snippets and language settings. It does not run extension code, so
          commands, panels, debuggers and language servers from an extension will not work here.
        </p>
      </div>
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        disabled={busy}
        onclick={() => void extensionStore.refresh()}
        title="Read the installed extensions again"
      >
        <RefreshCw size={12} />
        <span>Refresh</span>
      </button>
    </div>

    <form
      class="flex items-center gap-2"
      onsubmit={(event) => {
        event.preventDefault();
        if (source.trim()) void install();
      }}
    >
      <input
        type="text"
        bind:value={source}
        aria-label="Path to a .vsix file"
        placeholder="Path to a .vsix file on this computer"
        class="gp-field flex-1 min-w-0 text-xs"
        data-size="sm"
      />
      <button type="submit" class="gp-btn-primary shrink-0" data-size="sm" disabled={busy || !source.trim()}>
        <Plus size={12} />
        <span>Install</span>
      </button>
    </form>

    {#if feedback}
      <div role="status" class="text-micro text-ok">{feedback}</div>
    {/if}
    {#if failure}
      <div role="alert" class="text-micro text-danger">{failure}</div>
    {/if}
    {#if $extensionStore.state_error}
      <div role="alert" class="text-micro text-warn" data-testid="extensions-state-error">
        {$extensionStore.state_error}. Every extension is off until you enable it again.
      </div>
    {/if}
    {#if $extensionStore.safe_mode}
      <div role="status" class="text-micro text-warn">
        Safe Mode is on, so no extension is in use. You can leave Safe Mode in Settings → Mods.
      </div>
    {/if}
    {#if $extensionStore.extensions_dir}
      <div class="text-micro text-textMuted font-mono truncate" title={$extensionStore.extensions_dir}>
        Directory: {$extensionStore.extensions_dir}
      </div>
    {/if}
  </section>

  {#if $extensionStore.read_error}
    <div role="alert" class="gp-notice text-meta" data-tone="danger" data-testid="extensions-read-error">
      <div class="min-w-0">
        <div class="font-medium">Couldn't read your extensions, so none is in use.</div>
        <div class="text-textMuted">{$extensionStore.read_error}</div>
      </div>
    </div>
  {:else if $extensionStore.extensions.length === 0}
    <div class="gp-card p-4 text-meta text-textMuted">No extensions installed.</div>
  {:else}
    {#each $extensionStore.extensions as extension (extension.contributions.id)}
      {@const from = extension.contributions}
      {@const inUse = contributes(extension, $extensionStore)}
      {@const lines = contributionLines(from)}
      <section class="gp-card p-4 flex flex-col gap-2.5" aria-label={from.display_name} data-extension={from.id}>
        <div class="flex items-start justify-between gap-3">
          <div class="min-w-0">
            <div class="flex items-center gap-2 flex-wrap">
              <span class="text-xs font-semibold text-textPrimary">{from.display_name}</span>
              <span class="gp-chip text-micro">v{from.version}</span>
              {#if inUse}
                <span class="gp-chip text-micro" data-tone="ok">On</span>
              {:else if extension.needs_consent}
                <span class="gp-chip text-micro" data-tone="warn">Needs review</span>
              {:else}
                <span class="gp-chip text-micro">Off</span>
              {/if}
            </div>
            <div class="text-micro text-textMuted font-mono truncate" title={from.id}>{from.id}</div>
            {#if from.description}
              <p class="text-micro text-textMuted mt-0.5">{from.description}</p>
            {/if}
          </div>
          <div class="flex items-center gap-2 shrink-0">
            {#if extension.enabled && !extension.needs_consent}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void turnOff(extension)}>
                Turn off
              </button>
            {/if}
            <button
              type="button"
              class="gp-icon-btn text-textMuted hover:text-danger"
              title="Uninstall {from.display_name}"
              aria-label="Uninstall {from.display_name}"
              disabled={busy}
              onclick={() => void uninstall(extension)}
            >
              <Trash2 size={13} />
            </button>
          </div>
        </div>

        <!-- Two columns of equal weight: what will not work matters as much as what will. -->
        <div class="grid gap-3 text-meta sm:grid-cols-2">
          <div class="min-w-0" data-testid="extension-uses">
            <h4 class="font-medium text-textPrimary">What Waylode uses</h4>
            {#if from.themes.length === 0 && lines.length === 0}
              <p class="text-textMuted">Nothing. This extension only ships parts Waylode does not use.</p>
            {/if}
            <ul class="flex flex-col gap-1.5 mt-1">
              {#each from.themes as theme, i (i)}
                <li class="flex items-center justify-between gap-2">
                  <span class="min-w-0 truncate" title={theme.label}>
                    {theme.label} <span class="text-textMuted">({theme.appearance} theme)</span>
                  </span>
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    disabled={busy || !inUse}
                    title={inUse ? `Use ${theme.label}` : "Enable the extension to use its themes"}
                    aria-label="Use this theme: {theme.label}"
                    onclick={() => void applyTheme(theme)}
                  >
                    Use this theme
                  </button>
                </li>
              {/each}
              {#each lines as line (line.title)}
                <li>
                  <span>{line.title}</span>
                  <span class="text-textMuted break-words">{line.detail}</span>
                </li>
              {/each}
            </ul>
          </div>
          <div class="min-w-0" data-testid="extension-not-supported">
            <h4 class="font-medium text-warn">What will not work</h4>
            {#if from.not_supported.length === 0}
              <p class="text-textMuted">Nothing: Waylode uses everything this extension declares.</p>
            {:else}
              <ul class="list-disc pl-4 mt-1 text-textPrimary">
                {#each from.not_supported as part, i (i)}
                  <li>{part}</li>
                {/each}
              </ul>
            {/if}
          </div>
        </div>

        {#if extension.error}
          <div role="alert" class="text-micro text-danger">{extension.error}</div>
        {:else if !extension.enabled || extension.needs_consent}
          <div
            class="rounded-lg border border-warn bg-warn/10 p-2.5 flex items-center justify-between gap-3"
            data-waylode-protected="true"
            data-testid="extension-consent"
          >
            <div class="min-w-0 text-micro">
              <div class="font-medium text-textPrimary">
                Enabling accepts exactly these files. If they change, the extension turns itself off.
              </div>
              <div class="font-mono text-textMuted break-all">SHA-256: {extension.content_sha256}</div>
            </div>
            <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={busy} onclick={() => void enable(extension)}>
              <CheckCircle2 size={12} />
              <span>Enable</span>
            </button>
          </div>
        {/if}
      </section>
    {/each}
  {/if}
</div>
