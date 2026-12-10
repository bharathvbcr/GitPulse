<script lang="ts">
  import {
    Eye,
    FileCode2,
    FileDiff,
    History,
    RotateCcw,
    Save,
    Shield,
    Sparkles,
  } from "@lucide/svelte";
  import {
    buildUnifiedDiff,
    readRuleFile,
    rollbackRuleFile,
    saveRuleFile,
    type RuleFileContent,
  } from "../../agentConfig/client";
  import { askConfirm } from "../../stores/modalStore";
  import { formatError } from "../../ui/formatError";
  import AgentIntegrationPanel from "../AgentIntegrationPanel.svelte";
  import MarkdownBody from "../MarkdownBody.svelte";

  let {
    repoPath = null,
    relPath = "CLAUDE.md",
    onSaved,
  }: {
    repoPath?: string | null;
    relPath?: string;
    onSaved?: () => void;
  } = $props();

  type RightPaneMode = "preview" | "diff" | "devmap";

  let fileState = $state<RuleFileContent | null>(null);
  let draft = $state("");
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let rightMode = $state<RightPaneMode>("preview");

  const isDirty = $derived(fileState !== null && draft !== fileState.content);
  const liveDiff = $derived(
    fileState ? buildUnifiedDiff(relPath, fileState.content, draft) : "",
  );

  async function loadFile(repo: string, rel: string) {
    loading = true;
    error = null;
    notice = null;
    try {
      const loaded = await readRuleFile(repo, rel);
      fileState = loaded;
      draft = loaded.content;
    } catch (err) {
      error = formatError(err);
      fileState = null;
      draft = "";
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    const repo = repoPath;
    const rel = relPath;
    if (!repo) {
      fileState = null;
      draft = "";
      return;
    }
    void loadFile(repo, rel);
  });

  function diffLineClass(line: string): string {
    if (line.startsWith("+") && !line.startsWith("+++")) return "text-ok bg-ok/10";
    if (line.startsWith("-") && !line.startsWith("---")) return "text-danger bg-danger/10";
    if (line.startsWith("@@")) return "text-accent";
    return "text-textMuted";
  }

  async function handleSave() {
    if (!repoPath || !fileState || saving) return;
    const confirmed = await askConfirm({
      title: `Save ${relPath}?`,
      message: [
        fileState.exists
          ? `A timestamped backup of ${relPath} will be created before writing atomically.`
          : `This will create ${relPath} in the active repository.`,
        fileState.protected
          ? "Note: This file is marked as user-authored (protected from automatic DevMap overwrites)."
          : "",
      ]
        .filter(Boolean)
        .join("\n\n"),
      confirmLabel: "Save file",
    });
    if (!confirmed) return;

    saving = true;
    error = null;
    notice = null;
    try {
      const res = await saveRuleFile(repoPath, relPath, draft);
      fileState = {
        ...fileState,
        exists: true,
        content: draft,
        backups: res.backups,
      };
      notice = res.backup_path
        ? `Saved ${relPath} (backup created).`
        : `Created ${relPath}.`;
      onSaved?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }

  async function handleRollback(backupPath: string) {
    if (!repoPath || saving) return;
    const confirmed = await askConfirm({
      title: `Roll back ${relPath}?`,
      message: `Restore ${relPath} from backup:\n${backupPath}`,
      confirmLabel: "Restore backup",
    });
    if (!confirmed) return;

    saving = true;
    error = null;
    notice = null;
    try {
      const restored = await rollbackRuleFile(repoPath, relPath, backupPath);
      fileState = restored;
      draft = restored.content;
      notice = `Restored ${relPath} from backup.`;
      onSaved?.();
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex flex-col gap-3 h-full min-h-0" data-testid="rule-file-editor">
  <!-- Header toolbar -->
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2 min-w-0">
      <FileCode2 size={15} class="text-accent shrink-0" />
      <h2 class="text-sm font-semibold font-mono text-textPrimary truncate">{relPath}</h2>
      {#if fileState?.protected}
        <span
          class="gp-chip"
          data-tone="ok"
          title="User-authored rule file: preserved by DevMap plan.protected safeguards"
          data-testid="rule-protected-badge"
        >
          <Shield size={10} />
          Protected (user-authored)
        </span>
      {:else if fileState?.devmap_managed}
        <span class="gp-chip" data-tone="accent">DevMap guide</span>
      {/if}
      {#if isDirty}
        <span class="gp-chip" data-tone="warn">Unsaved changes</span>
      {/if}
    </div>

    <div class="flex items-center gap-1.5 flex-wrap">
      <div class="inline-flex rounded-lg border border-edge bg-surface p-0.5" role="tablist" aria-label="Right pane mode">
        <button
          type="button"
          role="tab"
          aria-selected={rightMode === "preview"}
          class="px-2 py-1 text-micro rounded-md inline-flex items-center gap-1 {rightMode === 'preview'
            ? 'bg-accent/15 text-textPrimary font-medium'
            : 'text-textMuted hover:text-textPrimary'}"
          onclick={() => (rightMode = "preview")}
        >
          <Eye size={11} />
          Preview
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={rightMode === "diff"}
          class="px-2 py-1 text-micro rounded-md inline-flex items-center gap-1 {rightMode === 'diff'
            ? 'bg-accent/15 text-textPrimary font-medium'
            : 'text-textMuted hover:text-textPrimary'}"
          onclick={() => (rightMode = "diff")}
          data-testid="rule-diff-tab"
        >
          <FileDiff size={11} />
          Diff
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={rightMode === "devmap"}
          class="px-2 py-1 text-micro rounded-md inline-flex items-center gap-1 {rightMode === 'devmap'
            ? 'bg-accent/15 text-textPrimary font-medium'
            : 'text-textMuted hover:text-textPrimary'}"
          onclick={() => (rightMode = "devmap")}
          data-testid="rule-devmap-tab"
        >
          <Sparkles size={11} />
          DevMap Guides
        </button>
      </div>

      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={!isDirty || saving}
        onclick={() => {
          if (fileState) draft = fileState.content;
        }}
      >
        Discard
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={!repoPath || !isDirty || saving}
        onclick={() => void handleSave()}
        data-testid="rule-save-btn"
      >
        <Save size={11} />
        <span>{saving ? "Saving…" : "Review & Save"}</span>
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  {#if !repoPath}
    <div class="gp-card p-4 bg-surface text-micro text-textMuted">
      Open a repository to view and edit <code class="font-mono">CLAUDE.md</code>,
      <code class="font-mono">AGENTS.md</code>, and <code class="font-mono">.cursor/rules/*.mdc</code>.
    </div>
  {:else if loading && !fileState}
    <p class="text-micro text-textMuted">Loading {relPath}…</p>
  {:else}
    <!-- Split pane: left editor, right preview / diff / devmap -->
    <div class="grid grid-cols-1 lg:grid-cols-2 gap-3 flex-1 min-h-96">
      <div class="gp-card p-3 bg-surface flex flex-col gap-2 min-h-0">
        <div class="flex items-center justify-between text-micro text-textMuted">
          <span>Markdown Editor</span>
          <span class="font-mono">{draft.split("\n").length} lines · {draft.length} chars</span>
        </div>
        <textarea
          class="gp-field-multi flex-1 w-full min-h-80 font-mono text-xs leading-relaxed resize-none"
          bind:value={draft}
          aria-label={`Edit ${relPath}`}
          placeholder={`Write repository instructions for ${relPath}…`}
          data-testid="rule-editor-textarea"
        ></textarea>
      </div>

      <div class="gp-card p-3 bg-surface flex flex-col gap-2 min-h-0 overflow-y-auto">
        {#if rightMode === "preview"}
          <div class="text-micro text-textMuted">Live Markdown Preview</div>
          {#if draft.trim()}
            <div class="flex-1 overflow-y-auto">
              <MarkdownBody source={draft} />
            </div>
          {:else}
            <p class="text-micro text-textMuted">Start typing in the editor to see a live preview.</p>
          {/if}
        {:else if rightMode === "diff"}
          <div class="text-micro text-textMuted">Unified Diff (unsaved changes vs. disk)</div>
          {#if liveDiff}
            <pre
              class="rounded-lg border border-edge bg-background p-2.5 text-micro font-mono overflow-x-auto flex-1 leading-relaxed"
              data-testid="rule-unified-diff"
            >{#each liveDiff.split("\n") as line, idx (idx)}<div class={diffLineClass(line)}>{line || " "}</div>{/each}</pre>
          {:else}
            <p class="text-micro text-textMuted">No unsaved changes for {relPath}.</p>
          {/if}
        {:else}
          <AgentIntegrationPanel {repoPath} />
        {/if}
      </div>
    </div>

    {#if fileState && fileState.backups.length > 0}
      <div class="gp-card p-3 bg-surface flex flex-col gap-1.5">
        <div class="text-micro font-medium text-textPrimary flex items-center gap-1">
          <History size={11} class="text-textMuted" />
          <span>Rule File Backups ({fileState.backups.length})</span>
        </div>
        <ul class="flex flex-col gap-1">
          {#each fileState.backups as backup (backup)}
            <li class="flex items-center justify-between gap-2 text-micro bg-background/60 rounded-lg px-2 py-1">
              <span class="font-mono text-textMuted truncate">{backup.split(/[\\/]/).pop()}</span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                disabled={saving}
                onclick={() => void handleRollback(backup)}
              >
                <RotateCcw size={10} />
                <span>Roll back</span>
              </button>
            </li>
          {/each}
        </ul>
      </div>
    {/if}
  {/if}
</div>
