<script lang="ts">
  import { RotateCcw } from "@lucide/svelte";
  import SettingToggle from "../SettingToggle.svelte";
  import SettingSegment from "../SettingSegment.svelte";
  import { interfaceStore, type InterfacePrefs } from "../../stores/interfaceStore";
  import { settingsStore } from "../../stores/settingsStore";
  import { isSettingModified, type SettingEntry } from "../../ui/settingsCatalog";

  interface Props {
    entry: SettingEntry;
    prefs: InterfacePrefs;
    hidden?: boolean;
    disabled?: boolean;
    onchange?: (value: unknown) => void;
  }

  let { entry, prefs, hidden = false, disabled = false, onchange }: Props = $props();

  let currentValue = $derived(entry.prefKey ? prefs[entry.prefKey] : entry.defaultValue);
  let modified = $derived(isSettingModified(entry, prefs));

  function updateValue(next: unknown) {
    if (onchange) {
      onchange(next);
      return;
    }
    if (entry.prefKey) {
      interfaceStore.applySettingsPatch({ [entry.prefKey]: next } as Partial<InterfacePrefs>);
    }
  }

  function resetOne() {
    if (entry.defaultValue === undefined) return;
    if (entry.prefKey) {
      interfaceStore.applySettingsPatch({
        [entry.prefKey]: entry.defaultValue,
      } as Partial<InterfacePrefs>);
    }
    void settingsStore.reset([entry.key]);
  }
</script>

<div
  data-setting={entry.id}
  data-modified={modified ? "true" : undefined}
  {hidden}
  class="flex flex-col gap-1.5 py-1"
>
  {#if entry.control === "switch"}
    <div class="flex items-start gap-2">
      <div class="flex-1 min-w-0">
        <SettingToggle
          label={entry.label}
          description={entry.description ?? ""}
          ariaLabel={entry.ariaLabel ?? entry.label}
          checked={Boolean(currentValue)}
          {disabled}
          onchange={(next) => updateValue(next)}
        />
      </div>
      {#if modified}
        <div class="flex items-center gap-1.5 pt-0.5 shrink-0">
          <span
            class="w-1.5 h-1.5 rounded-full bg-accent shrink-0"
            title="Modified from default"
            aria-label="Modified from default"
          ></span>
          <button
            type="button"
            class="gp-btn text-micro text-textMuted hover:text-textMain inline-flex items-center gap-1"
            data-size="sm"
            data-reset-setting={entry.id}
            onclick={resetOne}
            title={`Reset ${entry.label} to default`}
          >
            <RotateCcw class="w-3 h-3" />
            Reset
          </button>
        </div>
      {/if}
    </div>
  {:else if entry.control === "segment" && entry.options}
    <div class="flex items-center justify-between gap-2">
      <div class="flex items-center gap-1.5 min-w-0">
        {#if modified}
          <span
            class="w-1.5 h-1.5 rounded-full bg-accent shrink-0"
            title="Modified from default"
            aria-label="Modified from default"
          ></span>
        {/if}
        <span class="text-body font-medium text-textMain truncate">{entry.label}</span>
      </div>
      {#if modified}
        <button
          type="button"
          class="gp-btn text-micro text-textMuted hover:text-textMain inline-flex items-center gap-1 shrink-0"
          data-size="sm"
          data-reset-setting={entry.id}
          onclick={resetOne}
          title={`Reset ${entry.label} to default`}
        >
          <RotateCcw class="w-3 h-3" />
          Reset
        </button>
      {/if}
    </div>
    <SettingSegment
      ariaLabel={entry.ariaLabel ?? entry.label}
      options={entry.options.map((opt) => ({
        value: String(opt.value),
        label: opt.label,
      }))}
      value={String(currentValue)}
      onselect={(selected) => {
        const matched = entry.options?.find((opt) => String(opt.value) === selected);
        updateValue(matched ? matched.value : selected);
      }}
    />
    {#if entry.description}
      <p class="text-micro text-textMuted">{entry.description}</p>
    {/if}
  {/if}
</div>
