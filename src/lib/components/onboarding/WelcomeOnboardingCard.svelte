<script lang="ts">
  /**
   * First-run guided onboarding card shown on the welcome screen when no recent
   * repositories exist. Scans external IDE/tool configs read-only on demand via
   * `cmd_workspace_import_preview`, groups discovered repositories by parent
   * directory, and lets the user approve a parent folder through a single Rust
   * native OS confirmation (`cmd_grant_trusted_folder`).
   */
  import {
    Check,
    Download,
    FolderGit2,
    FolderOpen,
    RefreshCw,
    Search,
    ShieldCheck,
    X,
  } from "@lucide/svelte";
  import Logo from "../Logo.svelte";
  import { invoke } from "../../ipc/invoke";
  import {
    previewWorkspaceImport,
    type WorkspaceImportPreview,
  } from "../../settings/platformOps";
  import {
    FOLDER_NOT_CONFIRMED,
    refusedFolderMessage,
    type FolderPreview,
  } from "../../repos/trustedFolders";
  import { describeError } from "../../ui/copy/describeFailure";
  import {
    groupDiscoveredReposByParent,
    type ParentRepoGroup,
  } from "./welcomeOnboarding";

  type WizardStep = "discover" | "trust" | "ready";

  interface FolderTrustState {
    loading: boolean;
    granting: boolean;
    preview: FolderPreview | null;
    note: string | null;
    error: string | null;
  }

  let {
    onOpenRepo,
    onPickRepo,
    onCloneRepo,
    onDismiss,
  }: {
    onOpenRepo: (path: string) => void | Promise<unknown>;
    onPickRepo: () => void | Promise<unknown>;
    onCloneRepo: () => void;
    onDismiss: () => void;
  } = $props();

  let step = $state<WizardStep>("discover");
  let scanning = $state(false);
  let scanError = $state<string | null>(null);
  let preview = $state<WorkspaceImportPreview | null>(null);
  let folderStates = $state<Record<string, FolderTrustState>>({});

  let groups = $derived<ParentRepoGroup[]>(
    preview ? groupDiscoveredReposByParent(preview.repositories) : [],
  );
  let missingCount = $derived(
    preview ? preview.repositories.filter((repo) => !repo.exists).length : 0,
  );
  let trustedGroupCount = $derived(
    groups.filter((group) => folderStates[group.parentDir]?.preview?.trusted).length,
  );

  async function inspectParentFolders(nextGroups: readonly ParentRepoGroup[]) {
    const initial: Record<string, FolderTrustState> = {};
    for (const group of nextGroups) {
      initial[group.parentDir] = {
        loading: true,
        granting: false,
        preview: null,
        note: null,
        error: null,
      };
    }
    folderStates = initial;

    await Promise.all(
      nextGroups.map(async (group) => {
        try {
          const inspected = await invoke<FolderPreview>("cmd_inspect_trusted_folder", {
            path: group.parentDir,
          });
          folderStates = {
            ...folderStates,
            [group.parentDir]: {
              loading: false,
              granting: false,
              preview: inspected,
              note: null,
              error: null,
            },
          };
        } catch (err) {
          folderStates = {
            ...folderStates,
            [group.parentDir]: {
              loading: false,
              granting: false,
              preview: null,
              note: null,
              error: describeError(err, "trusted folders"),
            },
          };
        }
      }),
    );
  }

  async function runScan() {
    if (scanning) return;
    scanning = true;
    scanError = null;
    try {
      const result = await previewWorkspaceImport();
      preview = result;
      const nextGroups = groupDiscoveredReposByParent(result.repositories);
      step = "trust";
      if (nextGroups.length > 0) {
        await inspectParentFolders(nextGroups);
      }
    } catch (err) {
      scanError = describeError(err, "workspace discovery");
    } finally {
      scanning = false;
    }
  }

  async function trustParentFolder(parentDir: string) {
    const current = folderStates[parentDir];
    if (!current || current.granting || !current.preview || current.preview.refused || current.preview.trusted) {
      return;
    }
    folderStates = {
      ...folderStates,
      [parentDir]: { ...current, granting: true, note: null, error: null },
    };
    try {
      const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
        path: current.preview.path,
        expectedIdentity: current.preview.identity,
      });
      if (granted) {
        folderStates = {
          ...folderStates,
          [parentDir]: {
            ...current,
            granting: false,
            preview: { ...current.preview, trusted: true },
            note: `Trusted ${current.preview.path}. Repositories inside open with full trust.`,
            error: null,
          },
        };
      } else {
        folderStates = {
          ...folderStates,
          [parentDir]: {
            ...current,
            granting: false,
            note: FOLDER_NOT_CONFIRMED,
            error: null,
          },
        };
      }
    } catch (err) {
      folderStates = {
        ...folderStates,
        [parentDir]: {
          ...current,
          granting: false,
          note: null,
          error: describeError(err, "trusted folders"),
        },
      };
    }
  }
</script>

<div
  class="gp-welcome-card gp-glass gp-view max-w-xl w-full flex flex-col space-y-5 relative"
  data-testid="welcome-onboarding-card"
  data-step={step}
>
  <div class="flex items-start justify-between gap-3">
    <div class="flex items-center gap-3 text-left">
      <Logo size={44} variant="badge" animated />
      <div>
        <h1 class="text-lg font-semibold text-textPrimary">Welcome to Waylode</h1>
        <p class="text-xs text-textMuted mt-0.5">
          High-performance, native Git client built with Rust &amp; Svelte
        </p>
      </div>
    </div>
    <button
      type="button"
      class="gp-btn shrink-0"
      data-size="sm"
      onclick={onDismiss}
      data-testid="onboarding-dismiss-btn"
      title="Skip guided setup and open folders manually"
    >
      <X size={13} />
      <span>Skip</span>
    </button>
  </div>

  <!-- Step indicator -->
  <div class="flex items-center gap-2 text-micro text-textMuted" aria-label="Onboarding progress">
    <span class="gp-chip" data-tone={step === "discover" ? "accent" : "neutral"}>1. Discover</span>
    <span aria-hidden="true">→</span>
    <span class="gp-chip" data-tone={step === "trust" ? "accent" : "neutral"}>2. Trust folders</span>
    <span aria-hidden="true">→</span>
    <span class="gp-chip" data-tone={step === "ready" ? "accent" : "neutral"}>3. Start working</span>
  </div>

  {#if scanError}
    <div class="gp-notice text-meta text-left" data-tone="danger" role="alert">
      {scanError}
    </div>
  {/if}

  {#if step === "discover"}
    <div class="gp-card p-4 text-left space-y-3 bg-surface/60">
      <div class="space-y-1">
        <h2 class="text-sm font-semibold text-textPrimary">Find your existing repositories</h2>
        <p class="text-xs text-textMuted">
          Scan VS Code, Cursor, GitKraken, Claude Code, and Codex read-only to group your
          repositories by parent folder. Approving a parent folder once avoids repeated trust
          prompts when opening or cloning repositories.
        </p>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <button
          type="button"
          class="gp-btn-primary"
          disabled={scanning}
          onclick={() => void runScan()}
          data-testid="onboarding-scan-btn"
        >
          {#if scanning}
            <RefreshCw size={14} class="animate-spin" />
            <span>Scanning…</span>
          {:else}
            <Search size={14} />
            <span>Scan for repositories</span>
          {/if}
        </button>
        <button type="button" class="gp-btn" onclick={() => void onPickRepo()}>
          <FolderOpen size={14} />
          <span>Open repository</span>
        </button>
        <button type="button" class="gp-btn" onclick={onCloneRepo}>
          <Download size={14} />
          <span>Clone repository</span>
        </button>
      </div>
    </div>
  {:else if step === "trust"}
    <div class="text-left space-y-3">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <div>
          <h2 class="text-sm font-semibold text-textPrimary">
            {groups.length > 0
              ? `Discovered ${groups.reduce((sum, g) => sum + g.repos.length, 0)} repositories in ${groups.length} ${groups.length === 1 ? "folder" : "folders"}`
              : "No existing repositories discovered"}
          </h2>
          <p class="text-micro text-textMuted mt-0.5">
            {#if groups.length > 0}
              Trust a parent folder through one OS confirmation dialog to enable terminals, agents,
              and clones inside it.
            {:else}
              Open an existing folder or clone a repository to get started.
            {/if}
          </p>
        </div>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={scanning}
          onclick={() => void runScan()}
          data-testid="onboarding-rescan-btn"
        >
          <RefreshCw size={12} class={scanning ? "animate-spin" : ""} />
          <span>Rescan</span>
        </button>
      </div>

      {#if preview && preview.warnings.length > 0}
        <div class="gp-notice text-micro" data-tone="warn">
          {preview.warnings.join(" · ")}
        </div>
      {/if}

      {#if groups.length === 0}
        <div class="gp-card p-4 bg-surface/60 flex flex-wrap gap-2">
          <button type="button" class="gp-btn-primary" onclick={() => void onPickRepo()}>
            <FolderOpen size={14} />
            <span>Open repository</span>
          </button>
          <button type="button" class="gp-btn" onclick={onCloneRepo}>
            <Download size={14} />
            <span>Clone repository</span>
          </button>
        </div>
      {:else}
        <div class="space-y-2.5 max-h-72 overflow-y-auto pr-1" data-testid="onboarding-folder-groups">
          {#each groups as group (group.parentDir)}
            {@const state = folderStates[group.parentDir]}
            <div class="gp-card p-3 bg-surface/70 space-y-2" data-testid="onboarding-folder-group">
              <div class="flex items-start justify-between gap-2">
                <div class="min-w-0">
                  <div class="flex items-center gap-1.5 flex-wrap">
                    <span class="text-xs font-semibold text-textPrimary truncate">
                      {group.parentLabel}
                    </span>
                    <span class="gp-chip" data-tone="neutral">
                      {group.repos.length} {group.repos.length === 1 ? "repository" : "repositories"}
                    </span>
                    {#if state?.preview?.trusted}
                      <span class="gp-chip" data-tone="success" data-testid="onboarding-folder-trusted">
                        <Check size={11} />
                        <span>Trusted</span>
                      </span>
                    {/if}
                  </div>
                  <div class="text-micro text-textMuted font-mono truncate">{group.parentDir}</div>
                </div>

                {#if state?.preview && !state.preview.trusted && !state.preview.refused}
                  <button
                    type="button"
                    class="gp-btn-primary shrink-0"
                    data-size="sm"
                    disabled={state.granting}
                    onclick={() => void trustParentFolder(group.parentDir)}
                    data-testid="onboarding-trust-folder-btn"
                  >
                    <ShieldCheck size={13} />
                    <span>{state.granting ? "Confirming…" : "Trust folder"}</span>
                  </button>
                {/if}
              </div>

              {#if state?.preview?.refused}
                <p class="text-micro text-textMuted">
                  {refusedFolderMessage(state.preview.path, state.preview.refused)}
                </p>
              {/if}
              {#if state?.note}
                <p class="text-micro text-textMuted" role="status">{state.note}</p>
              {/if}
              {#if state?.error}
                <p class="text-micro text-danger" role="alert">{state.error}</p>
              {/if}

              <ul class="space-y-1">
                {#each group.repos as repo (repo.path)}
                  <li class="flex items-center justify-between gap-2 px-2 py-1 rounded-lg bg-background/60">
                    <div class="min-w-0 flex items-center gap-1.5">
                      <FolderGit2 size={12} class="text-accent shrink-0" />
                      <span class="text-xs text-textPrimary truncate">{repo.name}</span>
                      {#each repo.sources as source (source)}
                        <span class="gp-chip" data-tone="neutral">{source}</span>
                      {/each}
                    </div>
                    <button
                      type="button"
                      class="gp-btn shrink-0"
                      data-size="sm"
                      onclick={() => void onOpenRepo(repo.path)}
                      data-testid="onboarding-open-repo-btn"
                    >
                      Open
                    </button>
                  </li>
                {/each}
              </ul>
            </div>
          {/each}
        </div>

        {#if missingCount > 0}
          <p class="text-micro text-textMuted">
            {missingCount} missing {missingCount === 1 ? "repository" : "repositories"} skipped.
          </p>
        {/if}

        <div class="flex items-center justify-between gap-2 pt-1">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => (step = "discover")}>
            Back
          </button>
          <button
            type="button"
            class="gp-btn-primary"
            data-size="sm"
            onclick={() => (step = "ready")}
            data-testid="onboarding-continue-btn"
          >
            Continue
          </button>
        </div>
      {/if}
    </div>
  {:else}
    <div class="gp-card p-4 text-left space-y-3 bg-surface/60">
      <div class="space-y-1">
        <h2 class="text-sm font-semibold text-textPrimary">You're ready to work</h2>
        <p class="text-xs text-textMuted">
          {#if trustedGroupCount > 0}
            {trustedGroupCount} {trustedGroupCount === 1 ? "folder is" : "folders are"} trusted.
            Repositories inside open with full terminal and Mavi access, and Clone defaults to your
            trusted folder.
          {:else}
            Open a repository or clone one into a workspace folder to start working.
          {/if}
        </p>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        {#if groups[0]?.repos[0]}
          <button
            type="button"
            class="gp-btn-primary"
            onclick={() => void onOpenRepo(groups[0].repos[0].path)}
            data-testid="onboarding-open-first-btn"
          >
            <FolderGit2 size={14} />
            <span>Open {groups[0].repos[0].name}</span>
          </button>
        {/if}
        <button type="button" class="gp-btn" onclick={onCloneRepo}>
          <Download size={14} />
          <span>Clone repository</span>
        </button>
        <button type="button" class="gp-btn" onclick={() => void onPickRepo()}>
          <FolderOpen size={14} />
          <span>Open another folder</span>
        </button>
      </div>
      <div>
        <button type="button" class="gp-btn" data-size="sm" onclick={() => (step = "trust")}>
          Back to discovered folders
        </button>
      </div>
    </div>
  {/if}
</div>
