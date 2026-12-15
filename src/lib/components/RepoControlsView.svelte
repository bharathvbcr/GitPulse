<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import {
    Database,
    Download,
    RefreshCw,
    Trash2,
    Lock,
    Unlock,
    Plus,
    Package,
    ShieldCheck,
    ShieldAlert,
    KeyRound,
    Loader2,
    X,
    CheckCircle2,
    AlertTriangle,
    FolderGit2,
    SlidersHorizontal,
    Search,
  } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { formatError } from "../ui/formatError";
  import { activeSectionFor } from "../views/viewRegistry";
  import { isTauri } from "../platform";
  import Checkbox from "./Checkbox.svelte";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import {
    REPO_TASK_PROGRESS_EVENT,
    formatTaskMetrics,
    nextOperationId,
    taskHeadline,
    validateLfsPatternInput,
    type LfsLockList,
    type LfsStatusReport,
    type LfsVersionInfo,
    type RepoTaskProgressEvent,
  } from "../repos/lfs";
  import {
    keysForFormat,
    signingFormatLabel,
    type GitSigningConfig,
    type SigningFormat,
    type SigningKeyInventory,
    type SigningReadinessReport,
  } from "../repos/signing";
  import type { IdentityScope } from "../repos/gitPreflight";
  import {
    describeSubmodules,
    isDestructiveSubmoduleChange,
    needsAttention,
    sortSubmodules,
    submoduleChangeConsequence,
    submoduleStateLabel,
    type SubmoduleChange,
    type SubmoduleInfo,
    type SubmoduleList,
  } from "../repos/submodules";

  type ControlsSection = "lfs" | "submodules" | "signing";

  const activeSection = $derived(
    activeSectionFor("controls", $repoStore.viewSections) as ControlsSection,
  );

  function selectSection(section: ControlsSection) {
    repoStore.setViewSection("controls", section);
  }

  // ---- Shared streaming task state -----------------------------------------
  let activeTask = $state<RepoTaskProgressEvent | null>(null);
  let activeOperationId = $state<string | null>(null);
  let cancelling = $state(false);
  let unlistenProgress: UnlistenFn | null = null;

  async function ensureProgressListener() {
    if (unlistenProgress || !isTauri()) return;
    try {
      unlistenProgress = await listen<RepoTaskProgressEvent>(
        REPO_TASK_PROGRESS_EVENT,
        (event) => {
          const payload = event.payload;
          if (!payload) return;
          if (activeOperationId && payload.operation_id !== activeOperationId) {
            return;
          }
          activeTask = payload;
          if (payload.done) {
            cancelling = false;
            const opId = payload.operation_id;
            setTimeout(() => {
              if (activeTask?.operation_id === opId && activeTask.done) {
                activeTask = null;
                if (activeOperationId === opId) activeOperationId = null;
              }
            }, 1400);
          }
        },
      );
    } catch {
      // Non-Tauri preview or listener setup unavailable.
    }
  }

  onDestroy(() => {
    unlistenProgress?.();
    unlistenProgress = null;
  });

  async function cancelActiveTask() {
    const opId = activeOperationId ?? activeTask?.operation_id;
    if (!opId || cancelling) return;
    cancelling = true;
    try {
      await invoke<boolean>("cmd_cancel_repo_task", { operationId: opId });
    } catch (err) {
      toastStore.error(`Could not cancel task. ${formatError(err)}`);
      cancelling = false;
    }
  }

  // ---- LFS state -----------------------------------------------------------
  let lfsVersion = $state<LfsVersionInfo | null>(null);
  let lfsStatus = $state<LfsStatusReport | null>(null);
  let lfsLocks = $state<LfsLockList | null>(null);
  let lfsLoading = $state(false);
  let lfsError = $state<string | null>(null);
  let lfsBusy = $state<string | null>(null);
  let newPattern = $state("");
  let patternError = $state<string | null>(null);
  let newLockPath = $state("");
  let pruneDryRun = $state(false);
  let pruneOutput = $state<string | null>(null);

  // ---- Submodules state ----------------------------------------------------
  let submodules = $state<SubmoduleInfo[]>([]);
  let submodulesTruncated = $state(false);
  let submodulesLoaded = $state(false);
  let submodulesError = $state<string | null>(null);
  let subBusy = $state<string | null>(null);
  let addSubUrl = $state("");
  let addSubPath = $state("");
  let addSubBranch = $state("");
  let addSubError = $state<string | null>(null);
  let armedSubmodule = $state<{ key: string; change: SubmoduleChange } | null>(null);

  // ---- Signing state -------------------------------------------------------
  let signingConfig = $state<GitSigningConfig | null>(null);
  let keyInventory = $state<SigningKeyInventory | null>(null);
  let signingReadiness = $state<SigningReadinessReport | null>(null);
  let signingLoading = $state(false);
  let signingError = $state<string | null>(null);
  let signingBusy = $state<string | null>(null);
  let editScope = $state<IdentityScope>("repo");
  let editFormat = $state<SigningFormat>("openpgp");
  let editEnabled = $state(false);
  let editSigningKey = $state("");

  const matchingKeys = $derived(keysForFormat(keyInventory, editFormat));
  const lfsAvailable = $derived(lfsVersion?.installed ?? lfsStatus?.version.installed ?? false);
  const lfsVersionBadge = $derived(
    lfsVersion?.installed && lfsVersion.version
      ? `git-lfs/${lfsVersion.version}`
      : lfsStatus?.version.installed && lfsStatus.version.version
        ? `git-lfs/${lfsStatus.version.version}`
        : "LFS unavailable",
  );

  function syncSigningDraftFromConfig(cfg: GitSigningConfig, scope: IdentityScope) {
    if (scope === "global") {
      editEnabled = cfg.global_enabled ?? cfg.enabled;
      editFormat = cfg.global_format ?? cfg.format;
      editSigningKey = cfg.global_signing_key ?? cfg.signing_key ?? "";
    } else {
      editEnabled = cfg.local_enabled ?? cfg.enabled;
      editFormat = cfg.local_format ?? cfg.format;
      editSigningKey = cfg.local_signing_key ?? cfg.signing_key ?? "";
    }
  }

  function switchSigningScope(scope: IdentityScope) {
    editScope = scope;
    if (signingConfig) {
      syncSigningDraftFromConfig(signingConfig, scope);
    }
  }

  // ---- Loaders -------------------------------------------------------------
  let loadGeneration = 0;

  async function loadLfs(repoPath: string, gen: number) {
    lfsLoading = true;
    lfsError = null;
    try {
      const [ver, status, locks] = await Promise.all([
        invoke<LfsVersionInfo>("cmd_lfs_version", { repoPath }),
        invoke<LfsStatusReport>("cmd_lfs_status", { repoPath }),
        invoke<LfsLockList>("cmd_lfs_locks", { repoPath }),
      ]);
      if (gen !== loadGeneration) return;
      lfsVersion = ver;
      lfsStatus = status;
      lfsLocks = locks;
    } catch (err) {
      if (gen !== loadGeneration) return;
      lfsError = formatError(err);
    } finally {
      if (gen === loadGeneration) lfsLoading = false;
    }
  }

  async function loadSubmodules(repoPath: string, gen: number) {
    submodulesError = null;
    try {
      const list = await invoke<SubmoduleList>("cmd_list_submodules", { repoPath });
      if (gen !== loadGeneration) return;
      submodules = sortSubmodules(list.submodules);
      submodulesTruncated = list.truncated;
      submodulesLoaded = true;
    } catch (err) {
      if (gen !== loadGeneration) return;
      submodulesError = formatError(err);
      submodulesLoaded = true;
    }
  }

  async function loadSigning(repoPath: string, gen: number) {
    signingLoading = true;
    signingError = null;
    try {
      const [cfg, inv] = await Promise.all([
        invoke<GitSigningConfig>("cmd_git_signing_config", { repoPath }),
        invoke<SigningKeyInventory>("cmd_list_signing_keys"),
      ]);
      if (gen !== loadGeneration) return;
      signingConfig = cfg;
      keyInventory = inv;
      syncSigningDraftFromConfig(cfg, editScope);
    } catch (err) {
      if (gen !== loadGeneration) return;
      signingError = formatError(err);
    } finally {
      if (gen === loadGeneration) signingLoading = false;
    }
  }

  async function refreshAll() {
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    const gen = ++loadGeneration;
    await ensureProgressListener();
    await Promise.all([
      loadLfs(repoPath, gen),
      loadSubmodules(repoPath, gen),
      loadSigning(repoPath, gen),
    ]);
  }

  $effect(() => {
    const repoPath = $currentRepoPath;
    untrack(() => {
      armedSubmodule = null;
      pruneOutput = null;
      signingReadiness = null;
      if (!repoPath) {
        lfsVersion = null;
        lfsStatus = null;
        lfsLocks = null;
        submodules = [];
        submodulesLoaded = false;
        signingConfig = null;
        return;
      }
      void refreshAll();
    });
  });

  // ---- LFS actions ---------------------------------------------------------
  async function handleTrackPattern() {
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    const err = validateLfsPatternInput(newPattern);
    patternError = err;
    if (err) return;
    lfsBusy = "track";
    try {
      await invoke<string>("cmd_lfs_track", {
        repoPath,
        pattern: newPattern.trim(),
      });
      newPattern = "";
      patternError = null;
      toastStore.success("Pattern added to Git LFS tracking.");
      await loadLfs(repoPath, loadGeneration);
      await repoStore.refresh();
    } catch (e) {
      toastStore.error(`Could not track pattern. ${formatError(e)}`);
    } finally {
      lfsBusy = null;
    }
  }

  async function handleUntrackPattern(pattern: string) {
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    lfsBusy = `untrack-${pattern}`;
    try {
      await invoke<string>("cmd_lfs_untrack", { repoPath, pattern });
      toastStore.success(`Stopped tracking ${pattern}.`);
      await loadLfs(repoPath, loadGeneration);
      await repoStore.refresh();
    } catch (e) {
      toastStore.error(`Could not untrack pattern. ${formatError(e)}`);
    } finally {
      lfsBusy = null;
    }
  }

  async function handleLfsStream(kind: "pull" | "fetch" | "prune") {
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    await ensureProgressListener();
    const opId = nextOperationId(`lfs-${kind}`);
    activeOperationId = opId;
    lfsBusy = kind;
    pruneOutput = null;
    activeTask = {
      operation_id: opId,
      kind: `lfs_${kind}`,
      phase: `Starting LFS ${kind}…`,
      percent: null,
      bytes_done: null,
      bytes_total: null,
      files_done: null,
      files_total: null,
      message: "",
      done: false,
      cancelled: false,
    };
    try {
      let output = "";
      if (kind === "pull") {
        output = await invoke<string>("cmd_lfs_pull", {
          repoPath,
          operationId: opId,
        });
        toastStore.success("LFS objects pulled.");
      } else if (kind === "fetch") {
        output = await invoke<string>("cmd_lfs_fetch", {
          repoPath,
          operationId: opId,
        });
        toastStore.success("LFS objects fetched.");
      } else {
        output = await invoke<string>("cmd_lfs_prune", {
          repoPath,
          dryRun: pruneDryRun,
          operationId: opId,
        });
        pruneOutput = output.trim() || (pruneDryRun ? "Dry run complete: nothing to prune." : "Prune complete.");
        toastStore.success(pruneDryRun ? "LFS prune dry run complete." : "LFS cache pruned.");
      }
      await loadLfs(repoPath, loadGeneration);
      await repoStore.refresh();
    } catch (e) {
      toastStore.error(`LFS ${kind} failed. ${formatError(e)}`);
    } finally {
      lfsBusy = null;
      cancelling = false;
      if (activeOperationId === opId) {
        activeOperationId = null;
        activeTask = null;
      }
    }
  }

  async function handleLockFile() {
    const repoPath = $currentRepoPath;
    const trimmed = newLockPath.trim();
    if (!repoPath || !trimmed) return;
    lfsBusy = "lock";
    try {
      await invoke<string>("cmd_lfs_lock", { repoPath, path: trimmed });
      newLockPath = "";
      toastStore.success(`Locked ${trimmed}.`);
      await loadLfs(repoPath, loadGeneration);
    } catch (e) {
      toastStore.error(`Could not lock file. ${formatError(e)}`);
    } finally {
      lfsBusy = null;
    }
  }

  async function handleUnlockFile(path: string, force = false) {
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    lfsBusy = `unlock-${path}`;
    try {
      await invoke<string>("cmd_lfs_unlock", { repoPath, path, force });
      toastStore.success(`Unlocked ${path}.`);
      await loadLfs(repoPath, loadGeneration);
    } catch (e) {
      toastStore.error(`Could not unlock file. ${formatError(e)}`);
    } finally {
      lfsBusy = null;
    }
  }

  // ---- Submodule actions ---------------------------------------------------
  async function runSubmoduleChange(key: string, change: SubmoduleChange) {
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    if (isDestructiveSubmoduleChange(change) && armedSubmodule?.key !== key) {
      armedSubmodule = { key, change };
      return;
    }
    armedSubmodule = null;
    const streams = change.kind === "add" || change.kind === "update";
    let opId: string | undefined;
    if (streams) {
      await ensureProgressListener();
      opId = nextOperationId(`sub-${change.kind}`);
      activeOperationId = opId;
      activeTask = {
        operation_id: opId,
        kind:
          change.kind === "add"
            ? "submodule_add"
            : change.kind === "update" && change.remote
              ? "submodule_update_remote"
              : "submodule_update",
        phase: "Running submodule operation…",
        percent: null,
        bytes_done: null,
        bytes_total: null,
        files_done: null,
        files_total: null,
        message: "",
        done: false,
        cancelled: false,
      };
    }
    subBusy = key;
    try {
      await invoke<string>("cmd_submodule_change", {
        repoPath,
        change,
        operationId: opId ?? null,
      });
      toastStore.success("Submodule updated.");
      await loadSubmodules(repoPath, loadGeneration);
      await repoStore.refresh();
    } catch (e) {
      toastStore.error(`Submodule operation failed. ${formatError(e)}`);
    } finally {
      subBusy = null;
      cancelling = false;
      if (opId && activeOperationId === opId) {
        activeOperationId = null;
        activeTask = null;
      }
    }
  }

  async function handleAddSubmodule() {
    const url = addSubUrl.trim();
    const path = addSubPath.trim();
    const branch = addSubBranch.trim();
    if (!url) {
      addSubError = "Enter a repository URL.";
      return;
    }
    if (!path) {
      addSubError = "Enter a target path inside this repository.";
      return;
    }
    addSubError = null;
    await runSubmoduleChange(`add-${path}`, {
      kind: "add",
      url,
      path,
      branch: branch || null,
    });
    if (!submodulesError) {
      addSubUrl = "";
      addSubPath = "";
      addSubBranch = "";
    }
  }

  // ---- Signing actions -----------------------------------------------------
  async function saveSigningConfig(overrides?: {
    enabled?: boolean;
    format?: SigningFormat;
    signingKey?: string;
  }) {
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    const enabled = overrides?.enabled ?? editEnabled;
    const format = overrides?.format ?? editFormat;
    const keyVal = (overrides?.signingKey ?? editSigningKey).trim();
    signingBusy = "save";
    try {
      const updated = await invoke<GitSigningConfig>("cmd_set_git_signing_config", {
        repoPath,
        update: {
          scope: editScope,
          enabled,
          format,
          signing_key: keyVal || null,
        },
      });
      signingConfig = updated;
      syncSigningDraftFromConfig(updated, editScope);
      toastStore.success(`Saved ${editScope === "global" ? "global" : "repository"} signing configuration.`);
    } catch (e) {
      toastStore.error(`Could not save signing configuration. ${formatError(e)}`);
    } finally {
      signingBusy = null;
    }
  }

  async function handleTestSigning() {
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    signingBusy = "test";
    try {
      signingReadiness = await invoke<SigningReadinessReport>("cmd_test_signing_readiness", {
        repoPath,
      });
    } catch (e) {
      toastStore.error(`Could not check signing readiness. ${formatError(e)}`);
    } finally {
      signingBusy = null;
    }
  }
</script>

<div class="gp-page bg-background text-xs font-sans flex-1 flex flex-col min-h-0 overflow-hidden">
  <!-- Header bar -->
  <header class="px-6 pt-5 pb-3 flex flex-wrap items-center justify-between gap-3 shrink-0">
    <div class="flex flex-wrap items-center gap-2.5 min-w-0">
      <SlidersHorizontal size={18} class="text-accent shrink-0" />
      <h1 class="text-base font-semibold text-textPrimary tracking-tight">Repository Controls</h1>
      <span
        class="gp-chip font-mono"
        data-tone={lfsAvailable ? "accent" : "warn"}
        data-kind="label"
      >
        {lfsVersionBadge}
      </span>
    </div>

    <div class="flex flex-wrap items-center gap-2 shrink-0">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-variant="primary"
        disabled={!$currentRepoPath || !lfsAvailable || lfsBusy !== null || activeTask !== null}
        onclick={() => void handleLfsStream("pull")}
        title="Download and check out Git LFS objects for the current branch"
      >
        {#if lfsBusy === "pull"}
          <Loader2 size={12} class="animate-spin" />
        {:else}
          <Download size={12} />
        {/if}
        <span>Pull LFS</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={!$currentRepoPath || !lfsAvailable || lfsBusy !== null || activeTask !== null}
        onclick={() => void handleLfsStream("fetch")}
        title="Fetch Git LFS objects from the remote without modifying working tree pointers"
      >
        {#if lfsBusy === "fetch"}
          <Loader2 size={12} class="animate-spin" />
        {:else}
          <RefreshCw size={12} />
        {/if}
        <span>Fetch LFS</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={!$currentRepoPath || !lfsAvailable || lfsBusy !== null || activeTask !== null}
        onclick={() => void handleLfsStream("prune")}
        title="Delete old unreferenced local Git LFS objects"
      >
        {#if lfsBusy === "prune"}
          <Loader2 size={12} class="animate-spin" />
        {:else}
          <Trash2 size={12} />
        {/if}
        <span>Prune LFS</span>
      </button>
      <button
        type="button"
        class="gp-icon-btn"
        data-size="sm"
        disabled={!$currentRepoPath || lfsLoading || signingLoading}
        onclick={() => void refreshAll()}
        title="Refresh LFS, submodules, and signing status"
        aria-label="Refresh repository controls"
      >
        <RefreshCw size={12} class={lfsLoading || signingLoading ? "animate-spin" : ""} />
      </button>
    </div>
  </header>

  <!-- Section tab strip -->
  <nav class="px-6 pb-3 flex items-center gap-1.5 shrink-0" aria-label="Repository Controls sections">
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-variant={activeSection === "lfs" ? "primary" : "ghost"}
      onclick={() => selectSection("lfs")}
    >
      <Database size={12} />
      <span>Git LFS</span>
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-variant={activeSection === "submodules" ? "primary" : "ghost"}
      onclick={() => selectSection("submodules")}
    >
      <Package size={12} />
      <span>Submodules</span>
      {#if submodulesLoaded && submodules.length > 0}
        <span class="font-mono text-micro opacity-80">({submodules.length})</span>
      {/if}
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-variant={activeSection === "signing" ? "primary" : "ghost"}
      onclick={() => selectSection("signing")}
    >
      <ShieldCheck size={12} />
      <span>Commit Signing</span>
    </button>
  </nav>

  <!-- Main workspace + right-hand quick status inspector -->
  <div class="@container flex-1 min-h-0 overflow-y-auto px-6 pb-6">
    {#if !$currentRepoPath}
      <div class="gp-card rounded-2xl p-8">
        <EmptyState
          icon={FolderGit2}
          title="No repository open"
          hint="Open a repository to manage Git LFS objects, submodules, and commit signing."
        />
      </div>
    {:else}
      <div class="grid grid-cols-1 @5xl:grid-cols-[minmax(0,1fr)_310px] gap-5 items-start">
        <!-- Primary column -->
        <div class="flex flex-col gap-4 min-w-0">
          <!-- Shared streaming task progress banner -->
          {#if activeTask}
            <section
              class="gp-card rounded-2xl p-4 flex flex-col gap-2.5"
              role="status"
              aria-live="polite"
            >
              <div class="flex items-center justify-between gap-3">
                <div class="flex items-center gap-2.5 min-w-0">
                  <Loader2 size={15} class="text-accent animate-spin shrink-0" />
                  <div class="min-w-0">
                    <div class="font-medium text-textPrimary truncate">
                      {taskHeadline(activeTask.kind, activeTask.phase)}
                    </div>
                    <div class="text-micro text-textMuted font-mono truncate">
                      {formatTaskMetrics(activeTask) || activeTask.message || activeTask.phase}
                    </div>
                  </div>
                </div>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-variant="danger"
                  disabled={cancelling || activeTask.done}
                  onclick={() => void cancelActiveTask()}
                >
                  <X size={12} />
                  <span>{cancelling ? "Cancelling…" : "Cancel"}</span>
                </button>
              </div>
              <div class="w-full h-1.5 rounded-full bg-surfaceHover overflow-hidden">
                <div
                  class="h-full rounded-full bg-accent"
                  style:width={activeTask.percent !== null ? `${activeTask.percent}%` : "35%"}
                ></div>
              </div>
            </section>
          {/if}

          {#if activeSection === "lfs"}
            <!-- Git LFS Tab -->
            {#if !lfsLoading && !lfsAvailable}
              <div class="gp-notice" data-tone="warn" role="status">
                <AlertTriangle size={14} class="shrink-0" />
                <div class="min-w-0">
                  <div class="font-medium text-textPrimary">Git LFS is not available in PATH</div>
                  <p class="text-micro text-textMuted mt-0.5">
                    {lfsVersion?.error ?? "Install git-lfs to pull, fetch, prune, or lock large binary assets."}
                  </p>
                </div>
              </div>
            {/if}

            {#if lfsError}
              <div class="gp-notice" data-tone="danger" role="alert">
                <AlertTriangle size={14} class="shrink-0" />
                <span>{lfsError}</span>
              </div>
            {/if}

            {#if pruneOutput}
              <section class="gp-card rounded-2xl p-4">
                <div class="flex items-center justify-between gap-2 mb-1.5">
                  <span class="gp-label">Prune output</span>
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    onclick={() => (pruneOutput = null)}
                    aria-label="Dismiss prune output"
                  >
                    <X size={11} />
                  </button>
                </div>
                <pre class="font-mono text-micro text-textSecondary whitespace-pre-wrap break-all">{pruneOutput}</pre>
              </section>
            {/if}

            <!-- Tracked patterns & Active locks two-column grid -->
            <div class="grid grid-cols-1 @2xl:grid-cols-2 gap-4">
              <!-- Tracked patterns -->
              <section class="gp-card rounded-2xl p-4 flex flex-col gap-3">
                <header class="flex items-center justify-between gap-2">
                  <div>
                    <h2 class="font-semibold text-textPrimary">Tracked patterns</h2>
                    <p class="text-micro text-textMuted font-mono">.gitattributes</p>
                  </div>
                  <Checkbox
                    label="Prune dry run"
                    checked={pruneDryRun}
                    onchange={(next) => (pruneDryRun = next)}
                  />
                </header>

                <form
                  class="flex items-center gap-2"
                  onsubmit={(e) => {
                    e.preventDefault();
                    void handleTrackPattern();
                  }}
                >
                  <input
                    type="text"
                    class="gp-field flex-1 min-w-0 font-mono"
                    placeholder="Add pattern (e.g., *.psd)"
                    bind:value={newPattern}
                    disabled={!lfsAvailable || lfsBusy !== null}
                    aria-label="Git LFS pattern to track"
                  />
                  <button
                    type="submit"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    data-variant="primary"
                    disabled={!lfsAvailable || lfsBusy !== null || !newPattern.trim()}
                  >
                    <Plus size={12} />
                    <span>Track</span>
                  </button>
                </form>

                {#if patternError}
                  <p class="text-micro text-danger">{patternError}</p>
                {/if}

                {#if lfsLoading && !lfsStatus}
                  <Skeleton variant="text" count={3} height="2rem" />
                {:else if (lfsStatus?.patterns.length ?? 0) === 0}
                  <EmptyState
                    icon={Database}
                    title="No LFS patterns tracked"
                    hint="Track binary extensions like *.psd or *.glb to store them in Git LFS."
                    compact
                  />
                {:else}
                  <ul class="flex flex-col gap-2">
                    {#each lfsStatus?.patterns ?? [] as entry (entry.pattern)}
                      <li class="flex items-center justify-between gap-2 rounded-xl border border-edgeSoft px-3 py-2">
                        <div class="min-w-0">
                          <div class="font-mono text-textPrimary truncate">{entry.pattern}</div>
                          <div class="text-micro text-textMuted truncate">{entry.source}</div>
                        </div>
                        <button
                          type="button"
                          class="gp-btn shrink-0"
                          data-size="sm"
                          data-variant="ghost"
                          disabled={lfsBusy !== null}
                          onclick={() => void handleUntrackPattern(entry.pattern)}
                        >
                          <span>Untrack</span>
                        </button>
                      </li>
                    {/each}
                  </ul>
                {/if}
              </section>

              <!-- Active locks -->
              <section class="gp-card rounded-2xl p-4 flex flex-col gap-3">
                <header class="flex items-center justify-between gap-2">
                  <div>
                    <h2 class="font-semibold text-textPrimary">Active locks</h2>
                    <p class="text-micro text-textMuted">Exclusive file locks for binary assets</p>
                  </div>
                  {#if lfsLocks && lfsLocks.locks.length > 0}
                    <span class="gp-chip font-mono" data-tone="accent" data-kind="label">
                      {lfsLocks.locks.length}
                    </span>
                  {/if}
                </header>

                <form
                  class="flex items-center gap-2"
                  onsubmit={(e) => {
                    e.preventDefault();
                    void handleLockFile();
                  }}
                >
                  <input
                    type="text"
                    class="gp-field flex-1 min-w-0 font-mono"
                    placeholder="Lock path (e.g., assets/hero.psd)"
                    bind:value={newLockPath}
                    disabled={!lfsAvailable || lfsBusy !== null}
                    aria-label="File path to lock in Git LFS"
                  />
                  <button
                    type="submit"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    disabled={!lfsAvailable || lfsBusy !== null || !newLockPath.trim()}
                  >
                    <Lock size={12} />
                    <span>Lock</span>
                  </button>
                </form>

                {#if lfsLoading && !lfsLocks}
                  <Skeleton variant="text" count={3} height="2rem" />
                {:else if (lfsLocks?.locks.length ?? 0) === 0}
                  <EmptyState
                    icon={Lock}
                    title="No active LFS locks"
                    hint="Lock a file before editing binary assets to prevent merge conflicts."
                    compact
                  />
                {:else}
                  <ul class="flex flex-col gap-2">
                    {#each lfsLocks?.locks ?? [] as lock (lock.id || lock.path)}
                      <li class="flex items-center justify-between gap-2 rounded-xl border border-edgeSoft px-3 py-2">
                        <div class="min-w-0">
                          <div class="font-mono text-textPrimary truncate">{lock.path}</div>
                          <div class="text-micro text-textMuted truncate">
                            {lock.owner || "Unknown owner"}{#if lock.id} · #{lock.id}{/if}
                          </div>
                        </div>
                        <div class="flex items-center gap-1 shrink-0">
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            disabled={lfsBusy !== null}
                            onclick={() => void handleUnlockFile(lock.path, false)}
                            title="Release lock on this file"
                          >
                            <Unlock size={11} />
                            <span>Unlock</span>
                          </button>
                        </div>
                      </li>
                    {/each}
                  </ul>
                {/if}
              </section>
            </div>

            <!-- Tracked LFS files -->
            <section class="gp-card rounded-2xl p-4 flex flex-col gap-3">
              <header class="flex items-center justify-between gap-2">
                <div class="flex items-center gap-2">
                  <h2 class="font-semibold text-textPrimary">Tracked LFS objects</h2>
                  {#if lfsStatus}
                    <span class="text-micro text-textMuted font-mono">
                      {lfsStatus.files.length}{lfsStatus.files_truncated ? "+" : ""} files
                    </span>
                  {/if}
                </div>
              </header>

              {#if lfsLoading && !lfsStatus}
                <Skeleton variant="text" count={3} height="1.75rem" />
              {:else if (lfsStatus?.files.length ?? 0) === 0}
                <p class="text-meta text-textMuted">
                  No Git LFS objects are currently indexed in HEAD.
                </p>
              {:else}
                <ul class="flex flex-col gap-1.5">
                  {#each lfsStatus?.files ?? [] as file (file.path)}
                    <li class="flex items-center justify-between gap-3 rounded-xl border border-edgeSoft px-3 py-2">
                      <div class="min-w-0 flex items-center gap-2">
                        <span class="font-mono text-textPrimary truncate">{file.path}</span>
                        {#if file.size_display}
                          <span class="text-micro text-textMuted font-mono shrink-0">{file.size_display}</span>
                        {/if}
                      </div>
                      <div class="flex items-center gap-2 shrink-0">
                        <span class="font-mono text-micro text-textMuted">{file.oid}</span>
                        <span
                          class="gp-chip"
                          data-tone={file.downloaded ? "ok" : "warn"}
                          data-kind="label"
                        >
                          {file.downloaded ? "Local" : "Pointer"}
                        </span>
                      </div>
                    </li>
                  {/each}
                </ul>
              {/if}
            </section>
          {:else if activeSection === "submodules"}
            <!-- Submodules Tab -->
            <section class="gp-card rounded-2xl p-4 flex flex-col gap-3">
              <header class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-2 min-w-0">
                  <Package size={15} class="text-accent shrink-0" />
                  <h2 class="font-semibold text-textPrimary">Submodules</h2>
                  <span class="text-meta text-textMuted truncate">
                    {submodulesLoaded ? describeSubmodules(submodules) : "Loading…"}
                  </span>
                </div>
                <div class="flex flex-wrap items-center gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={subBusy !== null || activeTask !== null}
                    onclick={() =>
                      void runSubmoduleChange("sub-sync-all", {
                        kind: "sync",
                        path: null,
                        recursive: true,
                      })}
                  >
                    <span>Sync URLs</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={subBusy !== null || activeTask !== null}
                    onclick={() =>
                      void runSubmoduleChange("sub-update-all", {
                        kind: "update",
                        path: null,
                        recursive: true,
                        remote: false,
                      })}
                  >
                    <span>Update all</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="primary"
                    disabled={subBusy !== null || activeTask !== null}
                    onclick={() =>
                      void runSubmoduleChange("sub-update-remote-all", {
                        kind: "update",
                        path: null,
                        recursive: true,
                        remote: true,
                      })}
                  >
                    <span>Update remote</span>
                  </button>
                </div>
              </header>

              <!-- Add submodule form -->
              <form
                class="rounded-xl border border-edgeSoft p-3 flex flex-col gap-2.5"
                onsubmit={(e) => {
                  e.preventDefault();
                  void handleAddSubmodule();
                }}
              >
                <div class="gp-label">Add submodule</div>
                <div class="grid grid-cols-1 @xl:grid-cols-[minmax(0,2fr)_minmax(0,1.2fr)_minmax(0,0.9fr)_auto] gap-2">
                  <input
                    type="text"
                    class="gp-field font-mono"
                    placeholder="https://github.com/org/repo.git"
                    bind:value={addSubUrl}
                    disabled={subBusy !== null || activeTask !== null}
                    aria-label="Submodule repository URL"
                  />
                  <input
                    type="text"
                    class="gp-field font-mono"
                    placeholder="libs/shared"
                    bind:value={addSubPath}
                    disabled={subBusy !== null || activeTask !== null}
                    aria-label="Submodule target path"
                  />
                  <input
                    type="text"
                    class="gp-field font-mono"
                    placeholder="Branch (optional)"
                    bind:value={addSubBranch}
                    disabled={subBusy !== null || activeTask !== null}
                    aria-label="Submodule branch"
                  />
                  <button
                    type="submit"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="primary"
                    disabled={subBusy !== null || activeTask !== null}
                  >
                    <Plus size={12} />
                    <span>Add</span>
                  </button>
                </div>
                {#if addSubError}
                  <p class="text-micro text-danger">{addSubError}</p>
                {/if}
              </form>

              {#if submodulesTruncated}
                <p class="text-micro text-warn flex items-center gap-1.5">
                  <AlertTriangle size={12} class="shrink-0" />
                  <span>Showing {submodules.length} submodules. More exist in this repository.</span>
                </p>
              {/if}

              {#if submodulesError}
                <div class="gp-notice" data-tone="danger" role="alert">
                  <AlertTriangle size={14} class="shrink-0" />
                  <span>{submodulesError}</span>
                </div>
              {:else if !submodulesLoaded}
                <Skeleton variant="text" count={3} height="3rem" />
              {:else if submodules.length === 0}
                <EmptyState
                  icon={Package}
                  title="No submodules configured"
                  hint="Add a nested Git repository above to track it as a submodule."
                  compact
                />
              {:else}
                <ul class="flex flex-col gap-2">
                  {#each submodules as sub (sub.path)}
                    {@const removeKey = `sub-remove-${sub.path}`}
                    {@const deinitKey = `sub-deinit-${sub.path}`}
                    <li class="rounded-xl border border-edgeSoft p-3 flex flex-col gap-2">
                      <div class="flex flex-wrap items-center justify-between gap-2">
                        <div class="flex flex-wrap items-center gap-2 min-w-0">
                          <span class="font-mono font-semibold text-textPrimary">{sub.path}</span>
                          <span
                            class="gp-chip"
                            data-tone={needsAttention(sub) ? "warn" : "ok"}
                            data-kind="label"
                          >
                            {submoduleStateLabel(sub.state)}
                          </span>
                          {#if sub.oid}
                            <span class="font-mono text-micro text-textMuted">{sub.oid.slice(0, 7)}</span>
                          {/if}
                        </div>
                        <div class="flex flex-wrap items-center gap-1.5">
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            disabled={subBusy !== null || activeTask !== null}
                            onclick={() =>
                              void runSubmoduleChange(`sub-update-${sub.path}`, {
                                kind: "update",
                                path: sub.path,
                                recursive: true,
                                remote: false,
                              })}
                          >
                            <span>Update</span>
                          </button>
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            disabled={subBusy !== null || activeTask !== null}
                            onclick={() =>
                              void runSubmoduleChange(`sub-remote-${sub.path}`, {
                                kind: "update",
                                path: sub.path,
                                recursive: true,
                                remote: true,
                              })}
                          >
                            <span>Update remote</span>
                          </button>
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            disabled={subBusy !== null || activeTask !== null}
                            onclick={() =>
                              void runSubmoduleChange(deinitKey, {
                                kind: "deinit",
                                path: sub.path,
                                force: false,
                              })}
                          >
                            <span>{armedSubmodule?.key === deinitKey ? "Confirm deinit" : "Deinit"}</span>
                          </button>
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            data-variant="danger"
                            disabled={subBusy !== null || activeTask !== null}
                            onclick={() =>
                              void runSubmoduleChange(removeKey, {
                                kind: "remove",
                                path: sub.path,
                                force: false,
                              })}
                          >
                            <Trash2 size={11} />
                            <span>{armedSubmodule?.key === removeKey ? "Confirm remove" : "Remove"}</span>
                          </button>
                        </div>
                      </div>

                      {#if sub.url}
                        <p class="font-mono text-micro text-textMuted truncate">{sub.url}</p>
                      {/if}

                      {#if armedSubmodule?.key === removeKey || armedSubmodule?.key === deinitKey}
                        <div class="gp-notice" data-tone="warn">
                          <AlertTriangle size={13} class="shrink-0" />
                          <span class="flex-1">{submoduleChangeConsequence(armedSubmodule.change)}</span>
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            data-variant="ghost"
                            onclick={() => (armedSubmodule = null)}
                          >
                            Cancel
                          </button>
                        </div>
                      {/if}
                    </li>
                  {/each}
                </ul>
              {/if}
            </section>
          {:else}
            <!-- Commit Signing Tab -->
            <section class="gp-card rounded-2xl p-4 flex flex-col gap-4">
              <header class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-2">
                  <KeyRound size={15} class="text-accent shrink-0" />
                  <h2 class="font-semibold text-textPrimary">Commit Signing Configuration</h2>
                </div>
                <span
                  class="gp-chip"
                  data-tone={signingConfig?.enabled ? "ok" : "warn"}
                  data-kind="label"
                >
                  {signingConfig?.enabled ? "Active" : "Off"}
                </span>
              </header>

              {#if signingError}
                <div class="gp-notice" data-tone="danger" role="alert">
                  <AlertTriangle size={14} class="shrink-0" />
                  <span>{signingError}</span>
                </div>
              {/if}

              {#if signingLoading && !signingConfig}
                <Skeleton variant="text" count={4} height="2.25rem" />
              {:else}
                <!-- Scope & format controls -->
                <div class="grid grid-cols-1 @xl:grid-cols-2 gap-4">
                  <div class="flex flex-col gap-1.5 min-w-0">
                    <span class="gp-label">Configuration scope</span>
                    <div class="flex flex-wrap items-center gap-1.5">
                      <button
                        type="button"
                        class="gp-btn flex-1 justify-center whitespace-nowrap"
                        data-size="sm"
                        data-variant={editScope === "repo" ? "primary" : "ghost"}
                        onclick={() => switchSigningScope("repo")}
                      >
                        Repository
                      </button>
                      <button
                        type="button"
                        class="gp-btn flex-1 justify-center whitespace-nowrap"
                        data-size="sm"
                        data-variant={editScope === "global" ? "primary" : "ghost"}
                        onclick={() => switchSigningScope("global")}
                      >
                        Global
                      </button>
                    </div>
                  </div>

                  <div class="flex flex-col gap-1.5 min-w-0">
                    <span class="gp-label">Signing format</span>
                    <div class="flex flex-wrap items-center gap-1.5">
                      <button
                        type="button"
                        class="gp-btn flex-1 justify-center whitespace-nowrap"
                        data-size="sm"
                        data-variant={editFormat === "openpgp" ? "primary" : "ghost"}
                        onclick={() => (editFormat = "openpgp")}
                      >
                        GPG
                      </button>
                      <button
                        type="button"
                        class="gp-btn flex-1 justify-center whitespace-nowrap"
                        data-size="sm"
                        data-variant={editFormat === "ssh" ? "primary" : "ghost"}
                        onclick={() => (editFormat = "ssh")}
                      >
                        SSH
                      </button>
                    </div>
                  </div>
                </div>

                <!-- Discovered key selector -->
                <div class="flex flex-col gap-1.5">
                  <label class="gp-label" for="signing-key-select">
                    Discovered {signingFormatLabel(editFormat)} keys
                  </label>
                  <select
                    id="signing-key-select"
                    class="gp-select"
                    value={matchingKeys.some((k) => k.key_id === editSigningKey) ? editSigningKey : ""}
                    onchange={(e) => {
                      const val = e.currentTarget.value;
                      if (val) editSigningKey = val;
                    }}
                  >
                    <option value="">
                      {matchingKeys.length > 0
                        ? `Select a local ${signingFormatLabel(editFormat)} key…`
                        : `No local ${signingFormatLabel(editFormat)} keys discovered`}
                    </option>
                    {#each matchingKeys as key (key.key_id)}
                      <option value={key.key_id}>
                        {key.label} ({key.detail})
                      </option>
                    {/each}
                  </select>
                </div>

                <!-- Explicit signing key value -->
                <div class="flex flex-col gap-1.5">
                  <label class="gp-label" for="signing-key-input">Signing key value</label>
                  <input
                    id="signing-key-input"
                    type="text"
                    class="gp-field font-mono"
                    placeholder={editFormat === "ssh"
                      ? "Path to public key (~/.ssh/signing-key.pub) or key::ssh-ed25519 …"
                      : "GPG key fingerprint or ID"}
                    bind:value={editSigningKey}
                  />
                  <p class="text-micro text-textMuted">
                    Stored in Git config only. Private keys and passphrases are never read or saved by Waylode.
                  </p>
                </div>

                <div class="flex flex-wrap items-center justify-between gap-3">
                  <Checkbox
                    label="Sign commits by default"
                    checked={editEnabled}
                    onchange={(next) => (editEnabled = next)}
                  />
                  <div class="flex items-center gap-2">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={signingBusy !== null}
                      onclick={() => void handleTestSigning()}
                    >
                      {#if signingBusy === "test"}
                        <Loader2 size={12} class="animate-spin" />
                      {:else}
                        <Search size={12} />
                      {/if}
                      <span>Test signing</span>
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="primary"
                      disabled={signingBusy !== null}
                      onclick={() => void saveSigningConfig()}
                    >
                      {#if signingBusy === "save"}
                        <Loader2 size={12} class="animate-spin" />
                      {:else}
                        <ShieldCheck size={12} />
                      {/if}
                      <span>Save configuration</span>
                    </button>
                  </div>
                </div>

                {#if keyInventory && keyInventory.warnings.length > 0}
                  <div class="gp-notice" data-tone="warn">
                    <AlertTriangle size={13} class="shrink-0" />
                    <div class="flex flex-col gap-0.5">
                      {#each keyInventory.warnings as warning (warning)}
                        <span>{warning}</span>
                      {/each}
                    </div>
                  </div>
                {/if}

                {#if signingReadiness}
                  <div
                    class="gp-notice flex-col items-start gap-1.5"
                    data-tone={signingReadiness.ready ? "ok" : "warn"}
                    role="status"
                  >
                    <div class="flex items-center gap-1.5 font-medium text-textPrimary">
                      {#if signingReadiness.ready}
                        <CheckCircle2 size={14} class="shrink-0" />
                      {:else}
                        <ShieldAlert size={14} class="shrink-0" />
                      {/if}
                      <span>{signingReadiness.summary}</span>
                    </div>
                    <ul class="flex flex-col gap-0.5 pl-5 list-disc text-micro text-textSecondary">
                      {#each signingReadiness.checks as check (check)}
                        <li>{check}</li>
                      {/each}
                    </ul>
                  </div>
                {/if}
              {/if}
            </section>
          {/if}
        </div>

        <!-- Right-hand Signing & Submodules Quick Status Inspector -->
        <aside class="gp-card rounded-2xl p-4 flex flex-col gap-4" aria-label="Signing and submodules quick status">
          <!-- Commit Signing Quick Status -->
          <div class="flex flex-col gap-3">
            <header class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-2">
                <ShieldCheck size={14} class="text-accent shrink-0" />
                <h2 class="font-semibold text-textPrimary">Commit signing</h2>
              </div>
              <span
                class="gp-chip"
                data-tone={signingConfig?.enabled ? "ok" : "warn"}
                data-kind="label"
              >
                {signingConfig?.enabled ? "Active" : "Off"}
              </span>
            </header>

            <div class="flex items-center gap-1.5">
              <button
                type="button"
                class="gp-btn flex-1 justify-center"
                data-size="sm"
                data-variant={editFormat === "openpgp" ? "primary" : "ghost"}
                onclick={() => (editFormat = "openpgp")}
              >
                GPG
              </button>
              <button
                type="button"
                class="gp-btn flex-1 justify-center"
                data-size="sm"
                data-variant={editFormat === "ssh" ? "primary" : "ghost"}
                onclick={() => (editFormat = "ssh")}
              >
                SSH
              </button>
            </div>

            <div class="flex flex-col gap-1">
              <label class="text-micro text-textMuted" for="quick-signing-key">Signing key</label>
              <select
                id="quick-signing-key"
                class="gp-select"
                value={matchingKeys.some((k) => k.key_id === editSigningKey) ? editSigningKey : ""}
                onchange={(e) => {
                  const val = e.currentTarget.value;
                  if (val) {
                    editSigningKey = val;
                    void saveSigningConfig({ signingKey: val });
                  }
                }}
              >
                <option value="">
                  {editSigningKey ? editSigningKey : "Select signing key…"}
                </option>
                {#each matchingKeys as key (key.key_id)}
                  <option value={key.key_id}>{key.label}</option>
                {/each}
              </select>
            </div>

            <div class="flex items-center justify-between gap-2">
              <Checkbox
                label="Sign commits by default"
                checked={editEnabled}
                onchange={(next) => {
                  editEnabled = next;
                  void saveSigningConfig({ enabled: next });
                }}
              />
            </div>

            <button
              type="button"
              class="gp-btn w-full justify-center"
              data-size="sm"
              disabled={signingBusy !== null}
              onclick={() => void handleTestSigning()}
            >
              {#if signingBusy === "test"}
                <Loader2 size={12} class="animate-spin" />
              {:else}
                <ShieldCheck size={12} />
              {/if}
              <span>Test signing</span>
            </button>

            {#if signingReadiness}
              <p class="text-micro {signingReadiness.ready ? 'text-textSecondary' : 'text-warn'}">
                {signingReadiness.summary}
              </p>
            {/if}
          </div>

          <!-- Submodules Quick Status -->
          <div class="flex flex-col gap-2.5 pt-1">
            <header class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-2">
                <Package size={14} class="text-accent shrink-0" />
                <h2 class="font-semibold text-textPrimary">Submodules</h2>
              </div>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-variant="ghost"
                onclick={() => selectSection("submodules")}
              >
                Manage
              </button>
            </header>

            {#if !submodulesLoaded}
              <Skeleton variant="text" count={2} height="2rem" />
            {:else if submodules.length === 0}
              <p class="text-micro text-textMuted">No submodules in this repository.</p>
            {:else}
              <ul class="flex flex-col gap-1.5">
                {#each submodules.slice(0, 5) as sub (sub.path)}
                  <li class="rounded-xl border border-edgeSoft px-2.5 py-2 flex items-center justify-between gap-2">
                    <div class="min-w-0">
                      <div class="font-mono text-textPrimary truncate">{sub.path}</div>
                      <div class="font-mono text-micro text-textMuted truncate">
                        {sub.oid ? sub.oid.slice(0, 7) : "uninitialized"}
                      </div>
                    </div>
                    <span
                      class="gp-chip shrink-0"
                      data-tone={needsAttention(sub) ? "warn" : "ok"}
                      data-kind="label"
                    >
                      {submoduleStateLabel(sub.state)}
                    </span>
                  </li>
                {/each}
              </ul>
            {/if}
          </div>
        </aside>
      </div>
    {/if}
  </div>
</div>
