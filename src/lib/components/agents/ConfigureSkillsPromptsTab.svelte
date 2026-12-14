<script lang="ts">
  /**
   * Skills & Prompts browser:
   * - Searchable read-only viewer for all 12 bundled SKILL.md files.
   * - Browser + local-override editor for the 4 built-in MCP prompts, plus
   *   create/edit/delete for user-defined custom prompts served by waylode-mcp.
   */
  import {
    AlertTriangle,
    BookOpen,
    Clipboard,
    Plus,
    RotateCcw,
    Save,
    Search,
    Sparkles,
    Trash2,
  } from "@lucide/svelte";
  import {
    deleteCustomPrompt,
    listSkillsAndPrompts,
    resetPromptOverride,
    saveCustomPrompt,
    savePromptOverride,
    type BuiltinPromptInfo,
    type BundledSkill,
    type CustomPromptDef,
    type SkillsAndPromptsSnapshot,
  } from "../../agents/configureClient";
  import { copyText } from "../../desktop/clipboard";
  import { askConfirm } from "../../stores/modalStore";
  import { toastStore } from "../../stores/toastStore";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";

  let section = $state<"skills" | "prompts">("skills");
  let snapshot = $state<SkillsAndPromptsSnapshot | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);

  // Bundled skills browser
  let skillQuery = $state("");
  let selectedSkillId = $state<string>("insights");

  // Prompts editor state
  let selectedPromptKind = $state<"builtin" | "custom" | "new">("builtin");
  let selectedPromptName = $state<string>("waylode_preflight");
  let editName = $state("");
  let editTitle = $state("");
  let editDescription = $state("");
  let editInstructions = $state("");
  let editFacets = $state<string[]>([]);

  const filteredSkills = $derived.by(() => {
    const all = snapshot?.skills ?? [];
    const q = skillQuery.trim().toLowerCase();
    if (!q) return all;
    return all.filter(
      (s) =>
        s.id.toLowerCase().includes(q) ||
        s.plugin_slug.toLowerCase().includes(q) ||
        s.antigravity_slug.toLowerCase().includes(q) ||
        s.title.toLowerCase().includes(q) ||
        s.description.toLowerCase().includes(q) ||
        s.content.toLowerCase().includes(q),
    );
  });

  const activeSkill = $derived<BundledSkill | null>(
    filteredSkills.find((s) => s.id === selectedSkillId) ?? filteredSkills[0] ?? null,
  );

  const activeBuiltin = $derived<BuiltinPromptInfo | null>(
    selectedPromptKind === "builtin"
      ? (snapshot?.builtin_prompts.find((p) => p.name === selectedPromptName) ?? null)
      : null,
  );

  const hasActiveOverride = $derived(
    selectedPromptKind === "builtin" &&
      Boolean(snapshot?.overrides[selectedPromptName]),
  );

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function loadBuiltinIntoEditor(prompt: BuiltinPromptInfo, snap: SkillsAndPromptsSnapshot) {
    const ov = snap.overrides[prompt.name];
    selectedPromptKind = "builtin";
    selectedPromptName = prompt.name;
    editName = prompt.name;
    editTitle = ov?.title ?? prompt.title;
    editDescription = ov?.description ?? prompt.description;
    editInstructions = ov?.instructions ?? prompt.default_instructions;
    editFacets = ov?.facets ? [...ov.facets] : [...prompt.facets];
  }

  function loadCustomIntoEditor(prompt: CustomPromptDef) {
    selectedPromptKind = "custom";
    selectedPromptName = prompt.name;
    editName = prompt.name;
    editTitle = prompt.title;
    editDescription = prompt.description;
    editInstructions = prompt.instructions;
    editFacets = [...prompt.facets];
  }

  function startNewCustomPrompt() {
    selectedPromptKind = "new";
    selectedPromptName = "";
    editName = "";
    editTitle = "";
    editDescription = "";
    editInstructions = "Inspect {{repo_path}} and summarize key risks before editing.";
    editFacets = ["context"];
  }

  function toggleFacet(facet: string) {
    if (editFacets.includes(facet)) {
      editFacets = editFacets.filter((f) => f !== facet);
    } else {
      editFacets = [...editFacets, facet];
    }
  }

  async function refresh() {
    loading = true;
    error = null;
    try {
      const next = await listSkillsAndPrompts();
      snapshot = next;
      if (next.builtin_prompts.length > 0 && selectedPromptKind === "builtin") {
        const target =
          next.builtin_prompts.find((p) => p.name === selectedPromptName) ??
          next.builtin_prompts[0]!;
        loadBuiltinIntoEditor(target, next);
      }
    } catch (cause) {
      error = failure("load", "bundled skills and MCP prompts", cause);
    } finally {
      loading = false;
    }
  }

  async function copySkillMarkdown() {
    if (!activeSkill) return;
    const ok = await copyText(activeSkill.content);
    if (ok) toastStore.success(`Copied ${activeSkill.plugin_slug} SKILL.md`);
  }

  async function saveCurrentPrompt() {
    if (saving || !snapshot) return;
    saving = true;
    error = null;
    try {
      if (selectedPromptKind === "builtin" && activeBuiltin) {
        const next = await savePromptOverride(activeBuiltin.name, {
          title: editTitle.trim() !== activeBuiltin.title ? editTitle.trim() : null,
          description:
            editDescription.trim() !== activeBuiltin.description ? editDescription.trim() : null,
          instructions:
            editInstructions.trim() !== activeBuiltin.default_instructions.trim()
              ? editInstructions.trim()
              : null,
          facets:
            editFacets.join(",") !== activeBuiltin.facets.join(",") ? [...editFacets] : null,
        });
        snapshot = next;
        const refreshed = next.builtin_prompts.find((p) => p.name === activeBuiltin.name);
        if (refreshed) loadBuiltinIntoEditor(refreshed, next);
        toastStore.success(`Saved local override for ${activeBuiltin.name}`);
      } else {
        const promptDef: CustomPromptDef = {
          name: editName.trim(),
          title: editTitle.trim() || editName.trim(),
          description: editDescription.trim(),
          instructions: editInstructions.trim(),
          arguments: [
            {
              name: "repo_path",
              description: "Absolute path to the git repository",
              required: true,
            },
          ],
          facets: [...editFacets],
        };
        const next = await saveCustomPrompt(promptDef);
        snapshot = next;
        const saved = next.custom_prompts.find((c) => c.name === promptDef.name);
        if (saved) loadCustomIntoEditor(saved);
        toastStore.success(`Saved custom prompt ${promptDef.name}`);
      }
    } catch (cause) {
      error = failure("save", "MCP prompt", cause);
    } finally {
      saving = false;
    }
  }

  async function resetCurrentOverride() {
    if (!activeBuiltin || saving) return;
    const ok = await askConfirm({
      title: `Reset ${activeBuiltin.name}?`,
      message: "Remove your local override and restore Waylode's built-in prompt definition?",
      confirmLabel: "Reset override",
    });
    if (!ok) return;
    saving = true;
    error = null;
    try {
      const next = await resetPromptOverride(activeBuiltin.name);
      snapshot = next;
      const refreshed = next.builtin_prompts.find((p) => p.name === activeBuiltin.name);
      if (refreshed) loadBuiltinIntoEditor(refreshed, next);
      toastStore.success(`Restored built-in ${activeBuiltin.name}`);
    } catch (cause) {
      error = failure("reset", activeBuiltin.name, cause);
    } finally {
      saving = false;
    }
  }

  async function deleteCurrentCustom() {
    if (selectedPromptKind !== "custom" || !selectedPromptName || saving) return;
    const ok = await askConfirm({
      title: `Delete ${selectedPromptName}?`,
      message: "Remove this custom prompt from your local MCP prompt catalog?",
      confirmLabel: "Delete prompt",
    });
    if (!ok) return;
    saving = true;
    error = null;
    try {
      const next = await deleteCustomPrompt(selectedPromptName);
      snapshot = next;
      if (next.builtin_prompts[0]) {
        loadBuiltinIntoEditor(next.builtin_prompts[0], next);
      }
      toastStore.success(`Deleted ${selectedPromptName}`);
    } catch (cause) {
      error = failure("delete", selectedPromptName, cause);
    } finally {
      saving = false;
    }
  }

  $effect(() => {
    void refresh();
  });
</script>

<div class="flex-1 flex flex-col min-h-0 p-4 gap-3" data-testid="agents-configure-skills-prompts">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="gp-segmented" role="group" aria-label="Skills or MCP prompts">
      <button
        type="button"
        class="gp-seg-btn inline-flex items-center gap-1.5"
        data-active={section === "skills"}
        data-testid="configure-sub-skills"
        onclick={() => (section = "skills")}
      >
        <BookOpen size={12} aria-hidden="true" />
        <span>Bundled Skills ({snapshot?.skills.length ?? 12})</span>
      </button>
      <button
        type="button"
        class="gp-seg-btn inline-flex items-center gap-1.5"
        data-active={section === "prompts"}
        data-testid="configure-sub-prompts"
        onclick={() => (section = "prompts")}
      >
        <Sparkles size={12} aria-hidden="true" />
        <span>
          MCP Prompts ({(snapshot?.builtin_prompts.length ?? 4) + (snapshot?.custom_prompts.length ?? 0)})
        </span>
      </button>
    </div>

    {#if snapshot?.config_path && section === "prompts"}
      <span class="text-micro text-textMuted font-mono truncate max-w-md" title={snapshot.config_path}>
        {snapshot.config_path}
      </span>
    {/if}
  </div>

  {#if error}
    <div class="gp-notice flex items-center gap-2" data-tone="danger" role="alert">
      <AlertTriangle size={13} class="shrink-0" aria-hidden="true" />
      <span>{error}</span>
    </div>
  {/if}

  {#if loading && !snapshot}
    <Skeleton variant="card" />
  {:else if snapshot && section === "skills"}
    <div class="flex-1 min-h-0 grid grid-cols-1 lg:grid-cols-[280px_minmax(0,1fr)] gap-3">
      <aside class="gp-card p-3 flex flex-col gap-2 min-h-0">
        <div class="relative">
          <Search size={12} class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted" />
          <input
            type="text"
            class="gp-field w-full pl-7 text-micro"
            placeholder="Search 12 bundled skills…"
            data-testid="skills-search-input"
            bind:value={skillQuery}
          />
        </div>
        <ul class="flex-1 min-h-0 overflow-y-auto flex flex-col gap-1" role="listbox" aria-label="Bundled skills">
          {#each filteredSkills as skill (skill.id)}
            {@const active = activeSkill?.id === skill.id}
            <li>
              <button
                type="button"
                class="w-full text-left rounded-lg px-2.5 py-2 border transition-colors {active
                  ? 'bg-accent/12 border-accent/35 text-textPrimary'
                  : 'border-transparent hover:bg-background/70 text-textMuted'}"
                data-testid="bundled-skill-item"
                data-skill-id={skill.id}
                onclick={() => (selectedSkillId = skill.id)}
              >
                <div class="font-mono text-micro font-medium text-textPrimary truncate">
                  {skill.plugin_slug}
                </div>
                <div class="text-micro text-textMuted truncate">{skill.antigravity_slug}</div>
              </button>
            </li>
          {/each}
        </ul>
      </aside>

      <section class="gp-card p-4 flex flex-col gap-2.5 min-h-0">
        {#if activeSkill}
          <div class="flex flex-wrap items-start justify-between gap-2 pb-1">
            <div class="min-w-0">
              <div class="flex items-center gap-2 flex-wrap">
                <h3 class="text-meta font-medium text-textPrimary font-mono">{activeSkill.plugin_slug}</h3>
                <span class="gp-chip font-mono" data-size="inline" data-tone="neutral">
                  {activeSkill.antigravity_slug}
                </span>
                <span class="gp-chip" data-size="inline" data-tone="neutral">Read-only</span>
              </div>
              {#if activeSkill.description}
                <p class="text-micro text-textMuted mt-1">{activeSkill.description}</p>
              {/if}
            </div>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1 shrink-0"
              data-size="sm"
              onclick={() => void copySkillMarkdown()}
            >
              <Clipboard size={11} aria-hidden="true" />
              <span>Copy SKILL.md</span>
            </button>
          </div>
          <pre
            class="flex-1 min-h-72 overflow-auto rounded-lg border border-border/35 bg-background/70 p-3 font-mono text-micro leading-relaxed whitespace-pre-wrap break-words text-textPrimary"
            data-testid="bundled-skill-content"
          >{activeSkill.content}</pre>
        {:else}
          <div class="flex-1 flex items-center justify-center text-meta text-textMuted">
            No bundled skill matches your search.
          </div>
        {/if}
      </section>
    </div>
  {:else if snapshot && section === "prompts"}
    <div class="flex-1 min-h-0 grid grid-cols-1 lg:grid-cols-[280px_minmax(0,1fr)] gap-3">
      <aside class="gp-card p-3 flex flex-col gap-2 min-h-0 overflow-y-auto">
        <div class="flex items-center justify-between gap-2">
          <h3 class="gp-label">Built-in &amp; custom prompts</h3>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1"
            data-size="sm"
            data-testid="new-custom-prompt-btn"
            onclick={startNewCustomPrompt}
          >
            <Plus size={11} aria-hidden="true" />
            <span>New</span>
          </button>
        </div>

        <ul class="flex flex-col gap-1">
          {#each snapshot.builtin_prompts as prompt (prompt.name)}
            {@const overridden = Boolean(snapshot.overrides[prompt.name])}
            {@const active = selectedPromptKind === "builtin" && selectedPromptName === prompt.name}
            <li>
              <button
                type="button"
                class="w-full text-left rounded-lg px-2.5 py-2 border transition-colors {active
                  ? 'bg-accent/12 border-accent/35 text-textPrimary'
                  : 'border-transparent hover:bg-background/70 text-textMuted'}"
                data-testid="mcp-prompt-item"
                data-prompt-name={prompt.name}
                onclick={() => loadBuiltinIntoEditor(prompt, snapshot!)}
              >
                <div class="font-mono text-micro text-textPrimary truncate">{prompt.name}</div>
                <div class="mt-1 flex items-center gap-1.5">
                  <span
                    class="gp-chip"
                    data-size="inline"
                    data-tone={overridden ? "accent" : "neutral"}
                  >
                    {overridden ? "Overridden" : "Built-in"}
                  </span>
                </div>
              </button>
            </li>
          {/each}

          {#each snapshot.custom_prompts as prompt (prompt.name)}
            {@const active = selectedPromptKind === "custom" && selectedPromptName === prompt.name}
            <li>
              <button
                type="button"
                class="w-full text-left rounded-lg px-2.5 py-2 border transition-colors {active
                  ? 'bg-accent/12 border-accent/35 text-textPrimary'
                  : 'border-transparent hover:bg-background/70 text-textMuted'}"
                data-testid="mcp-prompt-item"
                data-prompt-name={prompt.name}
                onclick={() => loadCustomIntoEditor(prompt)}
              >
                <div class="font-mono text-micro text-textPrimary truncate">{prompt.name}</div>
                <div class="mt-1 flex items-center gap-1.5">
                  <span class="gp-chip" data-size="inline" data-tone="ok">Custom</span>
                </div>
              </button>
            </li>
          {/each}
        </ul>
      </aside>

      <section class="gp-card p-4 flex flex-col gap-3 min-h-0 overflow-y-auto">
        <div class="flex flex-wrap items-center justify-between gap-2 pb-1">
          <div>
            <h3 class="text-meta font-medium text-textPrimary">
              {#if selectedPromptKind === "new"}
                Create custom MCP prompt
              {:else if selectedPromptKind === "builtin"}
                Override <span class="font-mono">{selectedPromptName}</span>
              {:else}
                Edit custom prompt <span class="font-mono">{selectedPromptName}</span>
              {/if}
            </h3>
            <p class="text-micro text-textMuted">
              Saved locally and served live by <span class="font-mono">waylode-mcp</span> to connected agents.
            </p>
          </div>
          <div class="flex items-center gap-1.5">
            {#if selectedPromptKind === "builtin" && hasActiveOverride}
              <button
                type="button"
                class="gp-btn inline-flex items-center gap-1"
                data-variant="ghost"
                data-size="sm"
                data-testid="reset-prompt-override-btn"
                disabled={saving}
                onclick={() => void resetCurrentOverride()}
              >
                <RotateCcw size={11} aria-hidden="true" />
                <span>Reset to default</span>
              </button>
            {/if}
            {#if selectedPromptKind === "custom"}
              <button
                type="button"
                class="gp-btn inline-flex items-center gap-1"
                data-variant="ghost"
                data-size="sm"
                disabled={saving}
                onclick={() => void deleteCurrentCustom()}
              >
                <Trash2 size={11} aria-hidden="true" />
                <span>Delete</span>
              </button>
            {/if}
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1"
              data-variant="primary"
              data-size="sm"
              data-testid="save-prompt-btn"
              disabled={saving || !editInstructions.trim() || (selectedPromptKind === "new" && !editName.trim())}
              onclick={() => void saveCurrentPrompt()}
            >
              <Save size={11} aria-hidden="true" />
              <span>{saving ? "Saving…" : "Save"}</span>
            </button>
          </div>
        </div>

        <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            <span>Prompt name</span>
            <input
              type="text"
              class="gp-field font-mono text-micro"
              readonly={selectedPromptKind !== "new"}
              placeholder="team-preflight"
              bind:value={editName}
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted">
            <span>Title</span>
            <input
              type="text"
              class="gp-field text-micro"
              placeholder="Preflight before editing"
              bind:value={editTitle}
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted md:col-span-2">
            <span>Description</span>
            <input
              type="text"
              class="gp-field text-micro"
              placeholder="Shown in the agent's prompt picker"
              bind:value={editDescription}
            />
          </label>
          <label class="flex flex-col gap-1 text-micro text-textMuted md:col-span-2">
            <span>Instructions template (supports repository path placeholders)</span>
            <textarea
              class="gp-field-multi font-mono text-micro min-h-40 leading-relaxed"
              data-testid="prompt-instructions-textarea"
              bind:value={editInstructions}
            ></textarea>
          </label>
        </div>

        <div class="flex flex-col gap-1.5">
          <span class="text-micro text-textMuted">Live Waylode facets embedded with this prompt</span>
          <div class="flex flex-wrap gap-1.5">
            {#each snapshot.available_facets as facet (facet)}
              {@const checked = editFacets.includes(facet)}
              <button
                type="button"
                class="gp-btn font-mono"
                data-size="sm"
                data-variant={checked ? "primary" : "ghost"}
                aria-pressed={checked}
                onclick={() => toggleFacet(facet)}
              >
                {facet}
              </button>
            {/each}
          </div>
        </div>
      </section>
    </div>
  {/if}
</div>
