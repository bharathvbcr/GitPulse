<script lang="ts">
  /**
   * Welcome discovery hub: promotes bounded local folder scanning, IDE workspace
   * import, multi-repository opening, and upfront native-confirmed folder trust
   * directly to the welcome screen.
   *
   * Never scans the filesystem automatically on mount — every scan requires an
   * explicit user click, keeping startup free of macOS TCC prompts and Git calls.
   */
  import {
    FolderGit2,
    FolderSearch,
    Import,
    RefreshCw,
    ShieldCheck,
    Sparkles,
  } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import { repoStore } from "../stores/repoStore";
  import { describeError } from "../ui/copy/describeFailure";
  import {
    canTrustFolder,
    discoverLocalRepos,
    groupReposByParentFolder,
    inspectParentFolders,
    openSelectedRepos,
    truncationSummary,
    trustScopeBadge,
    type FolderInspectionState,
    type LocalRepoDiscoveryResult,
  } from "../repos/localDiscovery";
  import {
    FOLDER_NOT_CONFIRMED,
    refusedFolderMessage,
    type FolderPreview,
  } from "../repos/trustedFolders";
  import TrustedFoldersSetting from "./TrustedFoldersSetting.svelte";
  import Checkbox from "./Checkbox.svelte";

  let {
    onOpenImport,
    onExpandedChange,
  }: {
    onOpenImport: () => void;
    onExpandedChange?: (expanded: boolean) => void;
  } = $props();

  let scanning = $state(false);
  let scanError = $state<string | null>(null);
  let discovery = $state<LocalRepoDiscoveryResult | null>(null);
  let lastScanMode = $state<{ rootPath?: string; scanStandardRoots?: boolean } | null>(null);
  let folderInspections = $state<Record<string, FolderInspectionState>>({});
  let selectedPaths = $state<Set<string>>(new Set());
  let openingSelected = $state(false);
  let trustingFolder = $state<string | null>(null);
  let trustStatus = $state<{ text: string; failed: boolean } | null>(null);
  let trustedFoldersOpen = $state(false);
  let scanGeneration = 0;

  const groups = $derived(
    discovery ? groupReposByParentFolder(discovery.repositories) : [],
  );
  const truncationNotice = $derived(discovery ? truncationSummary(discovery) : null);
  const selectedCount = $derived(selectedPaths.size);
  const isExpanded = $derived(Boolean(discovery || trustedFoldersOpen || scanError));

  $effect(() => {
    onExpandedChange?.(isExpanded);
  });

  async function runDiscovery(mode: { rootPath?: string; scanStandardRoots?: boolean }) {
    const gen = ++scanGeneration;
    scanning = true;
    scanError = null;
    trustStatus = null;
    lastScanMode = mode;
    try {
      const result = await discoverLocalRepos(mode);
      if (gen !== scanGeneration) return;
      discovery = result;
      selectedPaths = new Set();
      const parentFolders = result.repositories.map((repo) => repo.parent_folder);
      const inspections =
        parentFolders.length > 0 ? await inspectParentFolders(parentFolders) : {};
      if (gen !== scanGeneration) return;
      folderInspections = inspections;
    } catch (cause: unknown) {
      if (gen !== scanGeneration) return;
      scanError = describeError(cause, "local repository scan");
    } finally {
      if (gen === scanGeneration) {
        scanning = false;
      }
    }
  }

  async function scanPickedFolder() {
    if (scanning) return;
    scanError = null;
    try {
      const picked = await invoke<string | null>("cmd_pick_folder");
      if (!picked) return;
      await runDiscovery({ rootPath: picked });
    } catch (cause: unknown) {
      scanError = describeError(cause, "local repository scan");
    }
  }

  async function scanStandardFolders() {
    if (scanning) return;
    await runDiscovery({ scanStandardRoots: true });
  }

  function toggleRepo(path: string) {
    const next = new Set(selectedPaths);
    if (next.has(path)) next.delete(path);
    else next.add(path);
    selectedPaths = next;
  }

  function selectAllRepos() {
    if (!discovery) return;
    selectedPaths = new Set(discovery.repositories.map((repo) => repo.path));
  }

  function clearSelection() {
    selectedPaths = new Set();
  }

  function clearResults() {
    scanGeneration += 1;
    scanning = false;
    discovery = null;
    lastScanMode = null;
    folderInspections = {};
    selectedPaths = new Set();
    scanError = null;
    trustStatus = null;
  }

  async function trustParentFolder(parentFolder: string, preview: FolderPreview) {
    if (trustingFolder) return;
    const gen = scanGeneration;
    trustingFolder = parentFolder;
    trustStatus = null;
    try {
      const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
        path: preview.path,
        expectedIdentity: preview.identity,
      });
      if (gen !== scanGeneration) return;
      if (!granted) {
        trustStatus = { text: FOLDER_NOT_CONFIRMED, failed: false };
        return;
      }
      trustStatus = { text: `Trusted ${preview.path}.`, failed: false };
      // Re-inspect and refresh discovery so repo trust badges reflect the new folder grant.
      const refreshed = await inspectParentFolders([parentFolder]);
      if (gen !== scanGeneration) return;
      folderInspections = { ...folderInspections, ...refreshed };
      if (lastScanMode) {
        const updated = await discoverLocalRepos(lastScanMode);
        if (gen !== scanGeneration) return;
        discovery = updated;
      }
    } catch (cause: unknown) {
      if (gen !== scanGeneration) return;
      trustStatus = { text: describeError(cause, "trusted folders"), failed: true };
    } finally {
      trustingFolder = null;
    }
  }

  async function handleOpenSelected() {
    if (openingSelected || selectedPaths.size === 0) return;
    openingSelected = true;
    scanError = null;
    try {
      const { opened, failed } = await openSelectedRepos([...selectedPaths], (path, extras) =>
        repoStore.openRepo(path, extras),
      );
      if (failed.length > 0) {
        const summary = failed.map((item) => `${item.path}: ${item.error}`).join(" · ");
        scanError =
          opened > 0
            ? `Opened ${opened} repository(ies); failed to open ${failed.length}: ${summary}`
            : `Failed to open ${failed.length} repository(ies): ${summary}`;
      }
    } finally {
      openingSelected = false;
    }
  }
</script>

<div class="w-full flex flex-col gap-3 text-left" data-testid="welcome-discovery-hub">
  <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
    <button
      type="button"
      class="gp-btn justify-center py-2!"
      disabled={scanning}
      onclick={() => void scanPickedFolder()}
      data-testid="welcome-scan-folder-btn"
    >
      <FolderSearch size={14} />
      <span>Scan a folder</span>
    </button>
    <button
      type="button"
      class="gp-btn justify-center py-2!"
      onclick={onOpenImport}
      data-testid="welcome-import-ide-btn"
    >
      <Import size={14} />
      <span>Import from IDE</span>
    </button>
    <button
      type="button"
      class="gp-btn justify-center py-2!"
      aria-expanded={trustedFoldersOpen}
      onclick={() => (trustedFoldersOpen = !trustedFoldersOpen)}
      data-testid="welcome-trusted-folders-btn"
    >
      <ShieldCheck size={14} />
      <span>Trusted folders</span>
    </button>
  </div>

  <div class="flex items-center justify-center">
    <button
      type="button"
      class="gp-btn"
      data-variant="ghost"
      data-size="sm"
      disabled={scanning}
      onclick={() => void scanStandardFolders()}
      data-testid="welcome-scan-standard-btn"
    >
      {#if scanning}
        <RefreshCw size={12} class="animate-spin" />
        <span>Scanning folders…</span>
      {:else}
        <Sparkles size={12} />
        <span>Scan common code folders (~/code, ~/dev, ~/src…)</span>
      {/if}
    </button>
  </div>

  {#if scanError}
    <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="welcome-scan-error">
      {scanError}
    </div>
  {/if}

  {#if trustStatus}
    <div
      class="gp-notice text-micro"
      data-tone={trustStatus.failed ? "danger" : "info"}
      role={trustStatus.failed ? "alert" : "status"}
      data-testid="welcome-trust-status"
    >
      {trustStatus.text}
    </div>
  {/if}

  {#if discovery}
    <div
      class="gp-card p-3 flex flex-col gap-2.5 bg-surface/80 border border-edge"
      data-testid="welcome-discovery-results"
    >
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <div class="min-w-0">
          <h2 class="gp-label">
            Discovered Repositories ({discovery.repositories.length})
          </h2>
          {#if discovery.scanned_roots.length > 0}
            <p class="text-micro text-textMuted font-mono truncate" title={discovery.scanned_roots.join(", ")}>
              {discovery.scanned_roots.join(" · ")}
            </p>
          {/if}
        </div>
        <div class="flex items-center gap-1.5">
          {#if discovery.repositories.length > 0}
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              onclick={selectAllRepos}
              data-testid="welcome-select-all-btn"
            >
              Select all
            </button>
            {#if selectedCount > 0}
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                onclick={clearSelection}
              >
                Clear
              </button>
            {/if}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={selectedCount === 0 || openingSelected}
              onclick={() => void handleOpenSelected()}
              data-testid="welcome-open-selected-btn"
            >
              {openingSelected ? "Opening…" : `Open selected (${selectedCount})`}
            </button>
          {/if}
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            onclick={clearResults}
          >
            Dismiss
          </button>
        </div>
      </div>

      {#if truncationNotice}
        <div class="gp-notice text-micro" data-tone="warn" role="status">
          {truncationNotice}
        </div>
      {/if}

      {#if discovery.warnings.length > 0}
        <div class="gp-notice text-micro" data-tone="warn" role="status">
          {discovery.warnings.join(" · ")}
        </div>
      {/if}

      {#if discovery.repositories.length === 0}
        <p class="text-meta text-textMuted">
          No Git repositories found in the scanned location.
        </p>
      {:else}
        <div class="flex flex-col gap-2.5 max-h-72 overflow-y-auto pr-0.5">
          {#each groups as group (group.parentFolder)}
            {@const inspection = folderInspections[group.parentFolder]}
            {@const preview = inspection?.status === "ready" ? inspection.preview : null}
            <section
              class="flex flex-col gap-1.5 rounded-lg border border-edge bg-background/50 p-2.5"
              data-testid="welcome-parent-group"
            >
              <div class="flex items-center justify-between gap-2 flex-wrap">
                <span
                  class="text-micro font-mono text-textMuted truncate flex-1"
                  title={group.parentFolder}
                >
                  {group.parentFolder}
                </span>
                {#if preview && canTrustFolder(preview)}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={trustingFolder !== null}
                    onclick={() => void trustParentFolder(group.parentFolder, preview)}
                    data-testid="trust-parent-folder-btn"
                  >
                    <ShieldCheck size={12} />
                    <span>{trustingFolder === group.parentFolder ? "Confirming…" : "Trust folder"}</span>
                  </button>
                {:else if preview?.trusted}
                  <span class="gp-chip" data-tone="ok" data-testid="parent-folder-trusted-badge">
                    Trusted folder
                  </span>
                {/if}
              </div>

              {#if preview?.refused}
                <p
                  class="text-micro text-textMuted"
                  data-testid="parent-folder-refusal"
                >
                  {refusedFolderMessage(preview.path, preview.refused)}
                </p>
              {:else if inspection?.status === "error"}
                <p class="text-micro text-textMuted">{inspection.error}</p>
              {/if}

              <ul class="flex flex-col gap-1">
                {#each group.repositories as repo (repo.path)}
                  {@const badge = trustScopeBadge(repo.trust_scope, repo.trust_error)}
                  {@const checked = selectedPaths.has(repo.path)}
                  <li
                    class="flex items-center justify-between gap-2 rounded-md bg-surface px-2.5 py-1.5 border border-edge"
                    data-testid="discovered-repo-row"
                  >
                    <div class="flex items-center gap-2 min-w-0 flex-1">
                      <Checkbox
                        checked={checked}
                        ariaLabel={`Select ${repo.name}`}
                        onchange={() => toggleRepo(repo.path)}
                      />
                      <FolderGit2 size={13} class="text-accent shrink-0" />
                      <span class="text-xs font-medium text-textPrimary truncate">{repo.name}</span>
                      <span class="gp-chip" data-tone={badge.tone} title={repo.trust_error ?? undefined}>
                        {badge.label}
                      </span>
                    </div>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => void repoStore.openRepo(repo.path)}
                    >
                      Open
                    </button>
                  </li>
                {/each}
              </ul>
            </section>
          {/each}
        </div>
      {/if}
    </div>
  {/if}

  {#if trustedFoldersOpen}
    <div
      class="gp-card p-3 bg-surface/80 border border-edge"
      data-testid="welcome-trusted-folders-panel"
    >
      <TrustedFoldersSetting active={trustedFoldersOpen} />
    </div>
  {/if}
</div>
