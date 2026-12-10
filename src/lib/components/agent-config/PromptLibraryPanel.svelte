<script lang="ts">
  import { onMount } from "svelte";
  import { BookOpen, Lock, Plus, RefreshCw, Save, Trash2 } from "@lucide/svelte";
  import {
    listPromptLibrary,
    renderPromptPreview,
    saveCustomPrompts,
    validateCustomPrompt,
    type BuiltinPromptInfo,
    type CustomPromptArgument,
    type CustomPromptTemplate,
  } from "../../agentConfig/client";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";
  import MarkdownBody from "../MarkdownBody.svelte";

  let {
    active = true,
    selectedName = null,
    onSelect,
    onLibraryChanged,
  }: {
    active?: boolean;
    selectedName?: string | null;
    onSelect?: (name: string) => void;
    onLibraryChanged?: (builtin: BuiltinPromptInfo[], custom: CustomPromptTemplate[]) => void;
  } = $props();

  let builtin = $state<BuiltinPromptInfo[]>([]);
  let custom = $state<CustomPromptTemplate[]>([]);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let loaded = false;

  // Draft state for editing/creating a custom prompt
  let editingOriginalName = $state<string | null>(null);
  let draftName = $state("");
  let draftTitle = $state("");
  let draftDescription = $state("");
  let draftTemplate = $state("");
  let draftArgs = $state<CustomPromptArgument[]>([]);
  let sampleValues = $state<Record<string, string>>({});

  const selectedBuiltin = $derived(
    builtin.find((p) => p.name === selectedName) ?? null,
  );
  const selectedCustom = $derived(
    custom.find((p) => p.name === selectedName) ?? null,
  );
  const builtinNames = $derived(builtin.map((p) => p.name));
  const previewText = $derived(renderPromptPreview(draftTemplate, sampleValues));

  async function load() {
    loading = true;
    error = null;
    try {
      const state = await listPromptLibrary();
      builtin = state.builtin;
      custom = state.custom;
      loaded = true;
      onLibraryChanged?.(builtin, custom);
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
    if (active && !loaded && !loading) void load();
  });

  $effect(() => {
    if (selectedCustom && editingOriginalName !== selectedCustom.name) {
      editingOriginalName = selectedCustom.name;
      draftName = selectedCustom.name;
      draftTitle = selectedCustom.title;
      draftDescription = selectedCustom.description;
      draftTemplate = selectedCustom.template;
      draftArgs = selectedCustom.arguments.map((a) => ({ ...a }));
      sampleValues = {};
    }
  });

  export function startNewPrompt() {
    editingOriginalName = "__new__";
    draftName = "";
    draftTitle = "";
    draftDescription = "";
    draftTemplate = "Review {{target}} and summarize key risks.";
    draftArgs = [{ name: "target", description: "File or branch to inspect", required: true }];
    sampleValues = { target: "src/App.svelte" };
    error = null;
    notice = null;
    onSelect?.("__new__");
  }

  function addArgument() {
    draftArgs = [...draftArgs, { name: "", description: "", required: false }];
  }

  function removeArgument(index: number) {
    draftArgs = draftArgs.filter((_, i) => i !== index);
  }

  async function persistList(nextList: CustomPromptTemplate[], successMessage: string) {
    saving = true;
    error = null;
    notice = null;
    try {
      const res = await saveCustomPrompts(nextList);
      custom = res.custom;
      onLibraryChanged?.(builtin, custom);
      notice = res.list_changed_emitted
        ? `${successMessage} Emitted MCP notifications/prompts/list_changed.`
        : successMessage;
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }

  async function handleSaveCustom(event: SubmitEvent) {
    event.preventDefault();
    const candidate: CustomPromptTemplate = {
      name: draftName.trim(),
      title: draftTitle.trim(),
      description: draftDescription.trim(),
      arguments: draftArgs.map((a) => ({
        name: a.name.trim(),
        description: a.description.trim(),
        required: a.required,
      })),
      template: draftTemplate,
    };
    const invalid = validateCustomPrompt(candidate, builtinNames);
    if (invalid) {
      error = invalid;
      return;
    }
    const filtered = custom.filter((p) => p.name !== editingOriginalName && p.name !== candidate.name);
    const nextList = [...filtered, candidate];
    await persistList(nextList, `Saved prompt "${candidate.name}".`);
    editingOriginalName = candidate.name;
    onSelect?.(candidate.name);
  }

  async function handleDeleteCustom(name: string) {
    const nextList = custom.filter((p) => p.name !== name);
    await persistList(nextList, `Deleted prompt "${name}".`);
    if (editingOriginalName === name) {
      editingOriginalName = null;
      onSelect?.(builtin[0]?.name ?? "");
    }
  }
</script>

<div class="flex flex-col gap-4 h-full min-h-0" data-testid="prompt-library-panel">
  <div class="flex items-start justify-between gap-3 flex-wrap">
    <div>
      <h2 class="text-sm font-semibold text-textPrimary flex items-center gap-1.5">
        <BookOpen size={15} class="text-accent" />
        <span>MCP Prompt Library</span>
      </h2>
      <p class="text-micro text-textMuted mt-0.5">
        Combine Waylode's 4 built-in live repository prompts with user-defined templates stored in
        <code class="font-mono">tools.json</code>. Saving updates the MCP prompt catalog and notifies subscribed clients.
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
        onclick={startNewPrompt}
        data-testid="prompt-new-btn"
      >
        <Plus size={11} />
        <span>New Prompt</span>
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  {#if selectedBuiltin}
    <div class="gp-card p-4 bg-surface flex flex-col gap-3" data-testid="prompt-builtin-detail">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <div>
          <div class="text-sm font-semibold text-textPrimary flex items-center gap-1.5">
            <span>{selectedBuiltin.title}</span>
            <span class="gp-chip" data-tone="neutral">
              <Lock size={10} />
              Built-in
            </span>
          </div>
          <div class="font-mono text-micro text-textMuted mt-0.5">/{selectedBuiltin.name}</div>
        </div>
      </div>

      <p class="text-meta text-textMuted leading-relaxed">{selectedBuiltin.description}</p>

      <div class="flex flex-col gap-1.5">
        <div class="gp-label">Live Repository Facets Embedded</div>
        <div class="flex flex-wrap gap-1.5">
          {#each selectedBuiltin.facets as facet (facet)}
            <span class="gp-chip font-mono" data-tone="accent">waylode://{facet}</span>
          {/each}
        </div>
      </div>

      <div class="flex flex-col gap-1.5">
        <div class="gp-label">Arguments</div>
        <ul class="flex flex-col gap-1">
          {#each selectedBuiltin.arguments as arg (arg.name)}
            <li class="rounded-lg bg-background/60 px-2.5 py-1.5 text-micro flex items-center justify-between gap-2">
              <div>
                <span class="font-mono text-textPrimary font-medium">{arg.name}</span>
                <span class="text-textMuted"> — {arg.description}</span>
              </div>
              <span class="gp-chip" data-tone={arg.required ? "warn" : "neutral"}>
                {arg.required ? "Required" : "Optional"}
              </span>
            </li>
          {/each}
        </ul>
      </div>
    </div>
  {:else if selectedName === "__new__" || selectedCustom}
    <form class="grid grid-cols-1 lg:grid-cols-2 gap-3 flex-1 min-h-0" onsubmit={(e) => void handleSaveCustom(e)}>
      <!-- Left: editor -->
      <div class="gp-card p-3 bg-surface flex flex-col gap-2.5">
        <div class="flex items-center justify-between gap-2">
          <span class="gp-label">
            {selectedName === "__new__" ? "New User Prompt Template" : `Edit /${selectedCustom?.name}`}
          </span>
          <div class="flex items-center gap-1.5">
            {#if selectedCustom}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-tone="danger"
                disabled={saving}
                onclick={() => void handleDeleteCustom(selectedCustom.name)}
                data-testid="prompt-delete-btn"
              >
                <Trash2 size={11} />
                <span>Delete</span>
              </button>
            {/if}
            <button
              type="submit"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={saving}
              data-testid="prompt-save-btn"
            >
              <Save size={11} />
              <span>{saving ? "Saving…" : "Save Prompt"}</span>
            </button>
          </div>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
          <input
            type="text"
            class="gp-field font-mono"
            placeholder="slug-name (e.g. pr-review)"
            bind:value={draftName}
            aria-label="Prompt slug name"
            data-testid="prompt-name-input"
          />
          <input
            type="text"
            class="gp-field"
            placeholder="Title (e.g. PR Review Checklist)"
            bind:value={draftTitle}
            aria-label="Prompt title"
            data-testid="prompt-title-input"
          />
        </div>
        <input
          type="text"
          class="gp-field"
          placeholder="Short description shown in MCP clients"
          bind:value={draftDescription}
          aria-label="Prompt description"
        />

        <!-- Arguments builder -->
        <div class="flex flex-col gap-1.5">
          <div class="flex items-center justify-between">
            <span class="text-micro font-medium text-textPrimary">Arguments (use &#123;&#123;name&#125;&#125; in template)</span>
            <button type="button" class="gp-btn" data-size="sm" onclick={addArgument}>
              <Plus size={10} />
              <span>Add Arg</span>
            </button>
          </div>
          {#each draftArgs as arg, idx (idx)}
            <div class="flex items-center gap-1.5">
              <input
                type="text"
                class="gp-field font-mono w-28"
                placeholder="branch"
                bind:value={arg.name}
                aria-label="Argument name"
              />
              <input
                type="text"
                class="gp-field flex-1"
                placeholder="Description"
                bind:value={arg.description}
                aria-label="Argument description"
              />
              <Checkbox
                label="Req"
                ariaLabel={`Argument ${arg.name || idx + 1} required`}
                checked={arg.required}
                onchange={(v) => (arg.required = v)}
              />
              <button
                type="button"
                class="gp-icon-btn"
                data-size="sm"
                aria-label="Remove argument"
                onclick={() => removeArgument(idx)}
              >
                <Trash2 size={11} />
              </button>
            </div>
          {/each}
        </div>

        <textarea
          class="gp-field-multi flex-1 min-h-48 font-mono text-xs leading-relaxed resize-none"
          placeholder="Write your prompt template using Markdown and &#123;&#123;name&#125;&#125; placeholders…"
          bind:value={draftTemplate}
          aria-label="Prompt template body"
          data-testid="prompt-template-textarea"
        ></textarea>
      </div>

      <!-- Right: live preview -->
      <div class="gp-card p-3 bg-surface flex flex-col gap-2.5 overflow-y-auto">
        <div class="gp-label">Live Template Preview</div>
        {#if draftArgs.length > 0}
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
            {#each draftArgs as arg, idx (idx)}
              {#if arg.name.trim()}
                <input
                  type="text"
                  class="gp-field text-micro"
                  placeholder={`Sample value for {{${arg.name.trim()}}}`}
                  value={sampleValues[arg.name.trim()] ?? ""}
                  oninput={(e) => {
                    sampleValues = {
                      ...sampleValues,
                      [arg.name.trim()]: (e.currentTarget as HTMLInputElement).value,
                    };
                  }}
                />
              {/if}
            {/each}
          </div>
        {/if}
        <div class="rounded-lg border border-edge bg-background p-3 flex-1 overflow-y-auto">
          <MarkdownBody source={previewText} />
        </div>
      </div>
    </form>
  {:else}
    <div class="gp-card p-4 bg-surface text-micro text-textMuted">
      Select a built-in prompt or user template from the left inventory tree, or click <strong>New Prompt</strong> to create one.
    </div>
  {/if}
</div>
