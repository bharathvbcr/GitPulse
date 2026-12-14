<script lang="ts">
  import { Check, Copy, RotateCcw, Save, Wand2 } from "@lucide/svelte";
  import { settingsStore } from "../../stores/settingsStore";
  import { interfaceStore, type InterfacePrefs } from "../../stores/interfaceStore";
  import { themeStore, type ThemePreference } from "../../stores/themeStore";
  import { toastStore } from "../../stores/toastStore";

  interface Props {
    path: string;
    initialJson: string;
    onSaved?: () => void;
  }

  let { path, initialJson, onSaved }: Props = $props();

  let draft = $state("");
  let copied = $state(false);
  let saving = $state(false);
  let lastSyncedSource = $state("");

  $effect(() => {
    if (initialJson !== lastSyncedSource) {
      draft = initialJson;
      lastSyncedSource = initialJson;
    }
  });

  let validation = $derived.by(() => {
    try {
      const parsed: unknown = JSON.parse(draft || "{}");
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        return { ok: false as const, error: "Root value must be a JSON object." };
      }
      return { ok: true as const, value: parsed as Record<string, unknown> };
    } catch (err) {
      return {
        ok: false as const,
        error: err instanceof Error ? err.message : "Invalid JSON syntax.",
      };
    }
  });

  let dirty = $derived(draft !== lastSyncedSource);
  let displayPath = $derived(path || "~/.config/waylode/settings.json");

  function formatJson() {
    if (!validation.ok) return;
    draft = JSON.stringify(validation.value, null, 2);
  }

  function revertDraft() {
    draft = lastSyncedSource;
  }

  async function copyPath() {
    try {
      await navigator.clipboard?.writeText(displayPath);
      copied = true;
      setTimeout(() => {
        copied = false;
      }, 1500);
    } catch {
      /* ignore */
    }
  }

  async function saveJson() {
    if (!validation.ok || saving) return;
    saving = true;
    try {
      const payload = validation.value;
      const snap = await settingsStore.patch(payload);
      // Also project interface/theme fields locally when running in browser/test preview.
      if (!snap) {
        if (payload.interface && typeof payload.interface === "object" && !Array.isArray(payload.interface)) {
          interfaceStore.applySettingsPatch(payload.interface as Partial<InterfacePrefs>);
        }
        if (payload.theme && typeof payload.theme === "object" && !Array.isArray(payload.theme)) {
          const mode = (payload.theme as Record<string, unknown>).mode;
          if (mode === "system" || mode === "light" || mode === "dark") {
            themeStore.setPreference(mode as ThemePreference);
          }
        }
      }
      const formatted = JSON.stringify(payload, null, 2);
      draft = formatted;
      lastSyncedSource = formatted;
      toastStore.success("Saved settings.json");
      onSaved?.();
    } catch (err) {
      toastStore.error(err instanceof Error ? err.message : "Could not save settings.json");
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex-1 min-h-0 flex flex-col p-4 gap-3" data-testid="settings-json-editor">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="flex items-center gap-2 min-w-0">
      <span class="font-mono text-meta font-semibold text-textMain">settings.json</span>
      <span class="font-mono text-micro text-textMuted truncate" title={displayPath}>
        {displayPath}
      </span>
    </div>
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="gp-btn text-micro inline-flex items-center gap-1"
        data-size="sm"
        onclick={copyPath}
      >
        {#if copied}
          <Check class="w-3 h-3 text-success" />
          Copied
        {:else}
          <Copy class="w-3 h-3" />
          Copy path
        {/if}
      </button>
      <button
        type="button"
        class="gp-btn text-micro inline-flex items-center gap-1"
        data-size="sm"
        disabled={!validation.ok}
        onclick={formatJson}
      >
        <Wand2 class="w-3 h-3" />
        Format
      </button>
      <button
        type="button"
        class="gp-btn text-micro inline-flex items-center gap-1"
        data-size="sm"
        disabled={!dirty}
        onclick={revertDraft}
      >
        <RotateCcw class="w-3 h-3" />
        Revert
      </button>
      <button
        type="button"
        class="gp-btn gp-btn-primary text-micro inline-flex items-center gap-1"
        data-size="sm"
        disabled={!validation.ok || !dirty || saving}
        onclick={saveJson}
      >
        <Save class="w-3 h-3" />
        {saving ? "Saving…" : "Save changes"}
      </button>
    </div>
  </div>

  <div
    class={`px-3 py-1.5 rounded-md text-micro border ${
      validation.ok
        ? "border-edge bg-surfaceHover/40 text-textMuted"
        : "border-danger bg-danger/10 text-danger"
    }`}
    role="status"
    data-testid="json-editor-status"
  >
    {#if validation.ok}
      Valid JSON · edits apply atomically to <span class="font-mono">settings.json</span> and live-reload all stores.
    {:else}
      {validation.error}
    {/if}
  </div>

  <textarea
    class="flex-1 min-h-[320px] w-full rounded-md border border-borderSubtle bg-surface p-3 font-mono text-meta leading-relaxed text-textMain focus:outline-none focus:border-accent resize-none"
    aria-label="settings.json editor"
    spellcheck="false"
    bind:value={draft}
  ></textarea>
</div>
