<script lang="ts">
  import {
    AlertTriangle,
    Check,
    Download,
    FileCode2,
    Layers,
    Play,
    Plus,
    RefreshCw,
    Save,
    ShieldCheck,
    Sparkles,
    Terminal,
    Trash2,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { currentRepoPath } from "../../stores/repoStore";
  import { describeError } from "../../ui/copy/describeFailure";
  import { osDisplayName } from "../../ui/platformCopy";
  import type {
    HookPhaseOverrides,
    WorktreeHooksConfig,
    WorktreeHooksImportDraft,
    WorktreeHooksPreview,
    WorktreeIncludeDocument,
    WorktreeRunAction,
  } from "../../branches/types";

  type SubTab = "scripts" | "actions" | "include" | "ports";
  type OsScope = "default" | "macos" | "linux" | "windows";
  type HookPhase = "post_create" | "pre_merge" | "post_merge" | "pre_remove";

  const SUB_TABS: readonly { id: SubTab; label: string }[] = [
    { id: "scripts", label: "Lifecycle Scripts" },
    { id: "actions", label: "Run Actions" },
    { id: "include", label: "Files to Copy" },
    { id: "ports", label: "Ports & Import" },
  ];

  const OS_SCOPES: readonly { id: OsScope; label: string }[] = [
    { id: "default", label: "Default" },
    { id: "macos", label: osDisplayName("macos") },
    { id: "linux", label: osDisplayName("linux") },
    { id: "windows", label: osDisplayName("windows") },
  ];

  const PHASES: readonly { id: HookPhase; label: string; hint: string }[] = [
    {
      id: "post_create",
      label: "Setup (post_create)",
      hint: "Runs inside each newly created worktree (e.g. bun install, db migrate).",
    },
    {
      id: "pre_merge",
      label: "Pre-merge checks (pre_merge)",
      hint: "Runs in the worktree before merging into the target branch.",
    },
    {
      id: "post_merge",
      label: "Post-merge (post_merge)",
      hint: "Runs in the main checkout after a worktree merge completes.",
    },
    {
      id: "pre_remove",
      label: "Teardown (pre_remove)",
      hint: "Runs inside the worktree before deletion; failures block non-forced removal.",
    },
  ];

  const ENV_VARS: readonly { name: string; alias: string; desc: string }[] = [
    { name: "WAYLODE_ROOT_PATH", alias: "GITPULSE_ROOT_PATH", desc: "Absolute path to the main repository checkout." },
    { name: "WAYLODE_WORKSPACE_NAME", alias: "GITPULSE_WORKSPACE_NAME", desc: "Directory name of the active worktree." },
    { name: "WAYLODE_PORT", alias: "GITPULSE_PORT", desc: "Start port of the worktree's isolated 10-port block." },
    { name: "WAYLODE_PORT_END", alias: "GITPULSE_PORT_END", desc: "End port (WAYLODE_PORT + 9) of the isolated block." },
    { name: "WAYLODE_WORKTREE_PATH", alias: "GITPULSE_WORKTREE_PATH", desc: "Absolute path to the worktree directory." },
    { name: "WAYLODE_BRANCH", alias: "GITPULSE_BRANCH", desc: "Branch checked out in the worktree." },
  ];

  function emptyConfig(): WorktreeHooksConfig {
    return {
      post_create: [],
      pre_merge: [],
      post_merge: [],
      pre_remove: [],
      run_actions: [],
      os_overrides: {},
    };
  }

  function cloneConfig(cfg: WorktreeHooksConfig | null | undefined): WorktreeHooksConfig {
    if (!cfg) return emptyConfig();
    const os_overrides: Record<string, HookPhaseOverrides> = {};
    for (const [k, v] of Object.entries(cfg.os_overrides ?? {})) {
      os_overrides[k] = {
        ...(v.post_create ? { post_create: [...v.post_create] } : {}),
        ...(v.pre_merge ? { pre_merge: [...v.pre_merge] } : {}),
        ...(v.post_merge ? { post_merge: [...v.post_merge] } : {}),
        ...(v.pre_remove ? { pre_remove: [...v.pre_remove] } : {}),
      };
    }
    return {
      post_create: [...(cfg.post_create ?? [])],
      pre_merge: [...(cfg.pre_merge ?? [])],
      post_merge: [...(cfg.post_merge ?? [])],
      pre_remove: [...(cfg.pre_remove ?? [])],
      run_actions: (cfg.run_actions ?? []).map((a) => ({
        id: a.id,
        label: a.label,
        command: a.command,
        os_overrides: { ...(a.os_overrides ?? {}) },
      })),
      os_overrides,
    };
  }

  let activeTab = $state<SubTab>("scripts");
  let layer = $state<"shared" | "local">("shared");
  let osScope = $state<OsScope>("default");

  let loading = $state(false);
  let saving = $state(false);
  let approving = $state(false);
  let importing = $state(false);
  let savingInclude = $state(false);

  let preview = $state<WorktreeHooksPreview | null>(null);
  let sharedDraft = $state<WorktreeHooksConfig>(emptyConfig());
  let localDraft = $state<WorktreeHooksConfig>(emptyConfig());
  let includeDoc = $state<WorktreeIncludeDocument>({
    present: false,
    content: "",
    scan: { present: false, warnings: [], unreadable_reason: null },
  });
  let includeDraft = $state("");

  let statusMessage = $state<string | null>(null);
  let errorMessage = $state<string | null>(null);
  let draftNotice = $state<string | null>(null);

  const activeDraft = $derived(layer === "shared" ? sharedDraft : localDraft);

  function phaseCommands(cfg: WorktreeHooksConfig, scope: OsScope, phase: HookPhase): string {
    if (scope === "default") {
      return (cfg[phase] ?? []).join("\n");
    }
    const list = cfg.os_overrides?.[scope]?.[phase];
    return list ? list.join("\n") : "";
  }

  function updatePhaseCommands(phase: HookPhase, raw: string) {
    const lines = raw
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => l.length > 0);
    const next = cloneConfig(activeDraft);
    if (osScope === "default") {
      next[phase] = lines;
    } else {
      const existing = { ...(next.os_overrides[osScope] ?? {}) };
      if (lines.length === 0) {
        delete existing[phase];
      } else {
        existing[phase] = lines;
      }
      if (Object.keys(existing).length === 0) {
        delete next.os_overrides[osScope];
      } else {
        next.os_overrides[osScope] = existing;
      }
    }
    if (layer === "shared") sharedDraft = next;
    else localDraft = next;
  }

  function addRunAction() {
    const next = cloneConfig(activeDraft);
    const index = next.run_actions.length + 1;
    next.run_actions.push({
      id: `action_${index}`,
      label: `Action ${index}`,
      command: "",
      os_overrides: {},
    });
    if (layer === "shared") sharedDraft = next;
    else localDraft = next;
  }

  function updateRunAction(index: number, patch: Partial<WorktreeRunAction>) {
    const next = cloneConfig(activeDraft);
    const current = next.run_actions[index];
    if (!current) return;
    next.run_actions[index] = { ...current, ...patch };
    if (layer === "shared") sharedDraft = next;
    else localDraft = next;
  }

  function updateRunActionOs(index: number, osKey: "macos" | "linux" | "windows", value: string) {
    const next = cloneConfig(activeDraft);
    const current = next.run_actions[index];
    if (!current) return;
    const overrides = { ...current.os_overrides };
    if (value.trim().length === 0) {
      delete overrides[osKey];
    } else {
      overrides[osKey] = value;
    }
    next.run_actions[index] = { ...current, os_overrides: overrides };
    if (layer === "shared") sharedDraft = next;
    else localDraft = next;
  }

  function removeRunAction(index: number) {
    const next = cloneConfig(activeDraft);
    next.run_actions.splice(index, 1);
    if (layer === "shared") sharedDraft = next;
    else localDraft = next;
  }

  async function loadAll(repo: string) {
    loading = true;
    errorMessage = null;
    try {
      const [hooksResult, includeResult] = await Promise.all([
        invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", { repoPath: repo }),
        invoke<WorktreeIncludeDocument>("cmd_read_worktree_include", { repoPath: repo }),
      ]);
      if ($currentRepoPath !== repo) return;
      preview = hooksResult;
      sharedDraft = cloneConfig(hooksResult?.config);
      localDraft = cloneConfig(hooksResult?.local_config);
      includeDoc = includeResult;
      includeDraft = includeResult.content;
    } catch (err: unknown) {
      if ($currentRepoPath === repo) {
        errorMessage = describeError(err, "worktree environment");
      }
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    const repo = $currentRepoPath;
    if (!repo) {
      preview = null;
      sharedDraft = emptyConfig();
      localDraft = emptyConfig();
      includeDoc = {
        present: false,
        content: "",
        scan: { present: false, warnings: [], unreadable_reason: null },
      };
      includeDraft = "";
      return;
    }
    void loadAll(repo);
  });

  async function saveHooks() {
    const repo = $currentRepoPath;
    if (!repo) return;
    saving = true;
    statusMessage = null;
    errorMessage = null;
    draftNotice = null;
    try {
      if (layer === "shared") {
        const updated = await invoke<WorktreeHooksPreview>("cmd_save_worktree_hooks", {
          repoPath: repo,
          config: sharedDraft,
        });
        preview = updated;
        sharedDraft = cloneConfig(updated.config);
        statusMessage = updated.approved
          ? "Saved .gitpulse/hooks.json (already approved)."
          : "Saved .gitpulse/hooks.json. Review the exact preview below and approve before execution.";
      } else {
        const updated = await invoke<WorktreeHooksConfig>("cmd_save_local_worktree_hooks", {
          repoPath: repo,
          config: localDraft,
        });
        localDraft = cloneConfig(updated);
        if (preview) {
          preview = { ...preview, local_config: updated };
        }
        statusMessage = "Saved personal local overrides to Waylode config (Git status stays clean).";
      }
    } catch (err: unknown) {
      errorMessage = describeError(err, "save worktree hooks");
    } finally {
      saving = false;
    }
  }

  async function approveSharedHooks() {
    const repo = $currentRepoPath;
    if (!repo || !preview || !preview.file) return;
    approving = true;
    statusMessage = null;
    errorMessage = null;
    try {
      await invoke("cmd_approve_worktree_hooks", {
        repoPath: repo,
        content: preview.content,
      });
      await loadAll(repo);
      statusMessage = "Approved exact .gitpulse/hooks file content for this repository.";
    } catch (err: unknown) {
      errorMessage = describeError(err, "approve worktree hooks");
    } finally {
      approving = false;
    }
  }

  async function saveInclude() {
    const repo = $currentRepoPath;
    if (!repo) return;
    savingInclude = true;
    statusMessage = null;
    errorMessage = null;
    try {
      const updated = await invoke<WorktreeIncludeDocument>("cmd_save_worktree_include", {
        repoPath: repo,
        content: includeDraft,
      });
      includeDoc = updated;
      includeDraft = updated.content;
      statusMessage = updated.scan.warnings.length > 0
        ? `Saved .worktreeinclude with ${updated.scan.warnings.length} secret-copy warning(s).`
        : "Saved .worktreeinclude with no secret-copy warnings.";
    } catch (err: unknown) {
      errorMessage = describeError(err, "save .worktreeinclude");
    } finally {
      savingInclude = false;
    }
  }

  function applyDraftToEditor(draft: WorktreeHooksImportDraft) {
    const cloned = cloneConfig(draft.config);
    if (layer === "shared") sharedDraft = cloned;
    else localDraft = cloned;
    draftNotice =
      draft.notes.join(" ") ||
      `Loaded draft from ${draft.source}. Nothing has been saved or approved yet.`;
    statusMessage = null;
    errorMessage = null;
    activeTab = "scripts";
  }

  async function detectScripts() {
    const repo = $currentRepoPath;
    if (!repo) return;
    importing = true;
    errorMessage = null;
    statusMessage = null;
    try {
      const draft = await invoke<WorktreeHooksImportDraft>("cmd_detect_worktree_scripts", {
        repoPath: repo,
      });
      applyDraftToEditor(draft);
    } catch (err: unknown) {
      errorMessage = describeError(err, "detect scripts");
    } finally {
      importing = false;
    }
  }

  async function importConductor() {
    const repo = $currentRepoPath;
    if (!repo) return;
    importing = true;
    errorMessage = null;
    statusMessage = null;
    try {
      const draft = await invoke<WorktreeHooksImportDraft>("cmd_import_conductor_hooks", {
        repoPath: repo,
      });
      applyDraftToEditor(draft);
    } catch (err: unknown) {
      errorMessage = describeError(err, "import Conductor config");
    } finally {
      importing = false;
    }
  }
</script>

<section class="gp-card p-4 flex flex-col gap-4" data-testid="worktree-env-settings">
  {#if !$currentRepoPath}
    <div class="gp-notice" data-tone="neutral">
      Open a repository to configure its worktree lifecycle scripts, Run actions, `.worktreeinclude`, and local overrides.
    </div>
  {:else}
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-1" role="tablist" aria-label="Worktree environment tabs">
        {#each SUB_TABS as tab (tab.id)}
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === tab.id}
            data-testid="worktree-env-tab-{tab.id}"
            class="gp-btn {activeTab === tab.id ? 'border-accent text-accent' : ''}"
            data-size="sm"
            onclick={() => (activeTab = tab.id)}
          >
            {tab.label}
          </button>
        {/each}
      </div>
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-size="sm"
        disabled={loading}
        onclick={() => $currentRepoPath && void loadAll($currentRepoPath)}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        Refresh
      </button>
    </div>

    {#if draftNotice}
      <div class="gp-notice" data-tone="warn" data-testid="worktree-env-draft-notice">
        {draftNotice}
      </div>
    {/if}
    {#if statusMessage}
      <div class="gp-notice" data-tone="ok" data-testid="worktree-env-status">
        {statusMessage}
      </div>
    {/if}
    {#if errorMessage}
      <div class="gp-notice" data-tone="danger" data-testid="worktree-env-error">
        {errorMessage}
      </div>
    {/if}

    {#if activeTab === "scripts" || activeTab === "actions"}
      <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-surface/65 border border-edge-soft px-3 py-2">
        <div class="flex items-center gap-1.5" role="group" aria-label="Configuration layer">
          <Layers size={13} class="text-textMuted" />
          <button
            type="button"
            class="gp-btn {layer === 'shared' ? 'border-accent text-accent' : ''}"
            data-size="sm"
            aria-pressed={layer === "shared"}
            data-testid="worktree-env-layer-shared"
            onclick={() => (layer = "shared")}
          >
            Shared (.gitpulse/hooks.json)
          </button>
          <button
            type="button"
            class="gp-btn {layer === 'local' ? 'border-accent text-accent' : ''}"
            data-size="sm"
            aria-pressed={layer === "local"}
            data-testid="worktree-env-layer-local"
            onclick={() => (layer = "local")}
          >
            Local Overrides (untracked)
          </button>
        </div>

        {#if activeTab === "scripts"}
          <div class="flex items-center gap-1" role="group" aria-label="Operating system override">
            {#each OS_SCOPES as scope (scope.id)}
              <button
                type="button"
                class="gp-btn {osScope === scope.id ? 'border-accent text-accent' : ''}"
                data-size="sm"
                aria-pressed={osScope === scope.id}
                data-testid="worktree-env-os-{scope.id}"
                onclick={() => (osScope = scope.id)}
              >
                {scope.label}
              </button>
            {/each}
          </div>
        {/if}
      </div>

      {#if layer === "local"}
        <p class="text-micro text-textMuted">
          Local overrides are stored in Waylode's config directory (never committed to Git). Approved shared hooks run first, then your local overrides run with the same port block and root path variables.
        </p>
      {/if}
    {/if}

    {#if activeTab === "scripts"}
      <div class="flex flex-col gap-3">
        {#each PHASES as phase (phase.id)}
          <div class="flex flex-col gap-1">
            <label for="wt-hook-{phase.id}" class="text-xs font-medium text-textPrimary flex items-center justify-between gap-2">
              <span>{phase.label}</span>
              {#if osScope !== "default"}
                <span class="text-micro text-textMuted font-mono">{osScope} override (blank inherits default)</span>
              {/if}
            </label>
            <p class="text-micro text-textMuted">{phase.hint}</p>
            <textarea
              id="wt-hook-{phase.id}"
              rows={3}
              class="gp-field-multi w-full font-mono text-xs"
              placeholder="One shell command per line"
              value={phaseCommands(activeDraft, osScope, phase.id)}
              oninput={(e) => updatePhaseCommands(phase.id, (e.currentTarget as HTMLTextAreaElement).value)}
            ></textarea>
          </div>
        {/each}

        <div class="flex flex-wrap items-center justify-between gap-2 pt-1">
          <span class="text-micro text-textMuted">
            Every command is checked by the command gate and runs with a bounded timeout.
          </span>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1.5"
            data-variant="primary"
            data-size="sm"
            disabled={saving}
            data-testid="worktree-env-save-hooks"
            onclick={() => void saveHooks()}
          >
            <Save size={12} />
            {saving ? "Saving…" : layer === "shared" ? "Save .gitpulse/hooks.json" : "Save Local Overrides"}
          </button>
        </div>

        {#if layer === "shared" && preview && preview.file}
          <div class="rounded-xl border border-edge bg-surface/50 p-3 flex flex-col gap-2" data-testid="worktree-env-approval-box">
            <div class="flex items-center justify-between gap-2">
              <span class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
                <ShieldCheck size={13} class={preview.approved ? "text-ok" : "text-warn"} />
                {preview.file} — {preview.approved ? "Approved" : "Approval required"}
              </span>
              {#if !preview.approved}
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-variant="primary"
                  data-size="sm"
                  disabled={approving}
                  data-testid="worktree-env-approve-btn"
                  onclick={() => void approveSharedHooks()}
                >
                  <Check size={12} />
                  {approving ? "Approving…" : "Approve exact file"}
                </button>
              {/if}
            </div>
            <pre class="max-h-40 overflow-auto rounded-lg bg-background/60 p-2 font-mono text-micro text-textPrimary whitespace-pre-wrap">{preview.content}</pre>
          </div>
        {/if}
      </div>
    {:else if activeTab === "actions"}
      <div class="flex flex-col gap-3">
        <div class="flex items-center justify-between gap-2">
          <p class="text-micro text-textMuted">
            Custom Run actions appear on every worktree row in the sidebar and receive isolated `WAYLODE_PORT` blocks.
          </p>
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1 shrink-0"
            data-size="sm"
            data-testid="worktree-env-add-action"
            onclick={addRunAction}
          >
            <Plus size={12} />
            Add Run Action
          </button>
        </div>

        {#if activeDraft.run_actions.length === 0}
          <div class="rounded-xl border border-edge-soft bg-surface/40 p-4 text-center text-micro text-textMuted">
            No Run actions configured in the {layer} layer yet. Add one above or use Detect Scripts in Ports &amp; Import.
          </div>
        {:else}
          <div class="flex flex-col gap-3">
            {#each activeDraft.run_actions as action, idx (`${idx}`)}
              <div class="rounded-xl border border-edge bg-surface/50 p-3 flex flex-col gap-2">
                <div class="flex items-center gap-2">
                  <Play size={12} class="text-accent shrink-0" />
                  <input
                    type="text"
                    class="gp-field flex-1 font-mono text-xs"
                    placeholder="id (e.g. dev)"
                    aria-label="Run action id"
                    value={action.id}
                    oninput={(e) => updateRunAction(idx, { id: (e.currentTarget as HTMLInputElement).value })}
                  />
                  <input
                    type="text"
                    class="gp-field flex-1 text-xs"
                    placeholder="Label (e.g. Dev server)"
                    aria-label="Run action label"
                    value={action.label}
                    oninput={(e) => updateRunAction(idx, { label: (e.currentTarget as HTMLInputElement).value })}
                  />
                  <button
                    type="button"
                    class="gp-icon-btn text-danger"
                    data-size="sm"
                    aria-label="Remove run action"
                    onclick={() => removeRunAction(idx)}
                  >
                    <Trash2 size={12} />
                  </button>
                </div>
                <input
                  type="text"
                  class="gp-field w-full font-mono text-xs"
                  placeholder="Default command (e.g. PORT=$WAYLODE_PORT bun run dev)"
                  aria-label="Run action default command"
                  value={action.command}
                  oninput={(e) => updateRunAction(idx, { command: (e.currentTarget as HTMLInputElement).value })}
                />
                <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
                  {#each ["macos", "linux", "windows"] as const as osKey (osKey)}
                    <input
                      type="text"
                      class="gp-field w-full font-mono text-micro"
                      placeholder="{osKey} override (optional)"
                      aria-label="{osKey} override for {action.label || action.id}"
                      value={action.os_overrides?.[osKey] ?? ""}
                      oninput={(e) => updateRunActionOs(idx, osKey, (e.currentTarget as HTMLInputElement).value)}
                    />
                  {/each}
                </div>
              </div>
            {/each}
          </div>
        {/if}

        <div class="flex justify-end pt-1">
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1.5"
            data-variant="primary"
            data-size="sm"
            disabled={saving}
            onclick={() => void saveHooks()}
          >
            <Save size={12} />
            {saving ? "Saving…" : layer === "shared" ? "Save .gitpulse/hooks.json" : "Save Local Overrides"}
          </button>
        </div>
      </div>
    {:else if activeTab === "include"}
      <div class="flex flex-col gap-3">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-1.5">
            <FileCode2 size={13} class="text-accent" />
            <span class="text-xs font-medium text-textPrimary">.worktreeinclude</span>
          </div>
          <span class="text-micro text-textMuted">
            {includeDoc.present ? "Tracked/local rules copied into every new worktree" : "Not created yet"}
          </span>
        </div>
        <p class="text-micro text-textMuted">
          List gitignored paths (one pattern per line) to reflink/copy into every newly created worktree. Avoid copying secret-bearing files like <code class="font-mono">.env</code> or private keys.
        </p>
        <textarea
          rows={8}
          class="gp-field-multi w-full font-mono text-xs"
          aria-label=".worktreeinclude patterns"
          data-testid="worktree-include-editor"
          placeholder="# Example:\n.env.example\nconfig/local-dev.json"
          bind:value={includeDraft}
        ></textarea>

        {#if includeDoc.scan.unreadable_reason}
          <div class="gp-notice" data-tone="danger">
            {includeDoc.scan.unreadable_reason}
          </div>
        {/if}

        {#if includeDoc.scan.warnings.length > 0}
          <div class="rounded-xl border border-edge bg-surface/60 p-3 flex flex-col gap-2" data-testid="worktree-include-warnings">
            <div class="flex items-center gap-1.5 text-warn text-xs font-medium">
              <AlertTriangle size={13} />
              <span>Secret-copy warnings ({includeDoc.scan.warnings.length})</span>
            </div>
            <ul class="space-y-1.5">
              {#each includeDoc.scan.warnings as warning, idx (`${warning.line}-${idx}`)}
                <li class="text-micro text-textPrimary flex flex-col gap-0.5">
                  <span>{warning.message}</span>
                  {#if warning.secret_hits.length > 0}
                    <span class="font-mono text-textMuted">
                      {#each warning.secret_hits as hit, hIdx (`${hit.path}:${hit.line}:${hIdx}`)}
                        {hit.path}:{hit.line} ({hit.rule}){hIdx < warning.secret_hits.length - 1 ? ", " : ""}
                      {/each}
                    </span>
                  {/if}
                </li>
              {/each}
            </ul>
          </div>
        {/if}

        <div class="flex justify-end">
          <button
            type="button"
            class="gp-btn inline-flex items-center gap-1.5"
            data-variant="primary"
            data-size="sm"
            disabled={savingInclude}
            data-testid="worktree-include-save"
            onclick={() => void saveInclude()}
          >
            <Save size={12} />
            {savingInclude ? "Saving…" : "Save .worktreeinclude"}
          </button>
        </div>
      </div>
    {:else if activeTab === "ports"}
      <div class="flex flex-col gap-4">
        <div class="rounded-xl border border-edge bg-surface/50 p-3 flex flex-col gap-2">
          <div class="flex items-center gap-1.5 text-xs font-medium text-textPrimary">
            <Sparkles size={13} class="text-accent" />
            <span>Detect Scripts &amp; Conductor Import</span>
          </div>
          <p class="text-micro text-textMuted">
            Populate an editable draft from repository manifests (<code class="font-mono">package.json</code>, <code class="font-mono">Cargo.toml</code>, <code class="font-mono">Makefile</code>) or import <code class="font-mono">conductor.json</code> / <code class="font-mono">.conductor/settings.toml</code>. Drafts are never saved or approved automatically.
          </p>
          <div class="flex flex-wrap items-center gap-2 pt-1">
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1.5"
              data-size="sm"
              disabled={importing}
              data-testid="worktree-env-detect-btn"
              onclick={() => void detectScripts()}
            >
              <Sparkles size={12} />
              Detect Scripts
            </button>
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1.5"
              data-size="sm"
              disabled={importing}
              data-testid="worktree-env-import-conductor-btn"
              onclick={() => void importConductor()}
            >
              <Download size={12} />
              Import Conductor Config
            </button>
          </div>
        </div>

        <div class="rounded-xl border border-edge bg-surface/50 p-3 flex flex-col gap-2">
          <div class="flex items-center gap-1.5 text-xs font-medium text-textPrimary">
            <Terminal size={13} class="text-accent" />
            <span>Isolated 10-Port Blocks &amp; Environment Variables</span>
          </div>
          <p class="text-micro text-textMuted">
            Each worktree leases an exclusive 10-port block starting at port 40000 and releases it when removed. All lifecycle hooks and Run actions receive these variables:
          </p>
          <div class="grid grid-cols-1 gap-1.5 pt-1">
            {#each ENV_VARS as item (item.name)}
              <div class="flex flex-wrap items-baseline justify-between gap-2 rounded-lg bg-background/50 px-2.5 py-1.5 text-micro">
                <span class="font-mono text-textPrimary">
                  {item.name}
                  <span class="text-textMuted"> ({item.alias})</span>
                </span>
                <span class="text-textMuted">{item.desc}</span>
              </div>
            {/each}
          </div>
        </div>
      </div>
    {/if}
  {/if}
</section>
