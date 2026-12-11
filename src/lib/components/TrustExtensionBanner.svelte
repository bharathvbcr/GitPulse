<script lang="ts">
  /**
   * The offer to widen a pre-repository approval to a repository's worktrees.
   *
   * Lives above the branch list rather than inside the worktrees panel, which
   * is where it started. The rows it is about are down there, and putting the
   * offer beside them read better — but the sidebar body is one scroller with
   * no height cap on the branch list, so on a repository with many branches
   * the banner sat below the fold and the refusal that sent people looking for
   * it named a control they could not see. Position beats adjacency here: this
   * is the one thing in the sidebar that explains why the rest is incomplete.
   *
   * It renders nothing at all unless the backend says extending would change
   * something, so the cost of being early in the document is a `{#if}` that is
   * false for every repository that has nothing to fix.
   */
  import { invoke } from "../ipc/invoke";
  import { AlertTriangle, ShieldCheck } from "@lucide/svelte";
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { folderOffer, type TrustPreview } from "../repos/repositoryTrust";
  import type { FolderPreview } from "../repos/trustedFolders";
  import { identityKey, isCaseInsensitiveFs } from "../repos/paths";
  import { announceTrustExtended, announceTrustGranted, trustGranted } from "../repos/trustExtension";
  import {
    INERT_BANNER_TEXT,
    trustInertParentFolder,
    trustInertRepository,
    trustNoticeKind,
    type TrustNoticeKind,
  } from "../repos/trustNotice";

  /**
   * Set when this repository was approved before the repository became the
   * unit of trust, so its siblings are refused and extending would change
   * that.
   */
  let notice = $state<TrustNoticeKind>("none");
  let parentFolder = $state<FolderPreview | null>(null);
  let folderGranting = $state(false);
  let inflight: AsyncGuard | null = null;

  $effect(() => {
    const repo = $currentRepoPath;
    untrack(() => {
      notice = "none";
      parentFolder = null;
      if (repo) void loadTrustScope(repo);
    });
    return () => inflight?.cancel();
  });

  // A grant made anywhere else (a launch, a retried mutation, a terminal's
  // Trust button) is not this component's own button, so it re-reads the notice
  // and brings back what the refusals had left out (the stash list, the
  // operation probe, the last fetch). Only when it was offering something: a
  // repository that was never gapped has nothing to fill in.
  let seenGrant = 0;
  $effect(() => {
    const granted = $trustGranted;
    untrack(() => {
      if (!granted || granted.count === seenGrant) return;
      seenGrant = granted.count;
      const repo = $currentRepoPath;
      if (!repo || identityKey(granted.path, { caseInsensitive: isCaseInsensitiveFs() }) !== identityKey(repo, { caseInsensitive: isCaseInsensitiveFs() })) return;
      const wasOffering = notice !== "none";
      void loadTrustScope(repo);
      if (wasOffering) void repoStore.hydrateFacet(repo, "all");
    });
  });

  /**
   * Asks how far this repository's approval reaches.
   *
   * Non-fatal, and for a stricter reason than most loads here: this decides
   * whether to *offer* something, never whether anything is allowed. An
   * inspection that could not run leaves the offer hidden — proposing a fix
   * for a condition we did not establish would be a guess wearing a button.
   */
  async function loadTrustScope(repo: string) {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    try {
      const preview = await invoke<TrustPreview>("cmd_repository_trust", { repoPath: repo });
      const nextNotice = trustNoticeKind(preview);
      const nextFolder =
        nextNotice === "inert" && !preview.always_ask ? await folderOffer(preview, invoke) : null;
      if (!guard.isLive()) return;
      notice = nextNotice;
      parentFolder = nextFolder;
    } catch {
      if (guard.isLive()) {
        notice = "none";
        parentFolder = null;
      }
    }
  }

  /** Asks for the approval an inert repository lacks, then brings back what its refusals had left out. */
  async function trustInert() {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    await trustInertRepository(repo, {
      trustRepo: (path) => repoStore.trustRepo(path),
      rehydrate: (path) => repoStore.hydrateFacet(path, "all"),
      inspect: (path) => invoke<TrustPreview>("cmd_repository_trust", { repoPath: path }),
    });
    if ($repoStore.currentPath === repo) await loadTrustScope(repo);
  }

  /** Grants trust to the eligible parent folder via native confirmation and refreshes trust state. */
  async function trustParentFolder() {
    const repo = $repoStore.currentPath;
    const folder = parentFolder;
    if (!repo || !folder || folderGranting) return;
    folderGranting = true;
    try {
      await trustInertParentFolder(repo, folder, {
        grantFolder: (path, expectedIdentity) =>
          invoke<boolean>("cmd_grant_trusted_folder", { path, expectedIdentity }),
        rehydrate: (path) => repoStore.hydrateFacet(path, "all"),
        inspect: (path) => invoke<TrustPreview>("cmd_repository_trust", { repoPath: path }),
        announceGranted: (path) => announceTrustGranted(path),
      });
    } finally {
      folderGranting = false;
    }
    if ($repoStore.currentPath === repo) await loadTrustScope(repo);
  }

  /** Offers the extension, then tells the rows below to fill themselves in. */
  async function extendTrust() {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    await repoStore.trustRepo(repo);
    // The dialog is awaited, so the tab can change under it; announcing then
    // would reload another repository's panel on this one's decision.
    if ($repoStore.currentPath !== repo) return;
    await loadTrustScope(repo);
    announceTrustExtended();
  }
</script>

{#if notice === "inert"}
  <div class="gp-notice" data-tone="info" data-testid="inert-trust-notice">
    <ShieldCheck size={11} class="shrink-0 mt-px" style="color: var(--gp-notice-ink)" />
    <div class="min-w-0 flex-1">
      <p class="text-meta leading-snug">{INERT_BANNER_TEXT}</p>
      <div class="flex flex-wrap items-center gap-1.5 mt-1">
        <button
          type="button"
          onclick={trustInert}
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
        >Trust this repository</button>
        {#if parentFolder}
          <button
            type="button"
            onclick={trustParentFolder}
            disabled={folderGranting}
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            title={`Trust all repositories in ${parentFolder.path}`}
            data-testid="inert-trust-parent-folder-btn"
          >Trust parent folder</button>
        {/if}
      </div>
    </div>
  </div>
{:else if notice === "extend"}
  <div class="gp-notice" data-tone="warn">
    <AlertTriangle size={11} class="shrink-0 mt-px" style="color: var(--gp-notice-ink)" />
    <div class="min-w-0 flex-1">
      <p class="text-meta leading-snug">
        This repository was approved before Waylode covered worktrees, so only its main
        checkout can be read. The others are left out of comparisons and collision checks.
      </p>
      <button
        type="button"
        onclick={extendTrust}
        class="gp-btn mt-1"
        data-variant="ghost"
        data-size="sm"
      >Extend trust to every worktree</button>
    </div>
  </div>
{/if}
