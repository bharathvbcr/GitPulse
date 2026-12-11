<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * Opens a pull request or merge request from the current branch through the
   * unified forge policy gate (`confirmAndRunPrAction` -> `cmd_forge_pr_action`).
   *
   * When the branch is unpushed, offers an explicit push-before-create step
   * through `repoStore.push` (which runs secret scanning and records its own
   * harness verdict) rather than pushing implicitly.
   */
  import { invoke } from "../../ipc/invoke";
  import { repoStore } from "../../stores/repoStore";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { verdictLabel } from "../../stores/harnessStore";
  import { confirmAndRunPrAction } from "../../github/prActions";
  import { capabilitiesForForge, type ForgeCapabilities } from "../../github/types";
  import { forgePrNoun, type ForgeKind, type ForgeRepoRef } from "../../forge/client";

  let {
    repoPath,
    slug,
    headBranch,
    defaultBase,
    forgeKind = "git_hub",
    forgeOverride = null,
    capabilities,
    onCreated,
    onCancel,
  }: {
    repoPath: string;
    slug: string;
    /** Null when HEAD is detached: there is nothing to open a PR from. */
    headBranch: string | null;
    defaultBase: string;
    forgeKind?: ForgeKind;
    forgeOverride?: ForgeRepoRef | null;
    capabilities?: ForgeCapabilities;
    onCreated: (message: string) => void;
    onCancel: () => void;
  } = $props();

  const caps = $derived(capabilities ?? capabilitiesForForge(forgeKind));
  const noun = $derived(forgePrNoun(forgeKind));
  const nounLower = $derived(noun.toLowerCase());
  const nounSentence = $derived(forgeKind === "git_lab" ? "Merge request" : "Pull request");

  let title = $state("");
  let body = $state("");
  let reviewersInput = $state("");
  let labelsInput = $state("");
  // Seeded once from the repository's default branch; the reader owns it after.
  let base = $state((() => defaultBase)());
  let draft = $state(false);
  let pushFirst = $state(true);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let bodyTouched = false;

  const headBranchInfo = $derived(
    headBranch
      ? ($repoStore.branches.find((b) => !b.is_remote && b.name === headBranch) ?? null)
      : null,
  );
  const headUnpushed = $derived(
    headBranchInfo ? !headBranchInfo.upstream || headBranchInfo.ahead_count > 0 : false,
  );

  $effect(() => {
    const repo = repoPath;
    const kind = forgeKind;
    if (!repo) return;
    let cancelled = false;
    const candidates =
      kind === "git_lab"
        ? [
            ".gitlab/merge_request_templates/Default.md",
            ".github/pull_request_template.md",
            ".github/PULL_REQUEST_TEMPLATE.md",
            "PULL_REQUEST_TEMPLATE.md",
          ]
        : [
            ".github/pull_request_template.md",
            ".github/PULL_REQUEST_TEMPLATE.md",
            ".gitlab/merge_request_templates/Default.md",
            "PULL_REQUEST_TEMPLATE.md",
          ];
    void (async () => {
      for (const filePath of candidates) {
        if (cancelled || bodyTouched || body.trim().length > 0) return;
        try {
          const content = await invoke<string>("cmd_get_file_content", {
            repoPath: repo,
            filePath,
            commitId: null,
          });
          if (!cancelled && !bodyTouched && body.trim().length === 0 && content.trim().length > 0) {
            body = content;
            return;
          }
        } catch {
          // Template file absent; try next candidate.
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  });

  function parseCsv(raw: string): string[] {
    return raw
      .split(",")
      .map((s) => s.trim())
      .filter((s) => s.length > 0);
  }

  const ready = $derived(
    !!headBranch &&
      title.trim().length > 0 &&
      base.trim().length > 0 &&
      base.trim() !== headBranch,
  );

  async function submit() {
    if (!ready || busy || !headBranch) return;
    busy = true;
    error = null;
    try {
      if (headUnpushed && pushFirst) {
        const pushed = await repoStore.push(undefined, headBranch, false);
        if (!pushed.ok) {
          throw pushed.cause ?? new Error(pushed.error ?? `Failed to push ${headBranch}.`);
        }
      }
      const reviewers = caps.supports_reviewers ? parseCsv(reviewersInput) : [];
      const labels = caps.supports_labels ? parseCsv(labelsInput) : [];
      const result = await confirmAndRunPrAction(
        repoPath,
        {
          kind: "create",
          title,
          body,
          base: base.trim(),
          draft: caps.supports_draft ? draft : false,
          ...(reviewers.length > 0 ? { reviewers } : {}),
          ...(labels.length > 0 ? { labels } : {}),
        },
        slug,
        { headBranch, forgeKind, forgeOverride },
      );
      if (!result) return;
      onCreated(
        `${result.output || `${noun} opened.`}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`,
      );
    } catch (err) {
      const copy = describeFailure({ verb: "open", object: `the ${nounLower}` }, err);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      busy = false;
    }
  }
</script>

<form
  data-pr-create
  class="mb-3 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-2"
  onsubmit={(event) => {
    event.preventDefault();
    void submit();
  }}
>
  {#if !headBranch}
    <div class="text-warn">HEAD is detached. Check out a branch to open a {nounLower} from it.</div>
  {:else}
    <div class="text-meta text-textMuted font-mono">
      {headBranch} →
      <input
        class="gp-field inline-block w-40 text-meta!"
        data-size="sm"
        aria-label="Base branch"
        bind:value={base}
        disabled={busy}
      />
    </div>
    <input
      class="gp-field w-full"
      placeholder="Title"
      aria-label="{nounSentence} title"
      bind:value={title}
      disabled={busy}
    />
    <textarea
      class="gp-field-multi w-full min-h-20 font-sans"
      placeholder="Description"
      aria-label="{nounSentence} description"
      bind:value={body}
      oninput={() => (bodyTouched = true)}
      disabled={busy}
    ></textarea>
    {#if caps.supports_reviewers || caps.supports_labels}
      <div class="grid grid-cols-1 @md:grid-cols-2 gap-2">
        {#if caps.supports_reviewers}
          <input
            class="gp-field w-full text-meta!"
            data-size="sm"
            placeholder="Reviewers (comma-separated)"
            aria-label="Reviewers"
            bind:value={reviewersInput}
            disabled={busy}
          />
        {/if}
        {#if caps.supports_labels}
          <input
            class="gp-field w-full text-meta!"
            data-size="sm"
            placeholder="Labels (comma-separated)"
            aria-label="Labels"
            bind:value={labelsInput}
            disabled={busy}
          />
        {/if}
      </div>
    {/if}
    <div class="flex flex-wrap items-center gap-3">
      {#if caps.supports_draft}
        <label class="flex items-center gap-1.5 text-meta text-textMuted">
          <Checkbox
            ariaLabel="Draft"
            checked={draft}
            disabled={busy}
            onchange={(next) => (draft = next)}
          />
          draft
        </label>
      {/if}
      {#if headUnpushed}
        <label class="flex items-center gap-1.5 text-meta text-textMuted">
          <Checkbox
            ariaLabel="Push branch before creating"
            checked={pushFirst}
            disabled={busy}
            onchange={(next) => (pushFirst = next)}
          />
          push branch first
        </label>
      {/if}
      <span class="flex-1"></span>
      <button type="button" class="gp-btn" data-size="sm" onclick={onCancel} disabled={busy}>Cancel</button>
      <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={!ready || busy}>
        Open {nounLower}…
      </button>
    </div>
  {/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
</form>
