<script lang="ts">
  import { onMount } from "svelte";
  import { BookOpen, Lock, Pencil, Plus, RefreshCw, Save, Trash2 } from "@lucide/svelte";
  import Checkbox from "../Checkbox.svelte";
  import {
    listMcpPrompts,
    saveMcpPrompts,
    validateUserPrompt,
    type BuiltinMcpPrompt,
    type PromptArgument,
    type UserMcpPrompt,
  } from "../../settings/agentHub";
  import { formatError } from "../../ui/formatError";

  let { active = false }: { active?: boolean } = $props();

  let builtins = $state<BuiltinMcpPrompt[]>([]);
  let custom = $state<UserMcpPrompt[]>([]);
  let loaded = $state(false);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  let editingName = $state<string | null>(null);
  let draftName = $state("");
  let draftTitle = $state("");
  let draftDescription = $state("");
  let draftTemplate = $state("");
  let draftArgs = $state<PromptArgument[]>([]);
  let newArgName = $state("");
  let newArgDesc = $state("");
  let newArgRequired = $state(true);

  async function load() {
    if (loading) return;
    loading = true;
    error = null;
    try {
      const view = await listMcpPrompts();
      builtins = view.builtins;
      custom = view.custom;
      loaded = true;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    if (active && !loaded) void load();
  });

  $effect(() => {
    if (active && !loaded) void load();
  });

  function resetDraft() {
    editingName = null;
    draftName = "";
    draftTitle = "";
    draftDescription = "";
    draftTemplate = "";
    draftArgs = [];
    newArgName = "";
    newArgDesc = "";
    newArgRequired = true;
  }

  function startEdit(prompt: UserMcpPrompt) {
    editingName = prompt.name;
    draftName = prompt.name;
    draftTitle = prompt.title;
    draftDescription = prompt.description;
    draftTemplate = prompt.template;
    draftArgs = prompt.arguments.map((a) => ({ ...a }));
    error = null;
    notice = null;
  }

  function addDraftArg() {
    const name = newArgName.trim();
    if (!name) return;
    if (draftArgs.some((a) => a.name === name)) {
      error = `Argument "${name}" already added.`;
      return;
    }
    error = null;
    draftArgs = [
      ...draftArgs,
      { name, description: newArgDesc.trim(), required: newArgRequired },
    ];
    newArgName = "";
    newArgDesc = "";
    newArgRequired = true;
  }

  function removeDraftArg(name: string) {
    draftArgs = draftArgs.filter((a) => a.name !== name);
  }

  async function persistPrompts(nextList: UserMcpPrompt[], successMessage: string) {
    saving = true;
    error = null;
    notice = null;
    try {
      const view = await saveMcpPrompts(nextList);
      builtins = view.builtins;
      custom = view.custom;
      notice = successMessage;
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }

  async function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    const candidate: UserMcpPrompt = {
      name: draftName.trim(),
      title: draftTitle.trim() || draftName.trim(),
      description: draftDescription.trim(),
      template: draftTemplate.trim(),
      arguments: draftArgs,
    };
    const invalid = validateUserPrompt(
      candidate,
      custom.map((p) => p.name),
      builtins.map((p) => p.name),
      editingName,
    );
    if (invalid) {
      error = invalid;
      return;
    }
    const nextList = editingName
      ? custom.map((p) => (p.name === editingName ? candidate : p))
      : [...custom, candidate];
    const action = editingName ? "Updated" : "Saved";
    await persistPrompts(nextList, `${action} prompt "${candidate.name}" in profile config.`);
    if (!error) resetDraft();
  }

  async function handleDelete(name: string) {
    const nextList = custom.filter((p) => p.name !== name);
    await persistPrompts(nextList, `Removed prompt "${name}".`);
    if (editingName === name) resetDraft();
  }
</script>

<div class="flex flex-col gap-4" data-testid="mcp-prompts-tab">
  <div class="flex items-center justify-between gap-2">
    <div>
      <h4 class="gp-label flex items-center gap-1.5">
        <BookOpen size={12} class="text-accent" />
        <span>MCP prompts</span>
      </h4>
      <p class="text-micro text-textMuted">
        Built-in Waylode workflow prompts are read-only. Custom prompts are saved in your profile config and merged into MCP <code class="font-mono">prompts/list</code>.
      </p>
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={loading}
      onclick={() => void load()}
    >
      <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
      <span>Reload</span>
    </button>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  <div class="flex flex-col gap-2">
    <h5 class="gp-label">Built-in prompts ({builtins.length})</h5>
    <ul class="flex flex-col gap-1.5" data-testid="builtin-prompts-list">
      {#each builtins as prompt (prompt.name)}
        <li
          class="gp-card p-2.5 bg-background/40 flex flex-col gap-1"
          data-testid={`builtin-prompt-${prompt.name}`}
        >
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="flex items-center gap-1.5 min-w-0">
              <span class="text-xs font-medium text-textPrimary">{prompt.title}</span>
              <code class="font-mono text-micro text-textMuted">{prompt.name}</code>
            </div>
            <span class="gp-chip" data-tone="neutral">
              <Lock size={9} />
              Built-in
            </span>
          </div>
          <p class="text-micro text-textMuted leading-snug">{prompt.description}</p>
          <div class="flex flex-wrap gap-1 pt-0.5">
            {#each prompt.arguments as arg (arg.name)}
              <span class="gp-chip font-mono" data-tone="neutral">
                {arg.name}{arg.required ? "*" : ""}
              </span>
            {/each}
            {#each prompt.facets as facet (facet)}
              <span class="gp-chip font-mono" data-tone="accent">
                facet:{facet}
              </span>
            {/each}
          </div>
        </li>
      {/each}
    </ul>
  </div>

  <div class="flex flex-col gap-2 pt-2">
    <h5 class="gp-label">Custom prompts ({custom.length})</h5>
    {#if custom.length === 0}
      <p class="text-micro text-textMuted">No custom prompts yet. Create one below to expose it to MCP clients.</p>
    {:else}
      <ul class="flex flex-col gap-1.5" data-testid="custom-prompts-list">
        {#each custom as prompt (prompt.name)}
          <li
            class="gp-card p-2.5 bg-background/40 flex items-start justify-between gap-2"
            data-testid={`custom-prompt-${prompt.name}`}
          >
            <div class="min-w-0 flex-1 flex flex-col gap-1">
              <div class="flex items-center gap-1.5 flex-wrap">
                <span class="text-xs font-medium text-textPrimary">{prompt.title || prompt.name}</span>
                <code class="font-mono text-micro text-textMuted">{prompt.name}</code>
              </div>
              {#if prompt.description}
                <p class="text-micro text-textMuted leading-snug">{prompt.description}</p>
              {/if}
              <pre class="font-mono text-micro text-textMuted bg-background/60 rounded p-1.5 whitespace-pre-wrap break-words max-h-24 overflow-y-auto">{prompt.template}</pre>
              {#if prompt.arguments.length > 0}
                <div class="flex flex-wrap gap-1">
                  {#each prompt.arguments as arg (arg.name)}
                    <span class="gp-chip font-mono" data-tone="neutral">
                      {arg.name}{arg.required ? "*" : ""}
                    </span>
                  {/each}
                </div>
              {/if}
            </div>
            <div class="flex items-center gap-1 shrink-0">
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                aria-label={`Edit ${prompt.name}`}
                onclick={() => startEdit(prompt)}
              >
                <Pencil size={12} />
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                data-tone="danger"
                aria-label={`Delete ${prompt.name}`}
                disabled={saving}
                onclick={() => void handleDelete(prompt.name)}
              >
                <Trash2 size={12} />
              </button>
            </div>
          </li>
        {/each}
      </ul>
    {/if}

    <form class="gp-card p-3 bg-background/40 flex flex-col gap-2" onsubmit={(e) => void handleSubmit(e)}>
      <div class="text-xs font-medium text-textPrimary">
        {editingName ? `Edit prompt "${editingName}"` : "New custom prompt"}
      </div>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
        <input
          type="text"
          class="gp-field"
          placeholder="Name slug (e.g. team-handoff)"
          bind:value={draftName}
          aria-label="Prompt name"
          data-testid="prompt-name-input"
        />
        <input
          type="text"
          class="gp-field"
          placeholder="Title (e.g. Team handoff)"
          bind:value={draftTitle}
          aria-label="Prompt title"
          data-testid="prompt-title-input"
        />
      </div>
      <input
        type="text"
        class="gp-field"
        placeholder="Description shown in MCP clients"
        bind:value={draftDescription}
        aria-label="Prompt description"
        data-testid="prompt-description-input"
      />
      <textarea
        class="gp-field-multi font-mono text-xs min-h-24 resize-y"
        placeholder="Prompt template text. Reference arguments with &#123;&#123;branch&#125;&#125;."
        bind:value={draftTemplate}
        aria-label="Prompt template"
        data-testid="prompt-template-input"
      ></textarea>

      <div class="flex flex-col gap-1.5">
        <div class="text-micro text-textMuted font-medium">Arguments (optional)</div>
        {#if draftArgs.length > 0}
          <ul class="flex flex-wrap gap-1.5">
            {#each draftArgs as arg (arg.name)}
              <li class="gp-chip font-mono flex items-center gap-1" data-tone="neutral">
                <span>{arg.name}{arg.required ? "*" : ""}</span>
                <button
                  type="button"
                  class="text-textMuted hover:text-danger"
                  aria-label={`Remove argument ${arg.name}`}
                  onclick={() => removeDraftArg(arg.name)}
                >
                  ×
                </button>
              </li>
            {/each}
          </ul>
        {/if}
        <div class="flex items-center gap-1.5 flex-wrap">
          <input
            type="text"
            class="gp-field w-36"
            placeholder="Arg name"
            bind:value={newArgName}
            aria-label="Argument name"
          />
          <input
            type="text"
            class="gp-field flex-1 min-w-36"
            placeholder="Arg description"
            bind:value={newArgDesc}
            aria-label="Argument description"
          />
          <Checkbox
            label="Required"
            checked={newArgRequired}
            onchange={(checked) => (newArgRequired = checked)}
          />
          <button type="button" class="gp-btn" data-size="sm" onclick={addDraftArg}>
            <Plus size={11} />
            <span>Add arg</span>
          </button>
        </div>
      </div>

      <div class="flex items-center gap-2 pt-1">
        <button
          type="submit"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={saving}
          data-testid="prompt-save-btn"
        >
          <Save size={11} />
          <span>{saving ? "Saving…" : editingName ? "Save changes" : "Save prompt"}</span>
        </button>
        {#if editingName}
          <button type="button" class="gp-btn" data-size="sm" onclick={resetDraft}>
            Cancel
          </button>
        {/if}
      </div>
    </form>
  </div>
</div>
