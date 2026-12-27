<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Which agent, and which of its models: the two fields the delegate form and
   * "Continue with another agent" share. An agent that cannot be used is
   * listed with the reason, not left out.
   */
  import { agentModelCatalogs, loadAgentModels } from "../../terminal/agentModelCatalog";
  import { providerId, type ProviderChoice, type ProviderOption } from "../../mavi/providers";
  import MaviProviderIcon from "./MaviProviderIcon.svelte";

  let {
    options,
    choice = $bindable(null),
    model = $bindable(""),
    disabled = false,
  }: {
    options: readonly ProviderOption[];
    choice?: ProviderChoice | null;
    model?: string;
    disabled?: boolean;
  } = $props();

  const uid = $props.id();

  let launcher = $derived(choice && choice.backend !== "acp" ? choice.backend : null);
  $effect(() => {
    if (launcher) void loadAgentModels(launcher);
  });
  let catalog = $derived(launcher ? $agentModelCatalogs[launcher] : undefined);
  let models = $derived(catalog?.status === "ready" ? catalog.catalog.models : (catalog?.previous?.models ?? []));

  function pick(option: ProviderOption) {
    if (choice && providerId(choice) === providerId(option)) return;
    choice = { backend: option.backend, launcherId: option.launcherId };
    // A model name belongs to one agent; carried over it would be refused.
    model = "";
  }
</script>

<fieldset class="mavi-agent-fields" {disabled}>
  <legend class="gp-label mb-1">Agent</legend>
  <div class="mavi-agent-grid">
    {#each options as option (providerId(option))}
      {@const picked = !!choice && providerId(choice) === providerId(option)}
      <label class="mavi-agent-option rounded-lg flex items-start gap-2" data-picked={picked} data-off={!option.available}>
        <input
          type="radio"
          class="mt-0.5"
          name="{uid}-agent"
          checked={picked}
          disabled={!option.available}
          onchange={() => pick(option)}
        />
        <span class="min-w-0 flex-1">
          <span class="flex items-center gap-1.5 text-xs text-textPrimary min-w-0">
            <MaviProviderIcon backend={option.backend} size={13} />
            <span class="truncate">{option.label}</span>
          </span>
          {#if option.reason}<span class="block text-micro text-textMuted mt-0.5">{option.reason}</span>{/if}
        </span>
      </label>
    {/each}
  </div>
</fieldset>

<label class="grid gap-1 min-w-0">
  <span class="gp-label">Model</span>
  <input
    class="gp-field font-mono w-full"
    bind:value={model}
    list="{uid}-models"
    placeholder="The agent's own default"
    autocomplete="off"
    spellcheck="false"
    {disabled}
  />
  <datalist id="{uid}-models">
    {#each models as entry (entry.id)}<option value={entry.id}>{entry.label ?? entry.id}</option>{/each}
  </datalist>
</label>

<style>
  .mavi-agent-fields {
    min-width: 0;
  }
  .mavi-agent-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
    gap: 6px;
  }
  .mavi-agent-option {
    padding: 7px 10px;
    border: 1px solid var(--gp-edge-soft);
    cursor: pointer;
  }
  .mavi-agent-option input {
    accent-color: rgb(var(--c-accent));
  }
  .mavi-agent-option[data-picked="true"] {
    border-color: rgb(var(--c-accent) / 0.65);
    background: rgb(var(--c-accent) / 0.06);
  }
  .mavi-agent-option[data-off="true"] {
    cursor: default;
    opacity: 0.65;
  }
  .mavi-agent-option:has(input:focus-visible) {
    outline: 2px solid rgb(var(--c-accent));
    outline-offset: 1px;
  }
  .mavi-agent-option input:focus-visible {
    outline: none;
  }
</style>
