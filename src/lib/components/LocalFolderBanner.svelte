<script lang="ts">
  import { FolderOpen, GitBranchPlus, ShieldCheck } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { askConfirm } from "../stores/modalStore";
  import { displayName } from "../repos/paths";

  let trusting = $state(false);
  let initializing = $state(false);

  const trusted = $derived($repoStore.folderTrusted);

  async function handleTrust() {
    const targetPath = $currentRepoPath;
    if (!targetPath || trusting) return;
    trusting = true;
    try {
      await repoStore.trustLocalFolder(targetPath);
    } finally {
      trusting = false;
    }
  }

  async function handleInitGit() {
    const targetPath = $currentRepoPath;
    if (!targetPath || initializing) return;
    const targetName = displayName(targetPath);
    const confirmed = await askConfirm({
      title: "Initialize Git Repository?",
      message: `Initialize a new Git repository inside "${targetName}"? This creates a .git directory in ${targetPath} and unlocks Git views for this tab.`,
      confirmLabel: "Initialize Git repository",
      cancelLabel: "Cancel",
    });
    if (!confirmed) return;
    initializing = true;
    try {
      await repoStore.promoteLocalFolderToGit(targetPath);
    } finally {
      initializing = false;
    }
  }
</script>

<div
  class="flex items-center justify-between gap-3 px-3 py-1.5 bg-surface text-xs shrink-0"
  data-testid="local-folder-banner"
  role="region"
  aria-label="Plain folder workspace status"
>
  <div class="flex items-center gap-2 min-w-0">
    <FolderOpen size={14} class="text-accent shrink-0" aria-hidden="true" />
    <span class="font-medium text-textPrimary shrink-0">
      {trusted ? "Plain folder · Trusted" : "Plain folder · Read-only"}
    </span>
    <span class="text-textMuted truncate">
      {trusted
        ? "Files, terminals, live watcher, and Mavi are active. Initialize Git anytime to enable Git views."
        : "Trust this folder to edit files, run terminals, watch live changes, or start Mavi."}
    </span>
  </div>

  <div class="flex items-center gap-2 shrink-0">
    {#if !trusted}
      <button
        type="button"
        class="gp-btn-primary"
        data-size="sm"
        data-testid="local-folder-trust-btn"
        disabled={trusting}
        onclick={() => void handleTrust()}
      >
        <ShieldCheck size={12} aria-hidden="true" />
        <span>{trusting ? "Trusting…" : "Trust folder"}</span>
      </button>
    {/if}

    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      data-testid="local-folder-init-git-btn"
      disabled={initializing}
      onclick={() => void handleInitGit()}
    >
      <GitBranchPlus size={12} aria-hidden="true" />
      <span>{initializing ? "Initializing…" : "Initialize Git repository"}</span>
    </button>
  </div>
</div>
