<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { compareRef } from "../../github/manviRefusal";
  import {
    defaultForgeCapabilities,
    forgePrNoun,
    type ForgeCapabilities,
    type ForgeKind,
  } from "../../forge/client";
  import type { GitHubRemoteOption } from "../../github/types";
  import Checkbox from "../Checkbox.svelte";
  import ManviReviewSection from "./ManviReviewSection.svelte";
  /**
   * Opens a pull request from the current branch with `gh pr create`.
   *
   * The backend always passes `--head`, so gh never pushes or forks. A branch
   * that tracks no existing remote branch is pushed here first (unless the
   * reader turns that off), through the store's own secret-scanned push and
   * only after the confirmation has said so. Sending goes through
   * `confirmAndRunPrAction`.
   */
  import { untrack } from "svelte";
  import { invoke } from "../../ipc/invoke";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { verdictLabel } from "../../stores/harnessStore";
  import { repoStore } from "../../stores/repoStore";
  import { askConfirm } from "../../stores/modalStore";
  import { confirmAndRunPrAction, readPushDestination } from "../../github/prActions";
  import { draftNotice as draftNoticeFor } from "../../github/prPresentation";
  import type {
    PrDraftSuggestion,
    PrPreflightReport,
    PrTemplateInfo,
  } from "../../github/types";
  import type { BranchInfo } from "../../branches/types";
  import type { PushDestination } from "../../repos/remotes";
  import {
    runPrTriage,
    triageRiskTone,
    type PrTriageReport,
  } from "../../stores/lappiStore";
  import {
    composerDraftStore,
    confirmDiscardDraft,
    prCreateDraftKey,
    type PullRequestCreateDraft,
  } from "../../stores/composerDraftStore";

  let {
    repoPath,
    repository,
    forgeKind = "git_hub",
    capabilities = undefined,
    headBranch,
    unpublished = false,
    remotes,
    defaultBase,
    onCreated,
    onCancel,
  }: {
    repoPath: string;
    /** The repository on screen, as `repositoryRef` names it. */
    repository: string;
    forgeKind?: ForgeKind;
    capabilities?: ForgeCapabilities;
    /** Null when HEAD is detached: user can still pick a local branch to open from. */
    headBranch: string | null;
    /** The head branch tracks no existing remote branch, so pushing it first is offered. */
    unpublished?: boolean;
    /** The repositories this checkout names, when more than one. */
    remotes?: GitHubRemoteOption[];
    defaultBase: string;
    onCreated: (message: string) => void;
    onCancel: () => void;
  } = $props();

  const effectiveCapabilities = $derived(capabilities ?? defaultForgeCapabilities(forgeKind));
  const isGitHub = $derived(forgeKind === "git_hub");
  const prNoun = $derived(forgePrNoun(forgeKind));
  const prNounLower = $derived(prNoun.toLowerCase());

  function parseCsvList(raw: string): string[] {
    return raw
      .split(",")
      .map((item) => item.trim())
      .filter((item) => item.length > 0);
  }

  const initialDraftKey = untrack(() => prCreateDraftKey(repoPath, headBranch));
  const initialDraft = composerDraftStore.get<PullRequestCreateDraft>(initialDraftKey);

  let title = $state(initialDraft?.title ?? "");
  let body = $state(initialDraft?.body ?? "");
  let head = $state(untrack(() => initialDraft?.head ?? headBranch ?? ""));
  // Seeded once from the saved draft or repository's default branch; the reader owns it after.
  let base = $state(untrack(() => initialDraft?.base ?? defaultBase));
  let draft = $state(initialDraft?.draft ?? false);
  let reviewersInput = $state(initialDraft?.reviewers?.join(", ") ?? "");
  let labelsInput = $state(initialDraft?.labels?.join(", ") ?? "");
  let assigneesInput = $state(initialDraft?.assignees?.join(", ") ?? "");
  // Off for a branch that is on GitHub already, only not tracked here.
  let pushFirst = $state(initialDraft?.pushIfMissing ?? true);

  let branches = $state<BranchInfo[]>([]);
  let branchesGuard: AsyncGuard | null = null;
  const localBranchNames = $derived(
    branches.filter((b) => !b.is_remote).map((b) => b.name),
  );
  const baseBranchNames = $derived.by(() => {
    const names = new Set<string>();
    if (defaultBase) names.add(defaultBase);
    for (const b of branches) {
      if (!b.is_remote) names.add(b.name);
      else {
        const short = b.name.replace(/^origin\//, "");
        if (short && short !== "HEAD") names.add(short);
      }
    }
    return [...names];
  });

  const effectiveHead = $derived(head.trim() || headBranch || "");
  const selectedBranchUnpublished = $derived.by(() => {
    if (!effectiveHead) return false;
    if (effectiveHead === (headBranch ?? "")) return unpublished;
    const match = branches.find((b) => !b.is_remote && b.name === effectiveHead);
    return match ? !match.upstream || match.is_gone : false;
  });
  const publishing = $derived(selectedBranchUnpublished && pushFirst);
  let busy = $state(false);
  let error = $state<string | null>(null);

  // Repository PR templates
  let templates = $state<PrTemplateInfo[]>([]);
  let selectedTemplatePath = $state("");
  let templatesGuard: AsyncGuard | null = null;
  let userEditedBody = $state(Boolean(initialDraft?.body));

  // Commit / AI draft fill
  let fillingCommits = $state(false);
  let generatingAi = $state(false);
  let draftNotice = $state<string | null>(null);
  const LATE_DRAFT_NOTICE = "The branch or the text changed while this was being drafted, so the draft was not used.";

  const headListId = "pr-create-head-branches";
  const baseListId = "pr-create-base-branches";

  $effect(() => {
    const repo = repoPath;
    if (!repo) {
      branches = [];
      return;
    }
    branchesGuard?.cancel();
    const guard = createAsyncGuard();
    branchesGuard = guard;
    void invoke<BranchInfo[]>("cmd_list_branches", { repoPath: repo })
      .then((list) => {
        if (guard.isLive()) branches = list;
      })
      .catch(() => {
        // Fallback to store branches if direct listing fails.
      });
    return () => guard.cancel();
  });

  $effect(() => {
    const repo = repoPath;
    if (!repo) {
      templates = [];
      selectedTemplatePath = "";
      return;
    }
    templatesGuard?.cancel();
    const guard = createAsyncGuard();
    templatesGuard = guard;
    void loadTemplates(repo, guard);
    return () => guard.cancel();
  });

  /** Reads the templates, and starts an empty description from the first one. */
  async function loadTemplates(repo: string, guard: AsyncGuard) {
    let found: PrTemplateInfo[] = [];
    try {
      found = await invoke<PrTemplateInfo[]>("cmd_github_pr_templates", { repoPath: repo });
    } catch {
      // Without templates the description starts empty.
    }
    if (!guard.isLive()) return;
    templates = found;
    if (found.length > 0 && !userEditedBody && body.trim() === "" && !composerDraftStore.has(draftKey)) {
      selectedTemplatePath = found[0].path;
      body = found[0].content;
    }
  }

  async function applyTemplate(path: string) {
    const chosen = templates.find((t) => t.path === path);
    if (!chosen) return;
    if (userEditedBody && body.trim().length > 0 && body !== chosen.content) {
      const ok = await askConfirm({
        title: "Replace pull request description?",
        message: `Loading template "${chosen.name}" will replace your current description text.`,
        confirmLabel: "Load template",
        destructive: false,
      });
      if (!ok) return;
    }
    selectedTemplatePath = chosen.path;
    body = chosen.content;
    userEditedBody = false;
  }

  async function confirmOverwriteDraft(actionLabel: string): Promise<boolean> {
    if (!userEditedBody && title.trim() === "") return true;
    return askConfirm({
      title: `${actionLabel}?`,
      message: "Your current pull request title and description will be replaced.",
      confirmLabel: "Replace draft",
      destructive: false,
    });
  }

  /**
   * What a draft is asked for: the branches, and the text it would replace.
   * The answer to a request belongs to this form only while the returned
   * check still holds. A template that loaded meanwhile is nobody's edit.
   */
  function captureDraftRequest(): () => boolean {
    const asked = { key: draftKey, head: effectiveHead, base: base.trim(), title, body, edited: userEditedBody };
    return () =>
      asked.key === draftKey &&
      asked.head === effectiveHead &&
      asked.base === base.trim() &&
      asked.title === title &&
      asked.edited === userEditedBody &&
      (asked.body === body || (!userEditedBody && asked.body.trim() === ""));
  }

  async function fillFromCommits() {
    const targetHead = effectiveHead;
    const targetBase = base.trim();
    if (!targetHead || !targetBase || targetHead === targetBase || fillingCommits || generatingAi || busy) return;
    const stillAsked = captureDraftRequest();
    if (!(await confirmOverwriteDraft("Fill from commits")) || !stillAsked()) return;
    fillingCommits = true;
    draftNotice = null;
    error = null;
    try {
      const suggestion = await invoke<PrDraftSuggestion>("cmd_github_pr_fill_from_commits", {
        repoPath,
        base: targetBase,
        head: targetHead,
      });
      if (!stillAsked()) {
        draftNotice = LATE_DRAFT_NOTICE;
        return;
      }
      title = suggestion.title;
      body = suggestion.body;
      userEditedBody = true;
      draftNotice = draftNoticeFor(suggestion, "commits");
    } catch (err) {
      if (!stillAsked()) return;
      const copy = describeFailure({ verb: "fill", object: "from local commits" }, err);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      fillingCommits = false;
    }
  }

  async function generateWithAi() {
    const targetHead = effectiveHead;
    const targetBase = base.trim();
    if (!targetHead || !targetBase || targetHead === targetBase || generatingAi || fillingCommits || busy) return;
    const stillAsked = captureDraftRequest();
    if (!(await confirmOverwriteDraft("Generate with AI")) || !stillAsked()) return;
    generatingAi = true;
    draftNotice = null;
    error = null;
    try {
      const suggestion = await invoke<PrDraftSuggestion>("cmd_github_generate_pr_draft", {
        repoPath,
        base: targetBase,
        head: targetHead,
        baseUrl: null,
        model: null,
      });
      if (!stillAsked()) {
        draftNotice = LATE_DRAFT_NOTICE;
        return;
      }
      title = suggestion.title;
      body = suggestion.body;
      userEditedBody = true;
      draftNotice = draftNoticeFor(suggestion, "ai");
    } catch (err) {
      if (!stillAsked()) return;
      const copy = describeFailure({ verb: "generate", object: "pull request draft with AI" }, err);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      generatingAi = false;
    }
  }

  // Local branch preflight before opening a PR
  let preflight = $state<PrPreflightReport | null>(null);
  let preflightLoading = $state(false);
  let preflightError = $state<string | null>(null);
  let preflightGuard: AsyncGuard | null = null;
  let overridePreflight = $state(false);
  let overrideReason = $state("");

  function preflightTone(verdict: string): string {
    if (verdict === "ready") return "ok";
    if (verdict === "blocked") return "danger";
    if (verdict === "warn") return "warn";
    return "neutral";
  }

  async function loadPreflight(): Promise<PrPreflightReport | null> {
    if (!effectiveHead || !base.trim()) {
      preflight = null;
      preflightError = null;
      return null;
    }
    preflightGuard?.cancel();
    const guard = createAsyncGuard();
    preflightGuard = guard;
    preflightLoading = true;
    preflightError = null;
    try {
      const next = await invoke<PrPreflightReport>("cmd_github_pr_preflight", {
        repoPath,
        number: null,
        baseRef: base.trim(),
        headRef: effectiveHead,
      });
      if (guard.isLive()) {
        preflight = next;
        return next;
      }
      return null;
    } catch (err) {
      if (guard.isLive()) {
        const copy = describeFailure({ verb: "run preflight for", object: effectiveHead }, err);
        preflightError = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
      }
      return null;
    } finally {
      if (guard.isLive()) preflightLoading = false;
    }
  }

  $effect(() => {
    void repoPath;
    void effectiveHead;
    const targetBase = base.trim();
    overridePreflight = false;
    overrideReason = "";
    // What was read is about the branches named before.
    preflight = null;
    preflightError = null;
    if (!effectiveHead || !targetBase) return;
    // Both names can be typed, so wait for the end of one.
    const timer = setTimeout(() => void loadPreflight(), 200);
    return () => {
      clearTimeout(timer);
      preflightGuard?.cancel();
    };
  });

  const preflightBlocked = $derived(
    preflight !== null &&
      (preflight.verdict === "blocked" ||
        preflight.mergeability.state === "conflict" ||
        preflight.ci_note.status === "failed"),
  );

  const draftKey = $derived(prCreateDraftKey(repoPath, headBranch));
  let hydratedDraftKey = initialDraftKey;

  $effect(() => {
    const key = draftKey;
    if (key === hydratedDraftKey) return;
    hydratedDraftKey = key;
    const saved = composerDraftStore.get<PullRequestCreateDraft>(key);
    if (saved && saved.kind === "pr-create") {
      title = saved.title;
      body = saved.body;
      head = saved.head ?? untrack(() => headBranch ?? "");
      base = saved.base;
      draft = saved.draft;
      reviewersInput = saved.reviewers?.join(", ") ?? "";
      labelsInput = saved.labels?.join(", ") ?? "";
      assigneesInput = saved.assignees?.join(", ") ?? "";
      pushFirst = saved.pushIfMissing ?? true;
      userEditedBody = saved.body.length > 0;
    } else {
      title = "";
      body = "";
      head = untrack(() => headBranch ?? "");
      base = untrack(() => defaultBase);
      draft = false;
      reviewersInput = "";
      labelsInput = "";
      assigneesInput = "";
      pushFirst = true;
      userEditedBody = false;
    }
  });

  $effect(() => {
    const key = draftKey;
    if (hydratedDraftKey !== key) return;
    const reviewers = parseCsvList(reviewersInput);
    const labels = parseCsvList(labelsInput);
    const assignees = parseCsvList(assigneesInput);
    const hasCustomHead = head.trim() !== "" && head.trim() !== (headBranch ?? "");
    if (
      title !== "" ||
      body !== "" ||
      base !== defaultBase ||
      draft ||
      hasCustomHead ||
      reviewers.length > 0 ||
      labels.length > 0 ||
      assignees.length > 0
    ) {
      composerDraftStore.set(key, {
        kind: "pr-create",
        title,
        body,
        base,
        draft,
        ...(hasCustomHead ? { head: head.trim() } : {}),
        ...(reviewers.length > 0 ? { reviewers } : {}),
        ...(labels.length > 0 ? { labels } : {}),
        ...(assignees.length > 0 ? { assignees } : {}),
        pushIfMissing: pushFirst,
      });
    } else if (composerDraftStore.has(key)) {
      composerDraftStore.delete(key);
    }
  });

  const ready = $derived(
    effectiveHead.length > 0 && title.trim().length > 0 && base.trim().length > 0 && base.trim() !== effectiveHead,
  );

  let triage = $state<PrTriageReport | null>(null);
  let triageLoading = $state(false);
  let triageError = $state<string | null>(null);
  let triageGuard: AsyncGuard | null = null;

  async function refreshBranchTriage(targetRepo: string, targetBase: string, targetHead: string) {
    triageGuard?.cancel();
    const guard = createAsyncGuard();
    triageGuard = guard;
    triageLoading = true;
    triageError = null;
    try {
      const report = await runPrTriage({
        repoPath: targetRepo,
        baseRef: targetBase,
        headRef: targetHead,
      });
      if (guard.isLive()) triage = report;
    } catch (err) {
      if (guard.isLive()) {
        const copy = describeFailure({ verb: "triage", object: `${targetHead} → ${targetBase}` }, err);
        triageError = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
      }
    } finally {
      if (guard.isLive()) triageLoading = false;
    }
  }

  $effect(() => {
    const targetRepo = repoPath;
    const targetHead = effectiveHead;
    const targetBase = base.trim();
    if (!targetRepo || !targetHead || !targetBase || targetBase === targetHead) {
      triageGuard?.cancel();
      triage = null;
      triageLoading = false;
      triageError = null;
      return;
    }
    const timer = setTimeout(() => {
      void refreshBranchTriage(targetRepo, targetBase, targetHead);
    }, 200);
    return () => {
      clearTimeout(timer);
      triageGuard?.cancel();
    };
  });

  async function handleCancel() {
    const ok = await confirmDiscardDraft({
      dirty: title.trim().length > 0 || (userEditedBody && body.trim().length > 0),
      title: "Discard pull request draft?",
      message: "Your unsaved pull request title and description will be discarded.",
      confirmLabel: "Discard draft",
    });
    if (!ok) return;
    composerDraftStore.delete(draftKey);
    title = "";
    body = "";
    head = headBranch ?? "";
    base = defaultBase;
    draft = false;
    reviewersInput = "";
    labelsInput = "";
    assigneesInput = "";
    userEditedBody = false;
    draftNotice = null;
    onCancel();
  }

  /**
   * Pushes the head branch where the person agreed to; it then tracks that
   * remote. False says why in `error`.
   */
  async function publish(
    branch: string,
    to: PushDestination,
    target: ReturnType<typeof repoStore.captureTarget>,
  ): Promise<boolean> {
    const pushed = await repoStore.push(to.remote, branch, false, target, to);
    if (pushed.ok) return true;
    const copy = describeFailure({ verb: "push", object: branch }, pushed.error ?? pushed.cause);
    error = `${copy.headline} No pull request was opened.${copy.detail ? ` ${copy.detail}` : ""}`;
    return false;
  }

  async function submit() {
    if (!ready || busy || !effectiveHead) return;
    // Fixed before the first wait: a tab switch while the preflight loads must not
    // push in one repository and open the pull request in another.
    const branch = effectiveHead;
    const repo = repoPath;
    const shownRepository = repository;
    const target = repoStore.captureTarget();
    const pushing = publishing;
    const reviewers = parseCsvList(reviewersInput);
    const labels = parseCsvList(labelsInput);
    const assignees = parseCsvList(assigneesInput);
    busy = true;
    error = null;
    try {
      let latestPreflight = preflight;
      if (!latestPreflight) {
        latestPreflight = await loadPreflight();
      }
      const isBlocked =
        latestPreflight?.verdict === "blocked" ||
        latestPreflight?.mergeability.state === "conflict" ||
        latestPreflight?.ci_note.status === "failed";
      if (isBlocked && !overridePreflight) {
        const details = latestPreflight?.blockers.length
          ? latestPreflight.blockers.join("; ")
          : "local preflight policy gate refused PR creation";
        error = `Preflight blocked PR creation: ${details}. Resolve blockers or check "Override preflight".`;
        return;
      }
      let pushTo: PushDestination | null = null;
      if (pushing) {
        try {
          pushTo = await readPushDestination(repo, branch);
        } catch (err) {
          const copy = describeFailure({ verb: "find where to push", object: branch }, err);
          error = `${copy.headline} Nothing was pushed.${copy.detail ? ` ${copy.detail}` : ""}`;
          return;
        }
      }
      const to = pushTo;
      const trimmedReason = overrideReason.trim();
      const result = await confirmAndRunPrAction(
        repo,
        {
          kind: "create",
          title,
          body,
          base: base.trim(),
          draft,
          override_preflight: overridePreflight,
          ...(overridePreflight && trimmedReason ? { override_reason: trimmedReason } : {}),
          head: branch,
          ...(to ? { head_remote: to.remote } : {}),
          ...(reviewers.length > 0 ? { reviewers } : {}),
          ...(labels.length > 0 ? { labels } : {}),
          ...(assignees.length > 0 ? { assignees } : {}),
        },
        shownRepository,
        { headBranch: branch, compareHead: compareRef(branch, remotes, to?.remote), ...(to ? { publish: { to, push: () => publish(branch, to, target) } } : {}) },
      );
      if (!result) return;
      composerDraftStore.delete(draftKey);
      title = "";
      body = "";
      draft = false;
      reviewersInput = "";
      labelsInput = "";
      assigneesInput = "";
      overridePreflight = false;
      overrideReason = "";
      userEditedBody = false;
      draftNotice = null;
      onCreated(`${result.output || `${prNoun} opened.`}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
    } catch (err) {
      const copy = describeFailure({ verb: "open", object: `the ${prNounLower}` }, err);
      error = copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    } finally {
      busy = false;
    }
  }
</script>

<form
  data-pr-create
  class="mb-3 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-2"
  onsubmit={(event) => { event.preventDefault(); void submit(); }}
>
  {#if !headBranch && localBranchNames.length === 0}
    <div class="text-warn">HEAD is detached. Check out a branch to open a {prNounLower} from it.</div>
  {:else}
    <div class="flex flex-wrap items-center gap-2 text-meta text-textMuted font-mono">
      <input
        class="gp-field inline-block w-44 text-meta!"
        data-size="sm"
        list={headListId}
        placeholder="Head branch"
        aria-label="Head branch"
        bind:value={head}
        disabled={busy}
      />
      <datalist id={headListId}>
        {#each localBranchNames as name (name)}
          <option value={name}></option>
        {/each}
      </datalist>
      <span>→</span>
      <input
        class="gp-field inline-block w-40 text-meta!"
        data-size="sm"
        list={baseListId}
        placeholder="Base branch"
        aria-label="Base branch"
        bind:value={base}
        disabled={busy}
      />
      <datalist id={baseListId}>
        {#each baseBranchNames as name (name)}
          <option value={name}></option>
        {/each}
      </datalist>
      {#if templates.length > 1}
        <select
          class="gp-select text-meta!"
          aria-label="Pull request template"
          value={selectedTemplatePath}
          disabled={busy}
          onchange={(e) => void applyTemplate((e.currentTarget as HTMLSelectElement).value)}
        >
          {#each templates as tpl (tpl.path)}
            <option value={tpl.path}>{tpl.name}</option>
          {/each}
        </select>
      {/if}
      <span class="flex-1"></span>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="pr-create-fill-commits"
        disabled={!effectiveHead || !base.trim() || base.trim() === effectiveHead || fillingCommits || generatingAi || busy}
        onclick={() => void fillFromCommits()}
      >{fillingCommits ? "Filling…" : "Fill from commits"}</button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="pr-create-generate-ai"
        disabled={!effectiveHead || !base.trim() || base.trim() === effectiveHead || generatingAi || fillingCommits || busy}
        onclick={() => void generateWithAi()}
      >{generatingAi ? "Generating…" : "Generate with AI"}</button>
    </div>
    {#if draftNotice}
      <div class="gp-notice" data-tone="info" role="status" data-testid="pr-create-draft-notice">{draftNotice}</div>
    {/if}
    {#if selectedBranchUnpublished}
      <div class="gp-notice flex flex-col gap-1" data-tone="info" role="status" data-testid="pr-create-unpublished">
        <span><span class="font-mono">{effectiveHead}</span> does not track an existing remote branch.</span>
        <Checkbox label={`Push it before opening the ${prNounLower}`} checked={pushFirst} disabled={busy} onchange={(next) => (pushFirst = next)} />
      </div>
    {/if}
    <input class="gp-field w-full" placeholder="Title" aria-label="{prNoun} title" bind:value={title} disabled={busy} />
    <textarea
      class="gp-field-multi w-full min-h-20 font-sans"
      placeholder="Description"
      aria-label="{prNoun} description"
      bind:value={body}
      oninput={() => (userEditedBody = true)}
      disabled={busy}
    ></textarea>
    <div class="grid grid-cols-1 {isGitHub ? '@xl:grid-cols-3' : ''} gap-2" data-testid="pr-create-metadata">
      {#if isGitHub}
      <input
        class="gp-field w-full text-meta!"
        data-size="sm"
        placeholder="Reviewers (comma-separated)"
        aria-label="Reviewers"
        bind:value={reviewersInput}
        disabled={busy}
      />
      {/if}
      <input
        class="gp-field w-full text-meta!"
        data-size="sm"
        placeholder="Labels (comma-separated)"
        aria-label="Labels"
        bind:value={labelsInput}
        disabled={busy}
      />
      {#if isGitHub}
      <input
        class="gp-field w-full text-meta!"
        data-size="sm"
        placeholder="Assignees (comma-separated)"
        aria-label="Assignees"
        bind:value={assigneesInput}
        disabled={busy}
      />
      {/if}
    </div>
    <div class="rounded-lg border border-edge bg-surface/40 p-2 space-y-1.5" data-testid="pr-create-preflight">
      <div class="flex items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <span class="text-meta font-medium text-textPrimary">Local Preflight</span>
          {#if preflight}
            <span class="gp-chip" data-tone={preflightTone(preflight.verdict)}>{preflight.verdict}</span>
          {/if}
        </div>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={preflightLoading || busy}
          onclick={() => void loadPreflight()}
        >{preflightLoading ? "Checking…" : "Re-run"}</button>
      </div>
      {#if preflightError}
        <div role="alert" class="text-danger text-meta">{preflightError}</div>
      {:else if preflight}
        <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta font-mono text-textMuted">
          <span>tree: {preflight.working_tree_clean ? "clean" : `${preflight.dirty_files_count} dirty`}</span>
          <span>local CI note: {preflight.ci_note.status}</span>
          <span>merge-tree: {preflight.mergeability.state}</span>
        </div>
        {#each preflight.blockers as blocker, bIdx (bIdx)}
          <div class="text-danger text-meta">• {blocker}</div>
        {/each}
        {#each preflight.warnings as warning, wIdx (wIdx)}
          <div class="text-warn text-meta">• {warning}</div>
        {/each}
      {:else if preflightLoading}
        <div class="text-meta text-textMuted">Running local preflight…</div>
      {/if}
    </div>
    {#if base.trim() && base.trim() !== effectiveHead}
      <div class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-1.5" data-testid="pr-create-local-triage">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <span class="gp-label">Local branch triage</span>
            {#if triage}
              <span class="gp-chip" data-tone={triageRiskTone(triage.deterministic_risk)} data-testid="pr-create-triage-risk">
                {triage.deterministic_risk} risk
              </span>
              {#if triage.advisor.advisory_label}
                <span class="gp-chip" data-tone="accent">Lappi: {triage.advisor.advisory_label}</span>
              {/if}
            {:else if triageLoading}
              <span class="text-micro text-textMuted">Checking local diff and collisions…</span>
            {/if}
          </div>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={triageLoading || busy}
            data-testid="pr-create-triage-refresh"
            onclick={() => { if (effectiveHead && base.trim()) void refreshBranchTriage(repoPath, base.trim(), effectiveHead); }}
          >
            {triageLoading ? "Checking…" : "Rescan"}
          </button>
        </div>
        {#if triageError}
          <div class="gp-notice" data-tone="unknown" role="status">{triageError}</div>
        {:else if triage}
          <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro text-textMuted font-mono">
            <span>
              Diff: {triage.diff.file_count} file{triage.diff.file_count === 1 ? "" : "s"}
              (+{triage.diff.additions} −{triage.diff.deletions})
            </span>
            <span>Worktree collisions: {triage.collisions.overlapping_pr_files}</span>
            {#if triage.stack_conflicts}
              <span>Stack overlap: {triage.stack_conflicts.conflicting_prs} PR{triage.stack_conflicts.conflicting_prs === 1 ? "" : "s"}</span>
            {/if}
            <span>
              {#if triage.impact.available}
                Impact: {triage.impact.total_impacted_files} file{triage.impact.total_impacted_files === 1 ? "" : "s"}
              {:else}
                Impact: unavailable locally
              {/if}
            </span>
          </div>
          {#if triage.reasons.length > 0}
            <ul class="text-micro text-textMuted space-y-0.5">
              {#each triage.reasons as reason}
                <li>{reason}</li>
              {/each}
            </ul>
          {/if}
        {/if}
      </div>
      {#if effectiveHead}
        <ManviReviewSection
          {repoPath}
          number={0}
          headOid=""
          branchReview={{ base: base.trim(), head: effectiveHead, title, body }}
        />
      {/if}
    {/if}
    <div class="flex flex-wrap items-center gap-3">
      <label class="flex items-center gap-1.5 text-meta text-textMuted"><Checkbox ariaLabel="Draft" checked={draft} disabled={busy} onchange={(next) => (draft = next)} /> draft</label>
      {#if preflightBlocked}
        <label class="flex items-center gap-1.5 text-meta text-warn">
          <Checkbox ariaLabel="Override preflight" checked={overridePreflight} disabled={busy} onchange={(next) => (overridePreflight = next)} />
          override preflight
        </label>
        {#if overridePreflight}
          <input
            class="gp-field w-52 text-meta!"
            data-size="sm"
            placeholder="Override reason (optional)"
            aria-label="Preflight override reason"
            bind:value={overrideReason}
            disabled={busy}
          />
        {/if}
      {/if}
      <span class="flex-1"></span>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleCancel()} disabled={busy}>Cancel</button>
      <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={!ready || busy || !effectiveCapabilities.create}>{publishing ? `Push and open ${prNounLower}…` : `Open ${prNounLower}…`}</button>
    </div>
  {/if}
  {#if error}<div class="gp-notice" data-tone="danger" role="alert">{error}</div>{/if}
</form>
