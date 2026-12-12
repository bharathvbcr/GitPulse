<script lang="ts">
  /**
   * Slim worktree action bar rendered below `MaviPane`'s header for local
   * worktree threads on a named branch. Shows the branch chip, latest GitHub
   * Actions CI status pill, and inline Commit, Create PR, and two-click Land
   * controls.
   */
  import {
    CheckCircle2,
    CircleX,
    ExternalLink,
    GitBranch,
    GitCommitHorizontal,
    GitMerge,
    GitPullRequest,
    LoaderCircle,
    TriangleAlert,
    X,
  } from "@lucide/svelte";
  import { openExternal } from "../../desktop/openExternal";
  import { toastStore } from "../../stores/toastStore";
  import {
    commitMaviWorktree,
    createMaviPullRequest,
    deriveMaviWorktreeControls,
    landMaviWorktree,
    type MaviBranchCiState,
    type MaviWorktreeState,
  } from "../../mavi/worktreeActions";

  let {
    worktree,
    ci,
    threadTitle,
    landConfirm = $bindable(false),
    onRefresh,
  }: {
    worktree: MaviWorktreeState;
    ci: MaviBranchCiState;
    threadTitle: string;
    landConfirm?: boolean;
    onRefresh: () => void | Promise<void>;
  } = $props();

  let activeForm = $state<"commit" | "pr" | null>(null);
  let commitMessage = $state("");
  let prTitle = $state("");
  let prBase = $state("");
  let busy = $state<"commit" | "pr" | "land" | null>(null);
  let actionError = $state<string | null>(null);

  let controls = $derived(deriveMaviWorktreeControls(worktree, ci));

  // Reset confirmation and errors when switching to a different worktree/branch.
  let lastRoot: string | null = null;
  $effect(() => {
    const key = `${worktree.root}:${worktree.branch}:${worktree.dirtyFiles}`;
    if (key === lastRoot) return;
    lastRoot = key;
    landConfirm = false;
    actionError = null;
    if (activeForm === "pr" && controls.hasUncommittedChanges) {
      activeForm = null;
    }
  });

  export function openCommitForm() {
    landConfirm = false;
    actionError = null;
    if (!commitMessage.trim()) {
      commitMessage = threadTitle;
    }
    activeForm = "commit";
  }

  export function openPrForm() {
    if (controls.hasUncommittedChanges) return;
    landConfirm = false;
    actionError = null;
    prTitle = prTitle.trim() || threadTitle;
    prBase = prBase.trim() || worktree.targetBranch || "main";
    activeForm = "pr";
  }

  function closeForm() {
    activeForm = null;
    actionError = null;
  }

  async function submitCommit() {
    if (busy) return;
    busy = "commit";
    actionError = null;
    try {
      await commitMaviWorktree(worktree.root, commitMessage);
      commitMessage = "";
      activeForm = null;
      toastStore.success(`Committed changes on ${worktree.branch}.`);
      await onRefresh();
    } catch (err) {
      actionError = err instanceof Error ? err.message : String(err);
    } finally {
      busy = null;
    }
  }

  async function submitPr() {
    if (busy) return;
    busy = "pr";
    actionError = null;
    try {
      const result = await createMaviPullRequest(worktree.root, worktree.branch, {
        title: prTitle,
        body: "",
        base: prBase || worktree.targetBranch || "main",
      });
      activeForm = null;
      const out = result.output.trim();
      toastStore.success(out ? `Created pull request: ${out}` : `Created pull request for ${worktree.branch}.`);
      await onRefresh();
    } catch (err) {
      actionError = err instanceof Error ? err.message : String(err);
    } finally {
      busy = null;
    }
  }

  export async function triggerLand() {
    if (busy || !controls.canLand) return;
    if (!landConfirm) {
      landConfirm = true;
      activeForm = null;
      actionError = null;
      return;
    }
    landConfirm = false;
    busy = "land";
    actionError = null;
    try {
      const res = await landMaviWorktree(worktree);
      if (!res) return;
      const outcome = res.outcomes[0];
      if (outcome?.ok) {
        toastStore.success(`Landed ${worktree.branch} into ${res.target_branch}.`);
      } else {
        const reason = outcome?.error || outcome?.held_reason || "Landing did not complete.";
        actionError = reason;
        toastStore.warning(`Could not land ${worktree.branch}: ${reason}`);
      }
      await onRefresh();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      actionError = msg;
      toastStore.error(`Land failed: ${msg}`);
    } finally {
      busy = null;
    }
  }

  function ciTone(outcome: string): string {
    if (outcome === "passed") return "ok";
    if (outcome === "failed") return "danger";
    if (outcome === "in_flight") return "accent";
    if (outcome === "needs_person") return "warn";
    return "neutral";
  }

  function openCiRun(url: string) {
    if (!url) return;
    void openExternal(url);
  }
</script>

<div class="mavi-wt-bar" data-testid="mavi-worktree-bar">
  <div class="mavi-wt-row flex flex-wrap items-center justify-between gap-x-2 gap-y-1.5 min-w-0">
    <div class="flex items-center gap-1.5 min-w-0 flex-wrap">
      <span
        class="gp-chip font-mono min-w-0 max-w-[180px] truncate"
        data-tone="neutral"
        data-testid="mavi-wt-branch"
        title={worktree.branch}
      >
        <GitBranch size={11} class="shrink-0" aria-hidden="true" />
        <span class="truncate">{worktree.branch}</span>
      </span>

      {#if controls.showCiPill && ci.summary}
        {@const summary = ci.summary}
        <button
          type="button"
          class="gp-chip shrink-0 cursor-pointer whitespace-nowrap"
          data-tone={ciTone(summary.outcome)}
          data-testid="mavi-wt-ci"
          title={`Open ${summary.workflowName} workflow run on GitHub`}
          onclick={() => openCiRun(summary.url)}
        >
          {#if summary.outcome === "passed"}
            <CheckCircle2 size={11} class="shrink-0" aria-hidden="true" />
          {:else if summary.outcome === "failed"}
            <CircleX size={11} class="shrink-0" aria-hidden="true" />
          {:else if summary.outcome === "in_flight"}
            <LoaderCircle size={11} class="shrink-0 animate-spin" aria-hidden="true" />
          {:else if summary.outcome === "needs_person"}
            <TriangleAlert size={11} class="shrink-0" aria-hidden="true" />
          {/if}
          <span>{summary.label}</span>
          <ExternalLink size={10} class="shrink-0 opacity-75" aria-hidden="true" />
        </button>
      {/if}

      {#if controls.showCommitPrompt}
        <span class="text-micro text-warn truncate" data-testid="mavi-wt-dirty-prompt">
          {worktree.dirtyFiles} uncommitted {worktree.dirtyFiles === 1 ? "file" : "files"} — commit before landing
        </span>
      {/if}
    </div>

    <div class="flex items-center gap-1.5 shrink-0 ml-auto">
      <button
        type="button"
        class="gp-btn"
        data-variant={activeForm === "commit" ? "secondary" : "ghost"}
        data-size="sm"
        data-testid="mavi-wt-commit-btn"
        disabled={busy !== null}
        onclick={() => (activeForm === "commit" ? closeForm() : openCommitForm())}
      >
        <GitCommitHorizontal size={11} aria-hidden="true" />
        <span>Commit</span>
      </button>

      {#if controls.showPrAction}
        <button
          type="button"
          class="gp-btn"
          data-variant={activeForm === "pr" ? "secondary" : "ghost"}
          data-size="sm"
          data-testid="mavi-wt-pr-btn"
          disabled={busy !== null || controls.hasUncommittedChanges}
          title={controls.hasUncommittedChanges
            ? "Commit uncommitted changes before creating a pull request"
            : `Create pull request from ${worktree.branch}`}
          onclick={() => (activeForm === "pr" ? closeForm() : openPrForm())}
        >
          <GitPullRequest size={11} aria-hidden="true" />
          <span>Create PR</span>
        </button>
      {/if}

      {#if controls.canLand}
        <button
          type="button"
          class="gp-btn"
          data-variant={landConfirm ? "danger" : "primary"}
          data-size="sm"
          data-testid="mavi-wt-land-btn"
          disabled={busy !== null}
          title={landConfirm ? `Click again to squash-land ${worktree.branch} into ${worktree.targetBranch}` : `Land ${worktree.branch} into ${worktree.targetBranch}`}
          onclick={() => void triggerLand()}
        >
          {#if busy === "land"}
            <LoaderCircle size={11} class="animate-spin" aria-hidden="true" />
          {:else}
            <GitMerge size={11} aria-hidden="true" />
          {/if}
          <span>{landConfirm ? `Confirm land into ${worktree.targetBranch}` : "Land"}</span>
        </button>
      {/if}
    </div>
  </div>

  {#if activeForm === "commit"}
    <form
      class="mavi-wt-form flex items-center gap-1.5"
      data-testid="mavi-wt-commit-form"
      onsubmit={(e) => {
        e.preventDefault();
        void submitCommit();
      }}
    >
      <input
        type="text"
        class="mavi-wt-input flex-1 min-w-0 text-xs"
        placeholder="Commit message…"
        aria-label="Commit message"
        bind:value={commitMessage}
        disabled={busy !== null}
      />
      <button
        type="submit"
        class="gp-btn shrink-0"
        data-variant="primary"
        data-size="sm"
        disabled={busy !== null || !commitMessage.trim()}
      >
        {busy === "commit" ? "Committing…" : "Commit changes"}
      </button>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Cancel commit"
        onclick={closeForm}
      >
        <X size={12} aria-hidden="true" />
      </button>
    </form>
  {:else if activeForm === "pr"}
    <form
      class="mavi-wt-form flex items-center gap-1.5"
      data-testid="mavi-wt-pr-form"
      onsubmit={(e) => {
        e.preventDefault();
        void submitPr();
      }}
    >
      <input
        type="text"
        class="mavi-wt-input flex-1 min-w-0 text-xs"
        placeholder="Pull request title…"
        aria-label="Pull request title"
        bind:value={prTitle}
        disabled={busy !== null}
      />
      <input
        type="text"
        class="mavi-wt-input w-24 shrink-0 text-xs font-mono"
        placeholder="main"
        aria-label="Base branch"
        bind:value={prBase}
        disabled={busy !== null}
      />
      <button
        type="submit"
        class="gp-btn shrink-0"
        data-variant="primary"
        data-size="sm"
        disabled={busy !== null || !prTitle.trim()}
      >
        {busy === "pr" ? "Creating…" : "Push & create PR"}
      </button>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        aria-label="Cancel pull request"
        onclick={closeForm}
      >
        <X size={12} aria-hidden="true" />
      </button>
    </form>
  {/if}

  {#if actionError}
    <p class="mavi-wt-error text-micro text-danger" role="alert" data-testid="mavi-wt-error">{actionError}</p>
  {/if}
</div>

<style>
  .mavi-wt-bar {
    padding: 6px 14px 6px 10px;
    border-bottom: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.55);
  }
  .mavi-wt-row {
    min-height: 26px;
  }
  .mavi-wt-form {
    margin-top: 6px;
  }
  .mavi-wt-input {
    height: 26px;
    padding: 0 8px;
    border-radius: var(--gp-r-control);
    border: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface-elevated));
    color: rgb(var(--c-text-primary));
  }
  .mavi-wt-input:focus {
    outline: none;
    border-color: rgb(var(--c-accent));
  }
  .mavi-wt-error {
    margin-top: 4px;
  }
</style>
