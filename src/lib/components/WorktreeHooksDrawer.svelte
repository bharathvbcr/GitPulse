<script lang="ts">
  import { untrack } from "svelte";
  import { invoke } from "../ipc/invoke";
  import { reportPanelError } from "../diagnostics/report";
  import {
    type WorktreeHooksConfig,
    type WorktreeHooksPreview,
    type WorktreeIncludeFile,
    type WorktreeRunAction,
  } from "../branches/types";
  import { AlertTriangle, Check, Download, Plus, Save, ShieldAlert, Trash2, X } from "@lucide/svelte";

  interface Props {
    repoPath: string;
    onClose: () => void;
    onHooksUpdated?: (preview: WorktreeHooksPreview | null) => void;
  }

  let { repoPath, onClose, onHooksUpdated }: Props = $props();

  type DrawerTab = "hooks" | "include";
  let activeTab = $state<DrawerTab>("hooks");

  let postCreate = $state<string[]>([]);
  let preRemove = $state<string[]>([]);
  let preMerge = $state<string[]>([]);
  let postMerge = $state<string[]>([]);
  let runActions = $state<WorktreeRunAction[]>([]);

  let hooksPreview = $state<WorktreeHooksPreview | null>(null);
  let hooksBusy = $state(false);
  let hooksError = $state<string | null>(null);
  let hooksSavedNotice = $state<string | null>(null);

  let includeContent = $state("");
  let includeFile = $state<WorktreeIncludeFile | null>(null);
  let includeBusy = $state(false);
  let includeError = $state<string | null>(null);
  let includeSavedNotice = $state<string | null>(null);

  const SAFE_TEMPLATE_NAMES = new Set([
    ".env.example",
    ".env.sample",
    ".env.template",
    ".env.dist",
    "env.example",
    "env.sample",
  ]);

  /** Lightweight client-side preview hints while typing before save runs `scan_worktree_include`. */
  const livePatternHints = $derived.by(() => {
    const hints: { line: number; pattern: string; label: string }[] = [];
    const lines = includeContent.split(/\r?\n/);
    for (let i = 0; i < lines.length; i += 1) {
      const trimmed = lines[i].trim();
      if (!trimmed || trimmed.startsWith("#") || trimmed.startsWith("!")) continue;
      const norm = trimmed.replace(/^\.\//, "").replace(/^\//, "").replace(/\/$/, "").toLowerCase();
      if (!norm) continue;
      const base = norm.split("/").pop() ?? norm;
      if (
        (SAFE_TEMPLATE_NAMES.has(base) ||
          base.endsWith(".example") ||
          base.endsWith(".sample") ||
          base.endsWith(".template")) &&
        !base.includes("*") &&
        !base.includes("?")
      ) {
        continue;
      }
      if (base === ".env" || base.startsWith(".env.") || base.startsWith(".env*") || base.endsWith(".env") || norm.includes("/.env")) {
        hints.push({ line: i + 1, pattern: trimmed, label: "dotenv file" });
      } else if (
        base.endsWith(".key") ||
        base.endsWith(".ppk") ||
        base.endsWith(".p12") ||
        base.endsWith(".pfx") ||
        base.startsWith("id_rsa") ||
        base.startsWith("id_ed25519") ||
        norm.startsWith(".ssh/") ||
        norm === ".ssh"
      ) {
        hints.push({ line: i + 1, pattern: trimmed, label: "private key file" });
      } else if (base.endsWith(".pem") || base.endsWith(".p8") || base.endsWith(".pkcs8")) {
        hints.push({ line: i + 1, pattern: trimmed, label: "certificate / PEM bundle" });
      } else if (
        base.includes("credential") ||
        base.includes("secret") ||
        base.startsWith("service-account") ||
        base.includes("kubeconfig") ||
        base === ".npmrc" ||
        base === ".pypirc" ||
        base === ".netrc" ||
        norm.startsWith(".aws/") ||
        norm === ".aws"
      ) {
        hints.push({ line: i + 1, pattern: trimmed, label: "credential / secret config" });
      }
    }
    return hints;
  });

  function applyPreviewToDraft(preview: WorktreeHooksPreview | null) {
    hooksPreview = preview;
    postCreate = preview ? [...preview.config.post_create] : [];
    preRemove = preview ? [...preview.config.pre_remove] : [];
    preMerge = preview ? [...preview.config.pre_merge] : [];
    postMerge = preview ? [...preview.config.post_merge] : [];
    runActions = preview ? preview.config.run_actions.map((a) => ({ ...a })) : [];
    onHooksUpdated?.(preview);
  }

  let loadEpoch = 0;

  async function loadAll(targetRepo: string) {
    const epoch = ++loadEpoch;
    hooksBusy = true;
    includeBusy = true;
    hooksError = null;
    includeError = null;
    hooksSavedNotice = null;
    includeSavedNotice = null;
    try {
      const preview = await invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", {
        repoPath: targetRepo,
      });
      if (epoch !== loadEpoch) return;
      applyPreviewToDraft(preview);
    } catch (err: unknown) {
      if (epoch === loadEpoch) hooksError = reportPanelError("worktrees", err);
    } finally {
      if (epoch === loadEpoch) hooksBusy = false;
    }

    try {
      const file = await invoke<WorktreeIncludeFile>("cmd_read_worktree_include", {
        repoPath: targetRepo,
      });
      if (epoch !== loadEpoch) return;
      includeFile = file;
      includeContent = file.content;
    } catch (err: unknown) {
      if (epoch === loadEpoch) includeError = reportPanelError("worktrees", err);
    } finally {
      if (epoch === loadEpoch) includeBusy = false;
    }
  }

  $effect(() => {
    const current = repoPath;
    if (!current) return;
    untrack(() => void loadAll(current));
  });

  function buildConfig(): WorktreeHooksConfig {
    return {
      post_create: postCreate.map((c) => c.trim()).filter(Boolean),
      pre_remove: preRemove.map((c) => c.trim()).filter(Boolean),
      pre_merge: preMerge.map((c) => c.trim()).filter(Boolean),
      post_merge: postMerge.map((c) => c.trim()).filter(Boolean),
      run_actions: runActions
        .map((a) => ({ name: a.name.trim(), command: a.command.trim() }))
        .filter((a) => a.name.length > 0 || a.command.length > 0),
    };
  }

  async function saveHooks() {
    const targetRepo = repoPath;
    const epoch = loadEpoch;
    hooksBusy = true;
    hooksError = null;
    hooksSavedNotice = null;
    try {
      const preview = await invoke<WorktreeHooksPreview>("cmd_save_worktree_hooks", {
        repoPath: targetRepo,
        config: buildConfig(),
      });
      if (epoch !== loadEpoch) return;
      applyPreviewToDraft(preview);
      hooksSavedNotice = preview.approved
        ? "Saved .gitpulse/hooks.json (matches approved content)."
        : "Saved .gitpulse/hooks.json. Review and approve the exact file text below before any hook or Run action executes.";
    } catch (err: unknown) {
      if (epoch === loadEpoch) hooksError = reportPanelError("worktrees", err);
    } finally {
      if (epoch === loadEpoch) hooksBusy = false;
    }
  }

  async function importConductor() {
    const targetRepo = repoPath;
    const epoch = loadEpoch;
    hooksBusy = true;
    hooksError = null;
    hooksSavedNotice = null;
    try {
      const preview = await invoke<WorktreeHooksPreview>("cmd_import_conductor_hooks", {
        repoPath: targetRepo,
      });
      if (epoch !== loadEpoch) return;
      applyPreviewToDraft(preview);
      hooksSavedNotice =
        "Imported conductor.json into .gitpulse/hooks.json as an unapproved draft. Review the text below and click Approve before execution.";
    } catch (err: unknown) {
      if (epoch === loadEpoch) hooksError = reportPanelError("worktrees", err);
    } finally {
      if (epoch === loadEpoch) hooksBusy = false;
    }
  }

  async function approveCurrentHooks() {
    const targetRepo = repoPath;
    const shown = hooksPreview;
    if (!shown) return;
    const epoch = loadEpoch;
    hooksBusy = true;
    hooksError = null;
    try {
      await invoke("cmd_approve_worktree_hooks", {
        repoPath: targetRepo,
        content: shown.content,
      });
      const refreshed = await invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", {
        repoPath: targetRepo,
      });
      if (epoch !== loadEpoch) return;
      applyPreviewToDraft(refreshed);
      hooksSavedNotice = "Approved exact hooks file content for this repository.";
    } catch (err: unknown) {
      if (epoch === loadEpoch) hooksError = reportPanelError("worktrees", err);
    } finally {
      if (epoch === loadEpoch) hooksBusy = false;
    }
  }

  async function saveInclude() {
    const targetRepo = repoPath;
    const epoch = loadEpoch;
    includeBusy = true;
    includeError = null;
    includeSavedNotice = null;
    try {
      const file = await invoke<WorktreeIncludeFile>("cmd_save_worktree_include", {
        repoPath: targetRepo,
        content: includeContent,
      });
      if (epoch !== loadEpoch) return;
      includeFile = file;
      includeContent = file.content;
      includeSavedNotice =
        file.scan.warnings.length > 0
          ? `Saved .worktreeinclude with ${file.scan.warnings.length} secret-copy warning${file.scan.warnings.length === 1 ? "" : "s"}.`
          : "Saved .worktreeinclude with no secret-copy warnings.";
    } catch (err: unknown) {
      if (epoch === loadEpoch) includeError = reportPanelError("worktrees", err);
    } finally {
      if (epoch === loadEpoch) includeBusy = false;
    }
  }

  function addCommand(which: "post_create" | "pre_remove" | "pre_merge" | "post_merge") {
    if (which === "post_create") postCreate = [...postCreate, ""];
    else if (which === "pre_remove") preRemove = [...preRemove, ""];
    else if (which === "pre_merge") preMerge = [...preMerge, ""];
    else postMerge = [...postMerge, ""];
  }

  function updateCommand(which: "post_create" | "pre_remove" | "pre_merge" | "post_merge", idx: number, value: string) {
    if (which === "post_create") postCreate = postCreate.map((c, i) => (i === idx ? value : c));
    else if (which === "pre_remove") preRemove = preRemove.map((c, i) => (i === idx ? value : c));
    else if (which === "pre_merge") preMerge = preMerge.map((c, i) => (i === idx ? value : c));
    else postMerge = postMerge.map((c, i) => (i === idx ? value : c));
  }

  function removeCommand(which: "post_create" | "pre_remove" | "pre_merge" | "post_merge", idx: number) {
    if (which === "post_create") postCreate = postCreate.filter((_, i) => i !== idx);
    else if (which === "pre_remove") preRemove = preRemove.filter((_, i) => i !== idx);
    else if (which === "pre_merge") preMerge = preMerge.filter((_, i) => i !== idx);
    else postMerge = postMerge.filter((_, i) => i !== idx);
  }

  function addRunAction() {
    runActions = [...runActions, { name: "", command: "" }];
  }

  function updateRunAction(idx: number, field: "name" | "command", value: string) {
    runActions = runActions.map((a, i) => (i === idx ? { ...a, [field]: value } : a));
  }

  function removeRunAction(idx: number) {
    runActions = runActions.filter((_, i) => i !== idx);
  }

  const hookSections = $derived([
    { key: "post_create" as const, label: "post_create", hint: "Setup commands in each new worktree", items: postCreate },
    { key: "pre_remove" as const, label: "pre_remove", hint: "Teardown commands before worktree removal", items: preRemove },
    { key: "pre_merge" as const, label: "pre_merge", hint: "Checks run before merging a worktree", items: preMerge },
    { key: "post_merge" as const, label: "post_merge", hint: "Cleanup commands run after merge", items: postMerge },
  ]);
</script>

<div class="gp-card mx-1 mb-1.5 p-2.5 space-y-2 text-micro" data-testid="worktree-hooks-drawer">
  <div class="flex items-center justify-between gap-2">
    <div class="font-medium text-textPrimary">Hooks and Environment</div>
    <button
      type="button"
      onclick={onClose}
      aria-label="Close Hooks and Environment"
      class="p-0.5 rounded-full text-textMuted hover:bg-surfaceHover hover:text-textPrimary transition-colors"
    >
      <X size={11} />
    </button>
  </div>

  <div class="flex items-center gap-1 pb-1">
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-variant={activeTab === "hooks" ? "primary" : "ghost"}
      data-testid="hooks-drawer-tab-hooks"
      onclick={() => (activeTab = "hooks")}
    >
      Hooks &amp; Run Actions
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-variant={activeTab === "include" ? "primary" : "ghost"}
      data-testid="hooks-drawer-tab-include"
      onclick={() => (activeTab = "include")}
    >
      .worktreeinclude
    </button>
  </div>

  {#if activeTab === "hooks"}
    <div class="space-y-2">
      <div class="flex flex-wrap items-center justify-between gap-1.5">
        <span class="text-textMuted">
          Injects <code class="font-mono text-textPrimary">WAYLODE_PORT</code>..<code class="font-mono text-textPrimary">WAYLODE_PORT_END</code>, <code class="font-mono text-textPrimary">WAYLODE_ROOT_PATH</code>, and <code class="font-mono text-textPrimary">WAYLODE_WORKSPACE_NAME</code>.
        </span>
        <button
          type="button"
          class="gp-btn flex items-center gap-1"
          data-size="sm"
          data-variant="ghost"
          data-testid="hooks-import-conductor"
          disabled={hooksBusy}
          onclick={() => void importConductor()}
        >
          <Download size={10} />
          <span>Import conductor.json</span>
        </button>
      </div>

      {#if hooksError}
        <div class="gp-notice" data-tone="danger">{hooksError}</div>
      {/if}
      {#if hooksSavedNotice}
        <div class="gp-notice" data-tone="info" role="status">{hooksSavedNotice}</div>
      {/if}

      {#each hookSections as section (section.key)}
        <div class="space-y-1">
          <div class="flex items-center justify-between gap-1">
            <span class="font-mono font-medium text-textPrimary" title={section.hint}>{section.label}</span>
            <button
              type="button"
              class="gp-btn flex items-center gap-0.5"
              data-size="sm"
              data-variant="ghost"
              data-testid="hooks-add-{section.key}"
              onclick={() => addCommand(section.key)}
            >
              <Plus size={10} />
              <span>Add</span>
            </button>
          </div>
          {#if section.items.length === 0}
            <p class="text-textMuted italic">{section.hint} (none)</p>
          {:else}
            {#each section.items as cmd, idx (idx)}
              <div class="flex items-center gap-1">
                <input
                  value={cmd}
                  oninput={(e) => updateCommand(section.key, idx, (e.currentTarget as HTMLInputElement).value)}
                  placeholder="Shell command"
                  aria-label="{section.label} command {idx + 1}"
                  class="gp-field flex-1 min-w-0 font-mono"
                />
                <button
                  type="button"
                  onclick={() => removeCommand(section.key, idx)}
                  aria-label="Remove {section.label} command {idx + 1}"
                  class="p-1 rounded-full text-textMuted hover:text-danger transition-colors"
                >
                  <Trash2 size={10} />
                </button>
              </div>
            {/each}
          {/if}
        </div>
      {/each}

      <div class="space-y-1 pt-1.5">
        <div class="flex items-center justify-between gap-1">
          <span class="font-medium text-textPrimary">Run actions</span>
          <button
            type="button"
            class="gp-btn flex items-center gap-0.5"
            data-size="sm"
            data-variant="ghost"
            data-testid="hooks-add-run-action"
            onclick={addRunAction}
          >
            <Plus size={10} />
            <span>Add Action</span>
          </button>
        </div>
        {#if runActions.length === 0}
          <p class="text-textMuted italic">Per-worktree Run actions (e.g. dev server on $WAYLODE_PORT)</p>
        {:else}
          {#each runActions as action, idx (idx)}
            <div class="flex items-center gap-1">
              <input
                value={action.name}
                oninput={(e) => updateRunAction(idx, "name", (e.currentTarget as HTMLInputElement).value)}
                placeholder="Name"
                aria-label="Run action {idx + 1} name"
                class="gp-field w-24 shrink-0"
              />
              <input
                value={action.command}
                oninput={(e) => updateRunAction(idx, "command", (e.currentTarget as HTMLInputElement).value)}
                placeholder="Command (e.g. npm run dev -- --port $WAYLODE_PORT)"
                aria-label="Run action {idx + 1} command"
                class="gp-field flex-1 min-w-0 font-mono"
              />
              <button
                type="button"
                onclick={() => removeRunAction(idx)}
                aria-label="Remove run action {idx + 1}"
                class="p-1 rounded-full text-textMuted hover:text-danger transition-colors"
              >
                <Trash2 size={10} />
              </button>
            </div>
          {/each}
        {/if}
      </div>

      <div class="flex items-center justify-end gap-1.5 pt-1">
        <button
          type="button"
          class="gp-btn flex items-center gap-1"
          data-size="sm"
          data-variant="primary"
          data-testid="hooks-save-btn"
          disabled={hooksBusy}
          onclick={() => void saveHooks()}
        >
          <Save size={10} />
          <span>{hooksBusy ? "Saving…" : "Save hooks"}</span>
        </button>
      </div>

      {#if hooksPreview}
        <div class="rounded-xl bg-surface p-2 space-y-1.5 border border-edge-soft" data-testid="hooks-drawer-approval">
          <div class="flex items-center justify-between gap-2">
            <span class="font-mono text-textPrimary">{hooksPreview.file}</span>
            {#if hooksPreview.approved}
              <span class="gp-chip" data-tone="ok" data-kind="count">
                <Check size={9} /> Approved
              </span>
            {:else}
              <span class="gp-chip" data-tone="warn" data-kind="count">
                <AlertTriangle size={9} /> Unapproved
              </span>
            {/if}
          </div>
          <pre class="max-h-32 overflow-auto whitespace-pre-wrap font-mono text-textPrimary">{hooksPreview.content}</pre>
          {#if !hooksPreview.approved}
            <div class="flex items-center justify-between gap-2">
              <span class="text-textMuted">Nothing executes until you approve this exact file text.</span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                data-variant="primary"
                data-testid="hooks-drawer-approve-btn"
                disabled={hooksBusy}
                onclick={() => void approveCurrentHooks()}
              >
                Approve
              </button>
            </div>
          {/if}
        </div>
      {/if}
    </div>
  {:else}
    <div class="space-y-2">
      <p class="text-textMuted">
        Gitignored paths copied into each new worktree (one glob per line). Avoid copying secrets.
      </p>

      {#if includeError}
        <div class="gp-notice" data-tone="danger">{includeError}</div>
      {/if}
      {#if includeSavedNotice}
        <div class="gp-notice" data-tone="info" role="status">{includeSavedNotice}</div>
      {/if}

      <textarea
        bind:value={includeContent}
        rows={5}
        placeholder=".env.example&#10;config/local-dev.json"
        aria-label=".worktreeinclude patterns"
        data-testid="worktree-include-textarea"
        class="gp-field-multi w-full font-mono"
      ></textarea>

      {#if livePatternHints.length > 0}
        <div class="rounded-xl bg-surface p-2 border border-edge-soft space-y-1" data-testid="worktree-include-live-warnings">
          <div class="flex items-center gap-1 text-warn font-medium">
            <ShieldAlert size={11} />
            <span>Secret-copy pattern warning ({livePatternHints.length})</span>
          </div>
          {#each livePatternHints as hint (hint.line + ":" + hint.pattern)}
            <p class="text-textMuted">
              Line {hint.line}: <code class="font-mono text-textPrimary">{hint.pattern}</code> matches a {hint.label}.
            </p>
          {/each}
        </div>
      {/if}

      {#if includeFile?.scan.unreadable_reason}
        <div class="gp-notice" data-tone="warn">{includeFile.scan.unreadable_reason}</div>
      {/if}

      {#if includeFile && includeFile.scan.warnings.length > 0}
        <div class="rounded-xl bg-surface p-2 border border-edge-soft space-y-1" data-testid="worktree-include-scan-warnings">
          <div class="flex items-center gap-1 text-warn font-medium">
            <AlertTriangle size={11} />
            <span>Scanner findings ({includeFile.scan.warnings.length})</span>
          </div>
          {#each includeFile.scan.warnings as warning (warning.line + ":" + warning.pattern)}
            <div class="text-textMuted">
              <p>{warning.message}</p>
              {#if warning.secret_hits.length > 0}
                <p class="font-mono text-danger">
                  {warning.secret_hits.map((h) => `${h.path}:${h.line} (${h.rule})`).join(", ")}
                </p>
              {/if}
            </div>
          {/each}
        </div>
      {/if}

      <div class="flex items-center justify-end gap-1.5">
        <button
          type="button"
          class="gp-btn flex items-center gap-1"
          data-size="sm"
          data-variant="primary"
          data-testid="worktree-include-save-btn"
          disabled={includeBusy}
          onclick={() => void saveInclude()}
        >
          <Save size={10} />
          <span>{includeBusy ? "Saving…" : "Save .worktreeinclude"}</span>
        </button>
      </div>
    </div>
  {/if}
</div>
