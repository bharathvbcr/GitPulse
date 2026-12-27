<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import Rocket from "@lucide/svelte/icons/rocket";
  import Tag from "@lucide/svelte/icons/tag";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { shownFindings, type ShownFindings } from "../ipc/invoke";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { verdictLabel } from "../stores/harnessStore";
  import { toastStore } from "../stores/toastStore";
  import { formatReleaseDate, releaseTagSuggestion, type ReleaseInfo } from "../ops/model";
  import type { WorkflowRunInfo } from "../github/types";
  import { untrack } from "svelte";
  import Checkbox from "./Checkbox.svelte";

  /**
   * "Push release tag…" for the Remote pane's Releases block: an annotated
   * SemVer tag pushed through Manvi, which is what starts the release workflow.
   * The release list itself stays the pane's own; this takes the releases and
   * runs it already read, to say what the last release was and what the
   * workflow has been doing, and asks the pane to re-read once a tag is out.
   */
  let {
    releases,
    runs,
    onPublished,
  }: {
    releases: ReleaseInfo[];
    runs: WorkflowRunInfo[];
    /** A tag was pushed; the pane re-reads GitHub so the release and its run show up. */
    onPublished: (message: string) => void;
  } = $props();

  const RECENT_RUNS = 3;

  let open = $state(false);
  let publishing = $state(false);
  let releaseTag = $state("");
  let releaseMessage = $state("");
  let releaseConfirmed = $state(false);
  let signTag = $state(false);
  let signingKey = $state("");
  /** Once the person types a tag, a later tag-list refresh must not replace it. */
  let tagEdited = $state(false);
  /** Once the person types a message, the tag no longer rewrites it. */
  let messageEdited = $state(false);
  let error = $state<string | null>(null);
  /** The error is the secret scan refusing the tag's push, which a person may publish past. */
  let secretScanShown = $state<ShownFindings | null>(null);

  const repoTags = $derived($repoStore.tags);
  const suggestion = $derived(releaseTagSuggestion(repoTags.map((tag) => tag.name)));
  const latest = $derived(releases.find((release) => release.is_latest) ?? releases[0] ?? null);
  const recentRuns = $derived(runs.slice(0, RECENT_RUNS));
  const uncommitted = $derived($repoStore.statuses.length);
  const canPush = $derived(releaseConfirmed && releaseTag.trim() !== "" && !publishing);

  $effect(() => {
    // A suggestion that arrives after the form opened fills the field only
    // while the field is still the one the form opened with.
    const next = suggestion;
    untrack(() => {
      if (!tagEdited) {
        releaseTag = next;
        if (!messageEdited) releaseMessage = `Release ${next}`;
      }
    });
  });

  $effect(() => {
    void $currentRepoPath;
    untrack(() => {
      open = false;
      releaseConfirmed = false;
      signTag = false;
      signingKey = "";
      tagEdited = false;
      messageEdited = false;
      error = null;
      secretScanShown = null;
    });
  });

  function runState(run: WorkflowRunInfo): string {
    return run.conclusion || run.status || "unknown";
  }

  function editTag(value: string) {
    releaseTag = value;
    tagEdited = true;
    // A message the person has not written follows the tag. Decided by the
    // edit, not by matching the message text.
    if (!messageEdited) releaseMessage = `Release ${value.trim()}`;
  }

  /**
   * `shown` only from the "Publish anyway" button under a
   * `secret_scan_blocked` refusal: the person has read what the scan found
   * (or could not read) in the commits the tag sends, and publishes past that
   * and nothing found since.
   */
  async function publishRelease(shown: ShownFindings | null = null) {
    if (!canPush) return;
    const repo = $repoStore.currentPath;
    const tag = releaseTag.trim();
    publishing = true;
    error = null;
    secretScanShown = null;
    try {
      const outcome = signTag
        ? await repoStore.publishRelease(tag, releaseMessage.trim() || `Release ${tag}`, shown, {
            sign: true,
            signingKey: signingKey.trim() || undefined,
          })
        : await repoStore.publishRelease(tag, releaseMessage.trim() || `Release ${tag}`, shown);
      if ($repoStore.currentPath !== repo) {
        // The push ran in the repository it was asked for; the reader moved on.
        // A pushed tag is not undone by switching tabs, so say what happened
        // rather than dropping it with this pane's state.
        if (outcome.ok) toastStore.success(`Pushed ${outcome.output?.tag ?? tag} in ${repo}.`);
        else toastStore.error(`Couldn't push ${tag} in ${repo}. ${outcome.error ?? ""}`.trim());
        return;
      }
      if (!outcome.ok) {
        error = outcome.error ?? "Couldn't publish the release.";
        secretScanShown = shownFindings(outcome.cause);
        return;
      }
      releaseConfirmed = false;
      signTag = false;
      signingKey = "";
      open = false;
      tagEdited = false;
      messageEdited = false;
      onPublished(
        `Pushed ${outcome.output?.tag ?? tag} to ${outcome.output?.remote ?? "the remote"}${outcome.policy ? ` — ${verdictLabel(outcome.policy)}` : ""}; the release workflow can now build the app.`,
      );
    } catch (cause) {
      if ($repoStore.currentPath === repo) {
        const copy = describeFailure({ verb: "publish", object: "the release" }, cause);
        error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
      }
    } finally {
      publishing = false;
    }
  }
</script>

<div class="mt-3 space-y-2" data-testid="release-publish">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <p class="min-w-0 text-meta text-textMuted">
      {#if latest}
        Latest release <span class="font-mono text-textPrimary">{latest.tag_name}</span>{#if latest.published_at || latest.created_at}, {formatReleaseDate(latest.published_at || latest.created_at)}{/if}.
      {:else}
        No release has been published yet.
      {/if}
    </p>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      aria-expanded={open}
      onclick={() => (open = !open)}
    >
      <Tag size={13} /> Push release tag…
    </button>
  </div>

  {#if recentRuns.length > 0}
    <div class="text-meta text-textMuted">
      <div class="mb-1">Recent workflow activity</div>
      <div class="space-y-1">
        {#each recentRuns as run (run.id)}
          <div class="flex items-center justify-between gap-2">
            <span class="min-w-0 truncate">{run.title || run.name}</span>
            <span class="gp-chip" data-tone="neutral" data-kind="label">{runState(run)}</span>
          </div>
        {/each}
      </div>
    </div>
  {/if}

  {#if open}
    <div class="gp-card space-y-2 p-3">
      <p class="text-meta text-textMuted">
        On <span class="font-mono">{$repoStore.currentBranch ?? "no branch"}</span>, default branch
        <span class="font-mono">{$repoStore.defaultBranch ?? "unknown"}</span>,
        {uncommitted === 0 ? "no uncommitted files" : `${uncommitted} uncommitted file${uncommitted === 1 ? "" : "s"}`}.
      </p>
      <input
        class="gp-field w-full font-mono"
        placeholder="v1.2.3"
        aria-label="Release tag"
        value={releaseTag}
        oninput={(event) => editTag(event.currentTarget.value)}
      />
      <input class="gp-field w-full" maxlength="4096" placeholder="Release message" aria-label="Release message" bind:value={releaseMessage} oninput={() => (messageEdited = true)} />
      <div class="rounded-lg bg-surfaceHover p-2 space-y-2">
        <Checkbox
          checked={signTag}
          onchange={(next) => (signTag = next)}
          label="Sign tag"
          description="Sign the release tag with Git's configured GPG or SSH key."
        />
        {#if signTag}
          <input
            class="gp-field w-full font-mono"
            placeholder="Signing key ID or path (optional)"
            aria-label="Signing key"
            bind:value={signingKey}
          />
        {/if}
      </div>
      <div class="rounded-lg bg-surfaceHover p-2">
        <Checkbox
          checked={releaseConfirmed}
          onchange={(next) => (releaseConfirmed = next)}
          label="I confirm the working tree is ready."
          description="Waylode will still require a clean, fully synchronized default branch and will refuse duplicate remote tags."
        />
      </div>
      {#if error}
        <div class="gp-notice" data-tone="danger" role="alert" data-secret-scan-blocked={secretScanShown !== null || undefined}>
          <AlertTriangle size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
          <span class="min-w-0 flex-1 {secretScanShown ? 'whitespace-pre-wrap font-mono text-micro' : ''}">{error}</span>
        </div>
        {#if secretScanShown}
          <button
            type="button"
            class="gp-btn w-full justify-center"
            data-size="sm"
            data-variant="danger"
            title="Push the tag without the secret scan's approval. Anything credential-shaped in the commits it sends becomes public history."
            onclick={() => void publishRelease(secretScanShown)}
            disabled={!canPush}
          >
            Publish anyway
          </button>
        {/if}
      {/if}
      <button type="button" class="gp-btn w-full justify-center" data-variant="primary" onclick={() => void publishRelease()} disabled={!canPush}>
        {#if publishing}<LoaderCircle size={14} class="animate-spin" />{:else}<Rocket size={14} />{/if} Push release tag
      </button>
    </div>
  {/if}
</div>
