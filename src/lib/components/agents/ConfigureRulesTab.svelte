<script lang="ts">
  /**
   * Repository agent rules browser and editor (CLAUDE.md, AGENTS.md,
   * .cursor/rules/*.mdc, .cursorrules, .github/copilot-instructions.md).
   *
   * Opens untrusted repositories read-only with a trust banner; blocks writes
   * until explicit trust is granted, shows a line-diff preview, and confirms
   * via askConfirm before calling atomic save.
   */
  import {
    AlertTriangle,
    Eye,
    FileCode2,
    FilePlus2,
    Lock,
    RefreshCw,
    Save,
    ShieldCheck,
    Undo2,
  } from "@lucide/svelte";
  import {
    listRepoRules,
    saveRepoRule,
    type RepoRuleFile,
    type RepoRulesSnapshot,
    type RuleOwnership,
  } from "../../agents/configureClient";
  import { computeLineDiff, diffCounts } from "../../agents/rulesDiff";
  import { askConfirm } from "../../stores/modalStore";
  import { repoStore } from "../../stores/repoStore";
  import { toastStore } from "../../stores/toastStore";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";

  let { repoPath = "" }: { repoPath?: string } = $props();

  let snapshot = $state<RepoRulesSnapshot | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let trusting = $state(false);
  let error = $state<string | null>(null);

  let selectedPath = $state<string>("");
  let draft = $state("");
  let showDiff = $state(false);

  let creatingCursorRule = $state(false);
  let newCursorRuleName = $state("");

  const selectedFile = $derived<RepoRuleFile | null>(
    snapshot?.files.find((f) => f.rel_path === selectedPath) ?? null,
  );
  const isDirty = $derived(selectedFile !== null && draft !== selectedFile.content);
  const readOnly = $derived(!(snapshot?.trusted ?? false));
  const diffLines = $derived(
    selectedFile ? computeLineDiff(selectedFile.content, draft) : [],
  );
  const counts = $derived(diffCounts(diffLines));

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function ownershipBadge(ownership: RuleOwnership): { label: string; tone: string } {
    switch (ownership) {
      case "not_ours":
        return { label: "Hand-written (not_ours)", tone: "accent" };
      case "devmap_managed":
        return { label: "DevMap-managed", tone: "neutral" };
      case "mixed":
        return { label: "Mixed guide", tone: "warn" };
      case "missing":
        return { label: "Not created", tone: "neutral" };
    }
  }

  async function refresh(path: string, keepSelection = true) {
    if (!path) {
      snapshot = null;
      selectedPath = "";
      draft = "";
      return;
    }
    loading = true;
    error = null;
    try {
      const next = await listRepoRules(path);
      snapshot = next;
      const existing = keepSelection
        ? next.files.find((f) => f.rel_path === selectedPath)
        : undefined;
      const picked = existing ?? next.files.find((f) => f.exists) ?? next.files[0] ?? null;
      if (picked) {
        selectedPath = picked.rel_path;
        draft = picked.content;
      } else {
        selectedPath = "";
        draft = "";
      }
      showDiff = false;
    } catch (cause) {
      error = failure("read", "repository rules files", cause);
    } finally {
      loading = false;
    }
  }

  function selectFile(file: RepoRuleFile) {
    selectedPath = file.rel_path;
    draft = file.content;
    showDiff = false;
  }

  async function grantTrust() {
    if (!repoPath || trusting) return;
    trusting = true;
    try {
      const granted = await repoStore.trustRepo(repoPath);
      if (granted) {
        await refresh(repoPath, true);
      }
    } catch (cause) {
      error = failure("trust", "this repository", cause);
    } finally {
      trusting = false;
    }
  }

  async function saveCurrent() {
    if (!repoPath || !selectedFile || saving || readOnly || !isDirty) return;
    const summary =
      `${repoPath}/${selectedFile.rel_path}\n\n` +
      `Lines added: +${counts.added}, removed: -${counts.removed}.\n` +
      `This writes a tracked repository file atomically.`;
    const ok = await askConfirm({
      title: `Save ${selectedFile.rel_path}?`,
      message: summary,
      confirmLabel: "Save file",
    });
    if (!ok) return;

    saving = true;
    error = null;
    try {
      const updated = await saveRepoRule(repoPath, selectedFile.rel_path, draft);
      if (snapshot) {
        const existsInList = snapshot.files.some((f) => f.rel_path === updated.rel_path);
        const nextFiles = existsInList
          ? snapshot.files.map((f) => (f.rel_path === updated.rel_path ? updated : f))
          : [...snapshot.files, updated];
        snapshot = { ...snapshot, files: nextFiles };
      }
      draft = updated.content;
      showDiff = false;
      toastStore.success(`Saved ${updated.rel_path}`);
    } catch (cause) {
      error = failure("save", selectedFile.rel_path, cause);
    } finally {
      saving = false;
    }
  }

  async function createCursorRule() {
    if (!repoPath || readOnly) return;
    const raw = newCursorRuleName.trim().replace(/\.mdc$/i, "");
    if (!raw || !/^[A-Za-z0-9._-]+$/.test(raw)) {
      error = "Use letters, numbers, dashes, dots, or underscores for the Cursor rule name.";
      return;
    }
    const relPath = `.cursor/rules/${raw}.mdc`;
    const initialContent = `---\ndescription: ${raw}\nalwaysApply: false\n---\n\n`;
    const ok = await askConfirm({
      title: `Create ${relPath}?`,
      message: `Create ${repoPath}/${relPath} in this repository?`,
      confirmLabel: "Create rule",
    });
    if (!ok) return;

    saving = true;
    error = null;
    try {
      const created = await saveRepoRule(repoPath, relPath, initialContent);
      creatingCursorRule = false;
      newCursorRuleName = "";
      await refresh(repoPath, false);
      selectFile(created);
      toastStore.success(`Created ${created.rel_path}`);
    } catch (cause) {
      error = failure("create", relPath, cause);
    } finally {
      saving = false;
    }
  }

  $effect(() => {
    const path = repoPath;
    void refresh(path, false);
  });
</script>

<div class="flex-1 flex flex-col min-h-0 p-4 gap-3" data-testid="agents-configure-rules">
  {#if !repoPath}
    <div class="gp-card p-6 text-center text-meta text-textMuted">
      Open or select a repository to inspect and edit its agent rules files
      (<span class="font-mono">CLAUDE.md</span>, <span class="font-mono">AGENTS.md</span>,
      <span class="font-mono">.cursor/rules/&ast;.mdc</span>, <span class="font-mono">.cursorrules</span>,
      <span class="font-mono">.github/copilot-instructions.md</span>).
    </div>
  {:else}
    {#if snapshot && !snapshot.trusted}
      <div
        class="gp-notice flex flex-wrap items-center justify-between gap-3"
        data-tone="warn"
        data-testid="rules-untrusted-banner"
        role="status"
      >
        <div class="flex items-start gap-2 min-w-0">
          <Lock size={14} class="shrink-0 mt-0.5" aria-hidden="true" />
          <div class="text-micro leading-snug">
            <strong class="font-medium text-textPrimary">Read-only mode: this repository is not trusted yet.</strong>
            Inspect rules files freely; grant repository trust before saving edits.
          </div>
        </div>
        <button
          type="button"
          class="gp-btn inline-flex items-center gap-1.5 shrink-0"
          data-size="sm"
          data-testid="rules-trust-repo-btn"
          disabled={trusting}
          onclick={() => void grantTrust()}
        >
          <ShieldCheck size={12} aria-hidden="true" />
          <span>{trusting ? "Trusting…" : "Trust repository"}</span>
        </button>
      </div>
    {/if}

    {#if error}
      <div class="gp-notice flex items-center gap-2" data-tone="danger" role="alert">
        <AlertTriangle size={13} class="shrink-0" aria-hidden="true" />
        <span>{error}</span>
      </div>
    {/if}

    {#if loading && !snapshot}
      <Skeleton variant="card" />
    {:else if snapshot}
      <div class="flex-1 min-h-0 grid grid-cols-1 lg:grid-cols-[270px_minmax(0,1fr)] gap-3">
        <!-- Rules file list -->
        <aside class="gp-card p-3 flex flex-col gap-2 min-h-0 overflow-y-auto">
          <div class="flex items-center justify-between gap-2">
            <h3 class="gp-label">Repository rules</h3>
            <div class="flex items-center gap-1">
              <button
                type="button"
                class="gp-icon-btn"
                title="New Cursor rule (.cursor/rules/&ast;.mdc)"
                aria-label="New Cursor rule"
                disabled={readOnly}
                onclick={() => (creatingCursorRule = !creatingCursorRule)}
              >
                <FilePlus2 size={13} />
              </button>
              <button
                type="button"
                class="gp-icon-btn"
                title="Refresh rules list"
                aria-label="Refresh rules list"
                disabled={loading}
                onclick={() => void refresh(repoPath, true)}
              >
                <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
              </button>
            </div>
          </div>

          {#if creatingCursorRule && !readOnly}
            <div class="rounded-lg border border-border p-2 flex flex-col gap-1.5 bg-background/60">
              <label class="text-micro text-textMuted" for="new-cursor-rule-input">
                New <span class="font-mono">.cursor/rules/&ast;.mdc</span> name
              </label>
              <input
                id="new-cursor-rule-input"
                type="text"
                class="gp-field text-micro font-mono"
                placeholder="team-conventions"
                bind:value={newCursorRuleName}
              />
              <div class="flex items-center justify-end gap-1.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="ghost"
                  data-size="sm"
                  onclick={() => {
                    creatingCursorRule = false;
                    newCursorRuleName = "";
                  }}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={saving}
                  onclick={() => void createCursorRule()}
                >
                  Create
                </button>
              </div>
            </div>
          {/if}

          <ul class="flex flex-col gap-1" role="listbox" aria-label="Rules files">
            {#each snapshot.files as file (file.rel_path)}
              {@const badge = ownershipBadge(file.ownership)}
              {@const active = file.rel_path === selectedPath}
              <li>
                <button
                  type="button"
                  class="w-full text-left rounded-lg px-2.5 py-2 transition-colors border {active
                    ? 'bg-accent/12 border-accent/35 text-textPrimary'
                    : 'border-transparent hover:bg-background/70 text-textMuted'}"
                  data-testid="rule-file-item"
                  data-rel-path={file.rel_path}
                  aria-pressed={active}
                  onclick={() => selectFile(file)}
                >
                  <div class="flex items-center gap-1.5 min-w-0">
                    <FileCode2 size={12} class="shrink-0 opacity-75" aria-hidden="true" />
                    <span class="font-mono text-micro truncate text-textPrimary">{file.rel_path}</span>
                  </div>
                  <div class="mt-1 flex items-center justify-between gap-1.5">
                    <span class="gp-chip" data-size="inline" data-tone={badge.tone}>
                      {badge.label}
                    </span>
                    {#if file.exists}
                      <span class="text-micro text-textMuted tabular-nums">
                        {file.bytes} B
                      </span>
                    {/if}
                  </div>
                </button>
              </li>
            {/each}
          </ul>
        </aside>

        <!-- Editor & Diff preview -->
        <section class="gp-card p-3 flex flex-col gap-2.5 min-h-0">
          {#if selectedFile}
            <div class="flex flex-wrap items-center justify-between gap-2 pb-1">
              <div class="flex items-center gap-2 min-w-0">
                <span class="font-mono text-meta font-medium text-textPrimary truncate">
                  {selectedFile.rel_path}
                </span>
                {#if isDirty}
                  <span class="gp-chip" data-size="inline" data-tone="warn">Unsaved</span>
                {/if}
                {#if readOnly}
                  <span class="gp-chip" data-size="inline" data-tone="neutral">Read-only</span>
                {/if}
              </div>

              <div class="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-size="sm"
                  data-variant={showDiff ? "primary" : "ghost"}
                  data-testid="rule-diff-toggle"
                  disabled={!isDirty}
                  onclick={() => (showDiff = !showDiff)}
                >
                  <Eye size={11} aria-hidden="true" />
                  <span>{showDiff ? "Edit" : "Preview diff"}</span>
                  {#if isDirty}
                    <span class="tabular-nums opacity-80">(+{counts.added}/-{counts.removed})</span>
                  {/if}
                </button>
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-variant="ghost"
                  data-size="sm"
                  disabled={!isDirty || saving}
                  onclick={() => {
                    draft = selectedFile.content;
                    showDiff = false;
                  }}
                >
                  <Undo2 size={11} aria-hidden="true" />
                  <span>Revert</span>
                </button>
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-variant="primary"
                  data-size="sm"
                  data-testid="rule-save-btn"
                  disabled={readOnly || !isDirty || saving}
                  onclick={() => void saveCurrent()}
                >
                  <Save size={11} aria-hidden="true" />
                  <span>{saving ? "Saving…" : "Save"}</span>
                </button>
              </div>
            </div>

            {#if showDiff}
              <div
                class="flex-1 min-h-64 overflow-auto rounded-lg border border-border bg-background/70 p-2 font-mono text-micro leading-relaxed"
                data-testid="rule-diff-preview"
              >
                {#each diffLines as line, idx (idx)}
                  <div
                    class="px-2 whitespace-pre-wrap break-words {line.kind === 'add'
                      ? 'bg-ok/12 text-ok'
                      : line.kind === 'remove'
                        ? 'bg-danger/12 text-danger'
                        : 'text-textMuted'}"
                  >
                    <span class="select-none inline-block w-4 opacity-70">
                      {line.kind === "add" ? "+" : line.kind === "remove" ? "-" : " "}
                    </span>{line.text}
                  </div>
                {/each}
              </div>
            {:else}
              <textarea
                class="gp-field-multi flex-1 min-h-72 w-full font-mono text-micro leading-relaxed resize-none"
                data-testid="rule-editor-textarea"
                readonly={readOnly}
                placeholder={selectedFile.exists
                  ? ""
                  : `Start writing ${selectedFile.rel_path} instructions for coding agents…`}
                bind:value={draft}
              ></textarea>
            {/if}
          {:else}
            <div class="flex-1 flex items-center justify-center text-meta text-textMuted">
              Select a rules file from the left to inspect or edit it.
            </div>
          {/if}
        </section>
      </div>
    {/if}
  {/if}
</div>
