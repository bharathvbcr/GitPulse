<script lang="ts">
  import { onMount } from "svelte";
  import { ShieldAlert, ShieldCheck, RefreshCw, Plus, Trash, CircleCheck } from "@lucide/svelte";
  import { modStore } from "../../mods/modStore";
  import Checkbox from "../Checkbox.svelte";
  import ErrorNotice from "../ErrorNotice.svelte";
  import { formatError } from "../../ui/formatError";
  import FormField from "../FormField.svelte";
  import { MOD_CHANGED_MESSAGE, describeSlotNode, unchangedSinceShown } from "../../mods/consent";
  import type { InstalledModView } from "../../mods/types";
  import { askConfirm } from "../../stores/modalStore";

  let installSource = $state("");
  let busy = $state(false);
  let feedback = $state<string | null>(null);
  let errorMsg = $state<string | null>(null);

  onMount(() => {
    void modStore.refresh();
  });

  async function install() {
    const src = installSource.trim();
    if (!src || busy) return;
    busy = true;
    errorMsg = null;
    feedback = null;
    try {
      await modStore.install(src);
      installSource = "";
      feedback = "Mod installed and verified.";
    } catch (e) {
      errorMsg = formatError(e, "settings:mods");
    } finally {
      busy = false;
    }
  }

  /**
   * Turning a mod on approves the card the person is looking at. The files are
   * read again first: when they no longer hash to what the card shows, nothing
   * is approved and the card is redrawn from the fresh read.
   */
  async function enableShown(mod: InstalledModView) {
    if (busy) return;
    busy = true;
    errorMsg = null;
    feedback = null;
    try {
      const fresh = await modStore.refresh();
      if (!unchangedSinceShown(mod, fresh)) {
        errorMsg = MOD_CHANGED_MESSAGE;
        return;
      }
      await modStore.setEnabled(mod.manifest.id, true, mod.contentSha256);
    } catch (e) {
      errorMsg = formatError(e, "settings:mods");
    } finally {
      busy = false;
    }
  }

  async function disableMod(mod: InstalledModView) {
    if (busy) return;
    busy = true;
    errorMsg = null;
    feedback = null;
    try {
      await modStore.setEnabled(mod.manifest.id, false);
    } catch (e) {
      errorMsg = formatError(e, "settings:mods");
    } finally {
      busy = false;
    }
  }

  async function uninstallMod(mod: InstalledModView) {
    if (busy) return;
    busy = true;
    errorMsg = null;
    feedback = null;
    try {
      const confirmed = await askConfirm({
        title: `Uninstall "${mod.manifest.name}"?`,
        message: "This removes the mod files from your mods directory. You can reinstall it later.",
        confirmLabel: "Uninstall",
        destructive: true,
      });
      if (!confirmed) return;
      await modStore.uninstall(mod.manifest.id);
      feedback = `Uninstalled "${mod.manifest.name}".`;
    } catch (e) {
      errorMsg = formatError(e, "settings:mods");
    } finally {
      busy = false;
    }
  }

  async function toggleSafeMode(enable: boolean) {
    if (busy) return;
    busy = true;
    errorMsg = null;
    feedback = null;
    try {
      await modStore.setSafeMode(enable, enable ? "Toggled from Settings → Mods" : undefined);
    } catch (e) {
      errorMsg = formatError(e, "settings:mods");
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-4">
  <section class="gp-card p-4 flex flex-col gap-3">
    <div class="flex items-center justify-between gap-3">
      <div>
        <div class="flex items-center gap-2">
          <h3 class="gp-label">Safe Mode &amp; Runtime Guard</h3>
          {#if $modStore.safeMode}
            <span class="gp-chip text-micro" data-tone="warn">
              <ShieldAlert size={11} />
              Safe Mode Active
            </span>
          {:else}
            <span class="gp-chip text-micro" data-tone="ok">
              <ShieldCheck size={11} />
              Mods Enabled
            </span>
          {/if}
        </div>
        <p class="text-micro text-textMuted mt-0.5">
          {$modStore.error ?? $modStore.safeModeReason ?? "A mod stays off until you enable it. Enabling it approves exactly the files shown here; if they change, it switches itself off again."}
        </p>
      </div>
      <div class="flex items-center gap-2 shrink-0">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy || $modStore.loading}
          onclick={() => void modStore.refresh()}
          title="Refresh mods directory"
        >
          <RefreshCw size={12} class={$modStore.loading ? "animate-spin" : ""} />
          <span>Refresh</span>
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy}
          onclick={() => void toggleSafeMode(!$modStore.safeMode)}
        >
          {$modStore.safeMode ? "Exit Safe Mode" : "Enter Safe Mode"}
        </button>
      </div>
    </div>

    <div class="flex items-end gap-2">
      <FormField label="Mod source" class="flex-1 min-w-0">
        {#snippet children({ id })}
          <input
            {id}
            type="text"
            bind:value={installSource}
            placeholder="Local mod directory, .waylode-mod.json / .wmod path, or https:// repository URL"
            class="gp-field w-full text-xs"
            data-size="sm"
          />
        {/snippet}
      </FormField>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={busy || !installSource.trim()}
        onclick={() => void install()}
      >
        <Plus size={12} />
        <span>Install mod</span>
      </button>
    </div>

    {#if feedback}
      <div class="text-micro text-ok" role="status">{feedback}</div>
    {/if}
    {#if errorMsg}
      <ErrorNotice message={errorMsg} compact onDismiss={() => (errorMsg = null)} testId="mods-settings-error" />
    {/if}
    {#if $modStore.stateError}
      <div class="text-micro text-warn" data-testid="mods-state-error">
        {$modStore.stateError}. Every mod is off until you enable it again.
      </div>
    {/if}
    {#if $modStore.modsDir}
      <div class="text-micro text-textMuted font-mono truncate" title={$modStore.modsDir}>
        Directory: {$modStore.modsDir}
      </div>
    {/if}
  </section>

  {#if !$modStore.initialized || ($modStore.loading && $modStore.mods.length === 0)}
    <div class="gp-card p-4 text-meta text-textMuted" role="status">
      Loading mods…
    </div>
  {:else if $modStore.mods.length === 0}
    <div class="gp-card p-4 text-meta text-textMuted">
      No mods installed yet. Install a declarative <code class="font-mono">waylode-mod/1</code> bundle or directory above.
    </div>
  {:else}
    <div class="flex flex-col gap-2.5">
      {#each $modStore.mods as mod (mod.installDir)}
        <div class="gp-card p-4 flex flex-col gap-2">
          <div class="flex items-start justify-between gap-3">
            <div class="min-w-0">
              <div class="flex items-center gap-2 flex-wrap">
                <span class="text-xs font-semibold text-textPrimary">{mod.manifest.name}</span>
                <span class="gp-chip text-micro">v{mod.manifest.version}</span>
                <span class="gp-chip text-micro">Tier {mod.manifest.tier}</span>
                {#if mod.active}
                  <span class="gp-chip text-micro" data-tone="ok">Active</span>
                {:else if mod.needsConsent}
                  <span class="gp-chip text-micro" data-tone="warn">Needs SHA-256 Consent</span>
                {:else if mod.blockedByFeatures.length > 0}
                  <span class="gp-chip text-micro" data-tone="warn">Blocked ({mod.blockedByFeatures.join(", ")})</span>
                {:else if !mod.enabled}
                  <span class="gp-chip text-micro">Disabled</span>
                {/if}
              </div>
              {#if mod.manifest.description}
                <p class="text-micro text-textMuted mt-0.5">{mod.manifest.description}</p>
              {/if}
            </div>
            <div class="flex items-center gap-2 shrink-0">
              <Checkbox
                checked={mod.enabled}
                disabled={busy}
                ariaLabel="Enable mod {mod.manifest.name}"
                onchange={(next) => {
                  if (next) {
                    void enableShown(mod);
                  } else {
                    void disableMod(mod);
                  }
                }}
              />
              <button
                type="button"
                class="gp-icon-btn text-textMuted hover:text-danger"
                title="Uninstall {mod.manifest.name}"
                aria-label="Uninstall {mod.manifest.name}"
                disabled={busy}
                onclick={() => void uninstallMod(mod)}
              >
                <Trash size={13} />
              </button>
            </div>
          </div>

          <!-- What turning the mod on approves: exactly these files, by hash. -->
          <details class="text-micro" open={!mod.enabled} data-testid="mod-consent-{mod.manifest.id}">
            <summary class="cursor-pointer text-textMuted">What enabling approves</summary>
            <div class="mt-1 flex flex-col gap-1.5">
              <div>
                <span class="font-medium text-textPrimary">CSS</span>
                {#if mod.cssBytes === null || mod.cssBytes === undefined}
                  <span class="text-textMuted">none</span>
                {:else}
                  <span class="text-textMuted">{mod.cssBytes} bytes (it can only change colours, borders, shadows, fonts and padding inside the app's panes)</span>
                  {#if mod.sanitizedCss}
                    <pre
                      class="mt-0.5 max-h-48 overflow-auto rounded-lg border border-edge bg-background/60 p-2 font-mono text-textMuted whitespace-pre"
                      tabindex="0"
                      aria-label="Full CSS of {mod.manifest.name}"
                      data-testid="mod-css-{mod.manifest.id}">{mod.sanitizedCss}</pre>
                  {:else}
                    <span class="text-textMuted"> — nothing in it would apply</span>
                  {/if}
                {/if}
              </div>
              <div>
                <span class="font-medium text-textPrimary">Palette commands</span>
                {#if mod.manifest.palette_commands.length === 0}
                  <span class="text-textMuted">none</span>
                {:else}
                  <ul class="list-disc pl-4 text-textMuted">
                    {#each mod.manifest.palette_commands as cmd, i (`${cmd.id}:${i}`)}
                      <li>{cmd.label} → <span class="font-mono">{cmd.action_id}</span></li>
                    {/each}
                  </ul>
                {/if}
              </div>
              <div>
                <span class="font-medium text-textPrimary">Status-bar, title-bar, and sidebar slots</span>
                {#if mod.manifest.slots.length === 0}
                  <span class="text-textMuted">none</span>
                {:else}
                  <ul class="list-disc pl-4 text-textMuted">
                    {#each mod.manifest.slots as slot, idx (`${slot.id}:${idx}`)}
                      <li class="min-w-0 break-words">
                        <span class="font-mono">{slot.slot}</span>: {describeSlotNode(slot.node)}
                      </li>
                    {/each}
                  </ul>
                {/if}
              </div>
              <div class="font-mono text-textMuted truncate" title={mod.contentSha256}>
                SHA-256: {mod.contentSha256}
              </div>
            </div>
          </details>

          {#if mod.needsConsent}
            <div class="rounded-lg border border-warn bg-warn/10 p-2.5 flex items-center justify-between gap-3">
              <div class="min-w-0 text-micro">
                <div class="font-medium text-warn">{mod.consentReason ?? "Requires explicit approval"}</div>
                <div class="font-mono text-textMuted truncate" title={mod.contentSha256}>
                  SHA-256: {mod.contentSha256}
                </div>
              </div>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                disabled={busy}
                onclick={() => void enableShown(mod)}
              >
                <CircleCheck size={12} />
                <span>Approve hash</span>
              </button>
            </div>
          {/if}

          {#if mod.error}
            <div class="text-micro text-danger" role="alert">{mod.error}</div>
          {/if}
          {#if mod.cssWarnings.length > 0}
            <div class="text-micro text-warn">
              CSS sanitizer notes: {mod.cssWarnings.join(" · ")}
            </div>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>
