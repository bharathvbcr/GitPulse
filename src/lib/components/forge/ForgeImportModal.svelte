<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { ExternalLink, GitPullRequest, MessageSquarePlus, RefreshCw, X } from "@lucide/svelte";
  import {
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    loadForgeContext,
    postForgeNote,
    type ForgeKind,
    type ForgeNoteReceipt,
    type ForgeRepoRef,
  } from "../../forge/client";
  import type { GitHubContext } from "../../github/types";
  import { currentRepoPath } from "../../stores/repoStore";
  import { LAYERS } from "../../ui/layers";
  import { trapFocus } from "../../ui/focusTrap";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import { formatError } from "../../ui/formatError";
  import { openExternal } from "../../desktop/openExternal";

  let {
    isOpen = false,
    initialTab = "forge",
    onClose,
  }: {
    isOpen?: boolean;
    initialTab?: "forge";
    onClose?: () => void;
  } = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  // Forge state (GitLab / Bitbucket / GitHub PR & pipeline context)
  let discovered = $state<ForgeRepoRef | null>(null);
  let manualKind = $state<ForgeKind>("git_lab");
  let manualHost = $state("gitlab.com");
  let manualFullPath = $state("");
  let forgeContext = $state<GitHubContext | null>(null);
  let selectedPrNumber = $state<number | null>(null);
  let noteBody = $state("");
  let lastReceipt = $state<ForgeNoteReceipt | null>(null);

  $effect(() => {
    if (isOpen && initialTab === "forge" && $currentRepoPath && !discovered) {
      void handleDiscover();
    }
  });

  function currentForgeRef(): ForgeRepoRef | null {
    if (manualFullPath.trim()) {
      const parts = manualFullPath.trim().split("/").filter(Boolean);
      const name = parts.at(-1) ?? manualFullPath.trim();
      const owner = parts.slice(0, -1).join("/") || name;
      return {
        kind: manualKind,
        host: manualHost.trim() || (manualKind === "bitbucket" ? "bitbucket.org" : "gitlab.com"),
        owner,
        name,
        full_path: manualFullPath.trim(),
      };
    }
    return discovered;
  }

  async function handleDiscover() {
    const repo = $currentRepoPath;
    if (!repo) return;
    busy = true;
    error = null;
    try {
      const found = await discoverForgeRemote(repo);
      discovered = found;
      if (found) {
        manualKind = found.kind;
        manualHost = found.host;
        manualFullPath = found.full_path;
        if (found.kind !== "git_hub") {
          forgeContext = await loadForgeContext(found);
          selectedPrNumber = forgeContext.pull_requests[0]?.number ?? null;
        }
      }
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleLoadForge() {
    const ref = currentForgeRef();
    if (!ref) {
      error = "Enter a GitLab or Bitbucket repository path (e.g. group/repo).";
      return;
    }
    busy = true;
    error = null;
    notice = null;
    try {
      forgeContext = await loadForgeContext(ref);
      selectedPrNumber = forgeContext.pull_requests[0]?.number ?? null;
      notice = `Loaded ${forgeContext.pull_requests.length} ${forgePrNoun(ref.kind)}(s) and ${forgeContext.workflow_runs.length} pipeline(s) from ${forgeKindLabel(ref.kind)}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handlePostNote(event: SubmitEvent) {
    event.preventDefault();
    const ref = currentForgeRef();
    if (!ref || selectedPrNumber === null || !noteBody.trim()) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const receipt = await postForgeNote(ref, selectedPrNumber, noteBody.trim());
      lastReceipt = receipt;
      noteBody = "";
      notice = `Posted note #${receipt.id} on ${forgePrNoun(ref.kind)} !${selectedPrNumber}.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

{#if isOpen}
  <div
    class="gp-scrim bg-black/50 flex items-center justify-center p-4 gp-gpu"
    style:z-index={LAYERS.MODAL}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
  >
    <div
      use:trapFocus
      role="dialog"
      aria-modal="true"
      aria-labelledby="forge-import-modal-title"
      class="gp-card w-full max-w-3xl max-h-[85vh] flex flex-col bg-surface shadow-float overflow-hidden"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      data-testid="forge-import-modal"
    >
      <header class="flex items-center justify-between gap-2 px-4 py-3 bg-background/40">
        <div class="flex items-center gap-2">
          <GitPullRequest size={15} class="text-accent" />
          <h2 id="forge-import-modal-title" class="text-sm font-semibold text-textPrimary">
            Multi-Forge (GitLab &amp; Bitbucket)
          </h2>
        </div>
        <button type="button" class="gp-icon-btn" aria-label="Close" onclick={onClose}>
          <X size={14} />
        </button>
      </header>

      <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-3">
        {#if error}
          <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
        {/if}
        {#if notice}
          <div class="gp-notice text-meta" data-tone="ok" role="status">{notice}</div>
        {/if}

        <div class="gp-card p-3 bg-background/60 flex flex-col gap-2">
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <span class="gp-label">Forge target</span>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={!$currentRepoPath || busy}
              onclick={() => void handleDiscover()}
              data-testid="forge-discover-btn"
            >
              <RefreshCw size={11} class={busy ? "animate-spin" : ""} />
              <span>Detect from repository</span>
            </button>
          </div>
          <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
            <select class="gp-select" bind:value={manualKind} aria-label="Forge kind">
              <option value="git_lab">GitLab</option>
              <option value="bitbucket">Bitbucket</option>
              <option value="git_hub">GitHub</option>
            </select>
            <input type="text" class="gp-field" placeholder="Host (gitlab.com)" bind:value={manualHost} aria-label="Forge host" />
            <input type="text" class="gp-field" placeholder="owner/repo" bind:value={manualFullPath} aria-label="Forge repository path" />
          </div>
          <div class="flex justify-end">
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={busy}
              onclick={() => void handleLoadForge()}
              data-testid="forge-load-btn"
            >
              Load MRs &amp; Pipelines
            </button>
          </div>
        </div>

        {#if forgeContext}
          <div class="flex flex-col gap-3" data-testid="forge-context-view">
            <div class="text-meta text-textMuted">
              {forgeContext.owner}/{forgeContext.repo} · {forgeContext.pull_requests.length} open · {forgeContext.issues.length} issue(s) · {forgeContext.workflow_runs.length} pipeline(s)
            </div>

            {#if forgeContext.pull_requests.length > 0}
              <ul class="flex flex-col gap-1.5">
                {#each forgeContext.pull_requests as pr (pr.number)}
                  <li class="gp-card p-2.5 flex items-center justify-between gap-2 bg-background/40">
                    <button
                      type="button"
                      class="text-left min-w-0 flex-1"
                      onclick={() => (selectedPrNumber = pr.number)}
                    >
                      <div class="text-xs font-medium text-textPrimary truncate">
                        !{pr.number} {pr.title}
                      </div>
                      <div class="text-micro text-textMuted font-mono truncate">
                        {pr.head_ref} → {pr.base_ref} · {pr.state} · CI: {pr.ci_status || "unknown"}
                      </div>
                    </button>
                    {#if pr.url}
                      <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open MR in browser" onclick={() => void openExternal(pr.url)}>
                        <ExternalLink size={12} />
                      </button>
                    {/if}
                  </li>
                {/each}
              </ul>
            {/if}

            <form class="gp-card p-3 bg-background/60 flex flex-col gap-2" onsubmit={handlePostNote}>
              <div class="gp-label">Post review note on {forgePrNoun(manualKind)} {selectedPrNumber !== null ? `!${selectedPrNumber}` : "(select one above)"}</div>
              <textarea
                class="gp-field-multi min-h-20"
                placeholder="Write a review note…"
                bind:value={noteBody}
                aria-label="Review note body"
              ></textarea>
              <div class="flex items-center justify-between gap-2">
                {#if lastReceipt}
                  <span class="text-micro text-textMuted">Last note #{lastReceipt.id} posted.</span>
                {:else}
                  <span></span>
                {/if}
                <button
                  type="submit"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={busy || selectedPrNumber === null || !noteBody.trim()}
                  data-testid="forge-post-note-btn"
                >
                  <MessageSquarePlus size={11} />
                  <span>Post note</span>
                </button>
              </div>
            </form>
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}
