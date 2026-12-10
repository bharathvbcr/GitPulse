<script lang="ts">
  import {
    AlertCircle,
    Check,
    Code2,
    FileDiff,
    Paintbrush,
    Plus,
    Redo2,
    ShieldAlert,
    Trash2,
    Undo2,
    X,
  } from "@lucide/svelte";
  import type {
    DomMutation,
    ElementStyleInspection,
    MatchedCssRule,
    MutationJournalState,
  } from "../browser/browserSession";

  export type DrawerTab = "styles" | "html" | "diff";

  let {
    inspection,
    journal,
    repoPath = null,
    busy = false,
    error = null,
    appliedFiles = [],
    initialTab = "styles",
    onMutate,
    onUndo,
    onRedo,
    onApplySourceDiff,
    onClose,
  }: {
    inspection: ElementStyleInspection | null;
    journal: MutationJournalState | null;
    repoPath?: string | null;
    busy?: boolean;
    error?: string | null;
    appliedFiles?: string[];
    initialTab?: DrawerTab;
    onMutate: (mutation: DomMutation) => Promise<void> | void;
    onUndo: () => Promise<void> | void;
    onRedo: () => Promise<void> | void;
    onApplySourceDiff: (confirmed: boolean) => Promise<void> | void;
    onClose: () => void;
  } = $props();

  let selectedTab = $state<DrawerTab | null>(null);
  const activeTab = $derived<DrawerTab>(selectedTab ?? initialTab);
  let textDraft = $state("");
  let newStyleProp = $state("");
  let newStyleValue = $state("");
  let newAttrName = $state("");
  let newAttrValue = $state("");
  let confirmWrite = $state(false);
  let lastSelector = "";

  $effect(() => {
    const nextSelector = inspection?.selector ?? "";
    if (nextSelector !== lastSelector) {
      lastSelector = nextSelector;
      textDraft = inspection?.text ?? "";
    } else if (inspection && textDraft !== inspection.text && !busy) {
      textDraft = inspection.text;
    }
  });

  $effect(() => {
    if ((journal?.source_diffs.length ?? 0) === 0) {
      confirmWrite = false;
    }
  });

  const activeMutationCount = $derived(journal?.active_count ?? 0);
  const appliableDiffCount = $derived(
    (journal?.source_diffs ?? []).filter((d) => d.appliable).length,
  );
  const canApplyDiff = $derived(
    Boolean(repoPath) && appliableDiffCount > 0 && confirmWrite && !busy,
  );

  function submitInlineStyle(property: string, value: string) {
    if (!inspection || !property.trim()) return;
    void onMutate({
      kind: "set_inline_style",
      selector: inspection.selector,
      property: property.trim(),
      value: value.trim(),
    });
  }

  function addInlineStyle(event: Event) {
    event.preventDefault();
    if (!inspection || !newStyleProp.trim()) return;
    submitInlineStyle(newStyleProp, newStyleValue);
    newStyleProp = "";
    newStyleValue = "";
  }

  function submitRuleProperty(rule: MatchedCssRule, property: string, value: string) {
    if (!property.trim()) return;
    void onMutate({
      kind: "set_css_rule_property",
      style_sheet_id: rule.style_sheet_id,
      selector_text: rule.selector_text,
      property: property.trim(),
      value: value.trim(),
      source_file: rule.source_location?.file ?? null,
      source_line: rule.source_location?.line ?? null,
    });
  }

  function submitText(event: Event) {
    event.preventDefault();
    if (!inspection) return;
    void onMutate({
      kind: "set_text",
      selector: inspection.selector,
      text: textDraft,
    });
  }

  function submitAttribute(name: string, value: string | null) {
    if (!inspection || !name.trim()) return;
    void onMutate({
      kind: "set_attribute",
      selector: inspection.selector,
      name: name.trim(),
      value,
    });
  }

  function addAttribute(event: Event) {
    event.preventDefault();
    if (!inspection || !newAttrName.trim()) return;
    submitAttribute(newAttrName, newAttrValue);
    newAttrName = "";
    newAttrValue = "";
  }

  function handleApplyDiff() {
    if (!canApplyDiff) return;
    void onApplySourceDiff(true);
    confirmWrite = false;
  }

  function diffLineClass(line: string): string {
    if (line.startsWith("+") && !line.startsWith("+++")) return "bg-emerald-500/15 text-emerald-300";
    if (line.startsWith("-") && !line.startsWith("---")) return "bg-danger/15 text-danger";
    if (line.startsWith("@@")) return "text-accent";
    return "text-textMuted";
  }
</script>

<section
  class="shrink-0 flex flex-col border-t border-border bg-surface text-text min-h-[210px] max-h-[52%] h-[260px]"
  aria-label="Design Studio Inspector"
  data-testid="design-studio-drawer"
>
  <header class="shrink-0 flex items-center justify-between gap-2 px-2.5 h-8 border-b border-border bg-background/70">
    <div class="flex items-center gap-1.5 min-w-0">
      <div class="flex items-center gap-0.5" role="tablist" aria-label="Design Studio panels">
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "styles"}
          class="gp-btn text-micro! px-2! py-0.5! {activeTab === 'styles' ? 'bg-accent/15 text-accent border-accent/40' : 'text-textMuted'}"
          data-size="sm"
          data-testid="studio-tab-styles"
          onclick={() => (selectedTab = "styles")}
        >
          <Paintbrush size={11} />
          <span>Styles</span>
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "html"}
          class="gp-btn text-micro! px-2! py-0.5! {activeTab === 'html' ? 'bg-accent/15 text-accent border-accent/40' : 'text-textMuted'}"
          data-size="sm"
          data-testid="studio-tab-html"
          onclick={() => (selectedTab = "html")}
        >
          <Code2 size={11} />
          <span>HTML</span>
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "diff"}
          class="gp-btn text-micro! px-2! py-0.5! {activeTab === 'diff' ? 'bg-accent/15 text-accent border-accent/40' : 'text-textMuted'}"
          data-size="sm"
          data-testid="studio-tab-diff"
          onclick={() => (selectedTab = "diff")}
        >
          <FileDiff size={11} />
          <span>Source Diff</span>
          {#if activeMutationCount > 0}
            <span class="gp-chip text-micro ml-0.5" data-tone="ok" data-testid="studio-mutation-count">
              {activeMutationCount}
            </span>
          {/if}
        </button>
      </div>

      {#if inspection}
        <span class="font-mono text-micro text-textMuted truncate max-w-[220px]" title={inspection.selector} data-testid="studio-selected-selector">
          &lt;{inspection.tag}&gt; {inspection.selector}
        </span>
        {#if inspection.component_source}
          <span
            class="gp-chip font-mono text-micro shrink-0"
            data-tone="neutral"
            title={inspection.component_source.source_url}
            data-testid="studio-component-source"
          >
            {inspection.component_source.file}:{inspection.component_source.line}
          </span>
        {/if}
      {/if}
    </div>

    <div class="flex items-center gap-1 shrink-0">
      <button
        type="button"
        class="gp-icon-btn"
        aria-label="Undo edit"
        title="Undo last Design Studio edit"
        data-testid="studio-undo"
        disabled={!journal?.can_undo || busy}
        onclick={() => void onUndo()}
      >
        <Undo2 size={12} />
      </button>
      <button
        type="button"
        class="gp-icon-btn"
        aria-label="Redo edit"
        title="Redo Design Studio edit"
        data-testid="studio-redo"
        disabled={!journal?.can_redo || busy}
        onclick={() => void onRedo()}
      >
        <Redo2 size={12} />
      </button>
      <button
        type="button"
        class="gp-icon-btn"
        aria-label="Close Design Studio drawer"
        title="Close Design Studio drawer"
        data-testid="studio-close"
        onclick={onClose}
      >
        <X size={12} />
      </button>
    </div>
  </header>

  {#if error}
    <div class="shrink-0 flex items-center gap-1.5 px-2.5 py-1 bg-danger/10 text-danger text-micro border-b border-danger/20" role="alert" data-testid="studio-error">
      <AlertCircle size={12} class="shrink-0" />
      <span class="truncate">{error}</span>
    </div>
  {/if}

  {#if inspection?.is_sensitive_input}
    <div class="shrink-0 flex items-center gap-1.5 px-2.5 py-1 bg-amber-500/10 text-amber-300 text-micro border-b border-amber-500/20" role="status" data-testid="studio-sensitive-warning">
      <ShieldAlert size={12} class="shrink-0" />
      <span>Password and credential inputs are protected by Design Studio policy and cannot be mutated.</span>
    </div>
  {/if}

  <div class="flex-1 min-h-0 overflow-auto p-2.5 text-micro">
    {#if activeTab === "styles"}
      {#if !inspection}
        <p class="text-textMuted">Click an element on the live canvas to inspect and edit its CSS rules.</p>
      {:else}
        <div class="space-y-3">
          <div class="border border-border rounded bg-background/50 p-2 space-y-1.5">
            <div class="font-mono text-micro text-textMuted">element.style</div>
            {#each inspection.inline_styles as prop (`inline:${prop.name}`)}
              <div class="flex items-center gap-1.5 font-mono">
                <span class="text-accent shrink-0">{prop.name}:</span>
                <input
                  type="text"
                  value={prop.value}
                  disabled={busy || inspection.is_sensitive_input}
                  aria-label={`Inline style ${prop.name}`}
                  class="flex-1 min-w-0 bg-background border border-border rounded px-1.5 py-0.5 text-micro font-mono"
                  onchange={(e) => submitInlineStyle(prop.name, (e.currentTarget as HTMLInputElement).value)}
                />
              </div>
            {/each}
            <form class="flex items-center gap-1.5 pt-1" onsubmit={addInlineStyle}>
              <input
                bind:value={newStyleProp}
                placeholder="property (e.g. color)"
                disabled={busy || inspection.is_sensitive_input}
                aria-label="New inline style property"
                class="w-36 bg-background border border-border rounded px-1.5 py-0.5 text-micro font-mono"
              />
              <input
                bind:value={newStyleValue}
                placeholder="value (e.g. #22d3ee)"
                disabled={busy || inspection.is_sensitive_input}
                aria-label="New inline style value"
                class="flex-1 min-w-0 bg-background border border-border rounded px-1.5 py-0.5 text-micro font-mono"
              />
              <button
                type="submit"
                class="gp-btn text-micro!"
                data-size="sm"
                disabled={busy || inspection.is_sensitive_input || !newStyleProp.trim()}
              >
                <Plus size={11} />
                <span>Add</span>
              </button>
            </form>
          </div>

          {#each inspection.matched_rules as rule (`${rule.style_sheet_id}:${rule.selector_text}`)}
            <div class="border border-border rounded bg-background/50 p-2 space-y-1.5" data-testid="studio-matched-rule">
              <div class="flex items-center justify-between gap-2">
                <span class="font-mono text-text truncate">{rule.selector_text}</span>
                {#if rule.source_location}
                  <span
                    class="gp-chip font-mono text-micro shrink-0"
                    data-tone="neutral"
                    data-testid="studio-rule-source"
                    title={rule.source_location.source_url}
                  >
                    {rule.source_location.file}:{rule.source_location.line}
                  </span>
                {:else if rule.source_url}
                  <span class="font-mono text-textMuted truncate max-w-[200px]">{rule.source_url}</span>
                {/if}
              </div>
              <div class="space-y-1">
                {#each rule.properties as prop (`${rule.style_sheet_id}:${rule.selector_text}:${prop.name}`)}
                  <div class="flex items-center gap-1.5 font-mono">
                    <span class="text-accent shrink-0">{prop.name}:</span>
                    <input
                      type="text"
                      value={prop.value}
                      disabled={busy || inspection.is_sensitive_input}
                      aria-label={`${rule.selector_text} ${prop.name}`}
                      class="flex-1 min-w-0 bg-background border border-border rounded px-1.5 py-0.5 text-micro font-mono"
                      onchange={(e) =>
                        submitRuleProperty(rule, prop.name, (e.currentTarget as HTMLInputElement).value)}
                    />
                  </div>
                {/each}
              </div>
            </div>
          {/each}
        </div>
      {/if}
    {:else if activeTab === "html"}
      {#if !inspection}
        <p class="text-textMuted">Click an element on the live canvas to inspect and edit its text and attributes.</p>
      {:else}
        <div class="space-y-3">
          <form class="space-y-1.5" onsubmit={submitText}>
            <div class="flex items-center justify-between">
              <label for="studio-text-input" class="text-textMuted font-medium">Text content</label>
              <button
                type="submit"
                class="gp-btn text-micro!"
                data-size="sm"
                data-testid="studio-apply-text"
                disabled={busy || inspection.is_sensitive_input}
              >
                Apply text
              </button>
            </div>
            <textarea
              id="studio-text-input"
              bind:value={textDraft}
              rows={2}
              disabled={busy || inspection.is_sensitive_input}
              class="w-full bg-background border border-border rounded px-2 py-1 text-micro font-mono"
            ></textarea>
          </form>

          <div class="space-y-1.5">
            <div class="text-textMuted font-medium">Attributes</div>
            {#each inspection.attributes as attr (attr.name)}
              <div class="flex items-center gap-1.5 font-mono">
                <span class="text-accent shrink-0">{attr.name}=</span>
                <input
                  type="text"
                  value={attr.value}
                  disabled={busy || inspection.is_sensitive_input}
                  aria-label={`Attribute ${attr.name}`}
                  class="flex-1 min-w-0 bg-background border border-border rounded px-1.5 py-0.5 text-micro font-mono"
                  onchange={(e) => submitAttribute(attr.name, (e.currentTarget as HTMLInputElement).value)}
                />
                <button
                  type="button"
                  class="gp-icon-btn text-textMuted hover:text-danger"
                  aria-label={`Remove ${attr.name}`}
                  title={`Remove ${attr.name}`}
                  disabled={busy || inspection.is_sensitive_input}
                  onclick={() => submitAttribute(attr.name, null)}
                >
                  <Trash2 size={11} />
                </button>
              </div>
            {/each}
            <form class="flex items-center gap-1.5 pt-1" onsubmit={addAttribute}>
              <input
                bind:value={newAttrName}
                placeholder="attr (e.g. data-variant)"
                disabled={busy || inspection.is_sensitive_input}
                aria-label="New attribute name"
                class="w-40 bg-background border border-border rounded px-1.5 py-0.5 text-micro font-mono"
              />
              <input
                bind:value={newAttrValue}
                placeholder="value"
                disabled={busy || inspection.is_sensitive_input}
                aria-label="New attribute value"
                class="flex-1 min-w-0 bg-background border border-border rounded px-1.5 py-0.5 text-micro font-mono"
              />
              <button
                type="submit"
                class="gp-btn text-micro!"
                data-size="sm"
                disabled={busy || inspection.is_sensitive_input || !newAttrName.trim()}
              >
                <Plus size={11} />
                <span>Set</span>
              </button>
            </form>
          </div>

          <div class="space-y-1">
            <div class="text-textMuted font-medium">outerHTML</div>
            <pre class="bg-background border border-border rounded p-2 font-mono text-micro overflow-x-auto text-textMuted">{inspection.outer_html}</pre>
          </div>
        </div>
      {/if}
    {:else}
      <div class="space-y-2.5" data-testid="studio-source-diff-panel">
        {#if appliedFiles.length > 0}
          <div class="flex items-center gap-1.5 px-2 py-1 rounded bg-emerald-500/10 text-emerald-300 border border-emerald-500/20" data-testid="studio-diff-applied">
            <Check size={12} />
            <span>Applied Design Studio edits to {appliedFiles.join(", ")}</span>
          </div>
        {/if}

        {#if !journal || journal.source_diffs.length === 0}
          <p class="text-textMuted">
            No worktree source diffs yet. Edit a source-mapped CSS rule or DOM element to preview the unified diff here.
          </p>
        {:else}
          <div class="flex flex-wrap items-center justify-between gap-2 p-2 rounded border border-border bg-background/70">
            <label class="flex items-center gap-2 text-micro cursor-pointer">
              <input
                type="checkbox"
                bind:checked={confirmWrite}
                disabled={busy || !repoPath || appliableDiffCount === 0}
                data-testid="studio-confirm-write"
              />
              <span>Confirm writing {appliableDiffCount} file(s) inside the active worktree</span>
            </label>
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              data-testid="studio-apply-diff"
              disabled={!canApplyDiff}
              onclick={handleApplyDiff}
            >
              <Check size={11} />
              <span>Apply to worktree</span>
            </button>
          </div>

          {#each journal.source_diffs as diff (diff.file)}
            <div class="border border-border rounded overflow-hidden bg-background/60" data-testid="studio-diff-file">
              <div class="flex items-center justify-between px-2 py-1 border-b border-border bg-surface/60 font-mono">
                <span class="text-text">{diff.file}</span>
                <span class="gp-chip text-micro" data-tone={diff.appliable ? "ok" : "neutral"}>
                  {diff.mutation_count} edit{diff.mutation_count === 1 ? "" : "s"} · {diff.appliable ? "Ready" : "Preview"}
                </span>
              </div>
              <pre class="p-2 font-mono text-micro overflow-x-auto leading-relaxed">{#each diff.unified_diff.split("\n") as line, idx (idx)}<span class="block px-1 {diffLineClass(line)}">{line}</span>{/each}</pre>
            </div>
          {/each}
        {/if}
      </div>
    {/if}
  </div>
</section>
