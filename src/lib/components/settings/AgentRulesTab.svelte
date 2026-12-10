<script lang="ts">
  import {
    AlertTriangle,
    Check,
    Eye,
    FileText,
    Pencil,
    Plus,
    RefreshCw,
    Save,
    Shield,
  } from "@lucide/svelte";
  import AgentIntegrationPanel from "../AgentIntegrationPanel.svelte";
  import { surveyDevmapIntegration } from "../../codeintel/client";
  import { displayName } from "../../repos/paths";
  import {
    computeLineDiff,
    listAgentRules,
    saveAgentRule,
    validateRuleRelPath,
    type AgentRuleFile,
  } from "../../settings/agentHub";
  import { formatError } from "../../ui/formatError";

  let {
    active = false,
    repoPath = null,
  }: {
    active?: boolean;
    repoPath?: string | null;
  } = $props();

  let files = $state<AgentRuleFile[]>([]);
  let protectedPaths = $state<Set<string>>(new Set());
  let selectedPath = $state<string>("CLAUDE.md");
  let draft = $state<string>("");
  let mode = $state<"edit" | "diff">("edit");
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let loadedRepo = $state<string | null>(null);
  let newRuleName = $state("");
  let pendingProtectedConfirm = $state(false);

  const selectedFile = $derived(
    files.find((f) => f.rel_path === selectedPath) ?? null,
  );
  const originalContent = $derived(selectedFile?.content ?? "");
  const isDirty = $derived(selectedFile !== null && draft !== originalContent);
  const isProtected = $derived(
    selectedFile !== null && isPathProtected(selectedFile.rel_path, protectedPaths),
  );
  const diffLines = $derived(computeLineDiff(originalContent, draft));

  function isPathProtected(relPath: string, protectedSet: Set<string>): boolean {
    if (protectedSet.has(relPath)) return true;
    const suffix = `/${relPath}`;
    for (const entry of protectedSet) {
      if (entry === relPath || entry.replace(/\\/g, "/").endsWith(suffix)) return true;
    }
    return false;
  }

  async function loadRules(path: string) {
    loading = true;
    error = null;
    notice = null;
    pendingProtectedConfirm = false;
    try {
      const [ruleList, plans] = await Promise.all([
        listAgentRules(path),
        surveyDevmapIntegration(path).catch(() => []),
      ]);
      files = ruleList;
      const nextProtected = new Set<string>();
      for (const plan of plans) {
        for (const p of plan.protected ?? []) {
          nextProtected.add(p);
        }
      }
      protectedPaths = nextProtected;
      loadedRepo = path;

      const current = ruleList.find((f) => f.rel_path === selectedPath) ?? ruleList[0] ?? null;
      if (current) {
        selectedPath = current.rel_path;
        draft = current.content;
      } else {
        draft = "";
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    if (active && repoPath && repoPath !== loadedRepo && !loading) {
      void loadRules(repoPath);
    }
  });

  function selectFile(file: AgentRuleFile) {
    selectedPath = file.rel_path;
    draft = file.content;
    mode = "edit";
    error = null;
    notice = null;
    pendingProtectedConfirm = false;
  }

  function handleAddCursorRule(event: SubmitEvent) {
    event.preventDefault();
    const raw = newRuleName.trim().replace(/^\.cursor\/rules\//, "");
    const fileName = raw.endsWith(".mdc") ? raw : `${raw}.mdc`;
    const relPath = `.cursor/rules/${fileName}`;
    const err = validateRuleRelPath(relPath);
    if (err) {
      error = err;
      return;
    }
    error = null;
    notice = null;
    const existing = files.find((f) => f.rel_path === relPath);
    if (existing) {
      selectFile(existing);
      newRuleName = "";
      return;
    }
    const stub: AgentRuleFile = {
      rel_path: relPath,
      exists: false,
      content: "",
      size_bytes: 0,
    };
    files = [...files, stub];
    selectedPath = relPath;
    draft = `---\ndescription: \nalwaysApply: false\n---\n\n`;
    mode = "edit";
    newRuleName = "";
  }

  function requestSave() {
    if (!repoPath || !selectedFile || saving) return;
    if (isProtected && !pendingProtectedConfirm) {
      mode = "diff";
      pendingProtectedConfirm = true;
      return;
    }
    void commitSave();
  }

  async function commitSave() {
    if (!repoPath || !selectedFile || saving) return;
    saving = true;
    error = null;
    notice = null;
    try {
      const saved = await saveAgentRule(repoPath, selectedFile.rel_path, draft);
      files = files.map((f) => (f.rel_path === saved.rel_path ? saved : f));
      draft = saved.content;
      pendingProtectedConfirm = false;
      notice = `Saved ${saved.rel_path} (${saved.size_bytes} bytes).`;
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex flex-col gap-4" data-testid="agent-rules-tab">
  <div class="flex flex-col gap-3">
    <div class="flex items-center justify-between gap-2">
      <div>
        <h4 class="gp-label">Repository rule files</h4>
        <p class="text-micro text-textMuted">
          Inspect and edit <code class="font-mono">CLAUDE.md</code>,
          <code class="font-mono">AGENTS.md</code>, and
          <code class="font-mono">.cursor/rules/*.mdc</code> in
          {#if repoPath}<span class="font-mono">{displayName(repoPath)}</span>{:else}the open repository{/if}.
          Changes write to disk only when you click Save.
        </p>
      </div>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading || !repoPath}
        onclick={() => repoPath && void loadRules(repoPath)}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Rescan</span>
      </button>
    </div>

    {#if error}
      <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
    {/if}
    {#if notice}
      <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
    {/if}

    {#if !repoPath}
      <p class="text-micro text-textMuted">Open a repository to inspect and edit its rule files.</p>
    {:else}
      <div class="grid grid-cols-1 md:grid-cols-3 gap-3">
        <div class="flex flex-col gap-2">
          <ul class="flex flex-col gap-1" data-testid="agent-rules-list">
            {#each files as file (file.rel_path)}
              {@const activeFile = file.rel_path === selectedPath}
              {@const fileProtected = isPathProtected(file.rel_path, protectedPaths)}
              <li>
                <button
                  type="button"
                  onclick={() => selectFile(file)}
                  data-testid={`agent-rule-item-${file.rel_path}`}
                  class="w-full rounded-lg px-2.5 py-2 text-left transition-colors flex items-center justify-between gap-2 {activeFile
                    ? 'bg-surfaceHover text-textPrimary font-medium'
                    : 'bg-background/40 text-textMuted hover:text-textPrimary hover:bg-surfaceHover/60'}"
                >
                  <span class="flex items-center gap-1.5 min-w-0">
                    <FileText size={12} class="shrink-0 text-accent" />
                    <span class="font-mono text-micro truncate">{file.rel_path}</span>
                  </span>
                  <span class="flex items-center gap-1 shrink-0">
                    {#if fileProtected}
                      <span class="gp-chip" data-tone="warn" title="User-authored protected rule file">
                        <Shield size={9} />
                        Protected
                      </span>
                    {/if}
                    <span class="gp-chip" data-tone={file.exists ? "ok" : "neutral"}>
                      {file.exists ? "Present" : "New"}
                    </span>
                  </span>
                </button>
              </li>
            {/each}
          </ul>

          <form class="flex items-center gap-1.5" onsubmit={handleAddCursorRule}>
            <input
              type="text"
              class="gp-field flex-1 min-w-0"
              placeholder="New .cursor/rules/name.mdc"
              bind:value={newRuleName}
              aria-label="New Cursor rule file name"
              data-testid="new-cursor-rule-input"
            />
            <button type="submit" class="gp-btn shrink-0" data-size="sm" data-testid="add-cursor-rule-btn">
              <Plus size={11} />
              <span>Add</span>
            </button>
          </form>
        </div>

        <div class="md:col-span-2 flex flex-col gap-2">
          {#if selectedFile}
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="flex items-center gap-1.5 min-w-0">
                <span class="font-mono text-xs font-medium text-textPrimary truncate">
                  {selectedFile.rel_path}
                </span>
                {#if isDirty}
                  <span class="gp-chip" data-tone="accent">Unsaved</span>
                {/if}
                {#if isProtected}
                  <span class="gp-chip" data-tone="warn">Protected</span>
                {/if}
              </div>
              <div class="flex items-center gap-1.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  aria-pressed={mode === "edit"}
                  onclick={() => (mode = "edit")}
                  data-testid="rule-mode-edit-btn"
                >
                  <Pencil size={10} />
                  <span>Edit</span>
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  aria-pressed={mode === "diff"}
                  onclick={() => (mode = "diff")}
                  data-testid="rule-mode-diff-btn"
                >
                  <Eye size={10} />
                  <span>Diff</span>
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={saving || !isDirty}
                  onclick={requestSave}
                  data-testid="rule-save-btn"
                >
                  <Save size={10} />
                  <span>{saving ? "Saving…" : "Save"}</span>
                </button>
              </div>
            </div>

            {#if pendingProtectedConfirm}
              <div
                class="rounded-xl border border-warn/65 bg-background/60 p-3 flex flex-col gap-2"
                role="alertdialog"
                aria-label="Confirm overwrite of protected rule file"
                data-testid="protected-rule-confirm"
              >
                <div class="flex items-start gap-2 text-micro text-warn">
                  <AlertTriangle size={13} class="shrink-0 mt-0.5" />
                  <span>
                    <code class="font-mono">{selectedFile.rel_path}</code> is listed as a protected user-authored rule file. Review the diff below and confirm before writing to disk.
                  </span>
                </div>
                <div class="flex items-center gap-2">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={saving}
                    onclick={() => void commitSave()}
                    data-testid="protected-rule-confirm-btn"
                  >
                    <Check size={10} />
                    <span>Confirm &amp; Write</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    onclick={() => (pendingProtectedConfirm = false)}
                  >
                    Cancel
                  </button>
                </div>
              </div>
            {/if}

            {#if mode === "edit"}
              <textarea
                class="gp-field-multi font-mono text-xs leading-relaxed min-h-56 w-full resize-y"
                bind:value={draft}
                placeholder={`Write UTF-8 instructions for ${selectedFile.rel_path}…`}
                aria-label={`Edit ${selectedFile.rel_path}`}
                data-testid="rule-editor-textarea"
              ></textarea>
            {:else}
              <div
                class="rounded-xl border border-edge bg-background/60 p-2.5 font-mono text-micro max-h-64 overflow-y-auto"
                data-testid="rule-diff-preview"
              >
                {#if diffLines.length === 0}
                  <p class="text-textMuted">No changes from disk.</p>
                {:else}
                  {#each diffLines as line, i (`${i}:${line.kind}`)}
                    <div
                      class="whitespace-pre-wrap break-all px-1 {line.kind === 'add'
                        ? 'text-ok bg-ok/10'
                        : line.kind === 'remove'
                          ? 'text-danger bg-danger/10'
                          : 'text-textMuted'}"
                    >
                      {line.kind === "add" ? "+" : line.kind === "remove" ? "-" : " "} {line.text}
                    </div>
                  {/each}
                {/if}
              </div>
            {/if}
          {/if}
        </div>
      </div>
    {/if}
  </div>

  <div class="pt-2">
    <AgentIntegrationPanel repoPath={active ? repoPath : null} />
  </div>
</div>
