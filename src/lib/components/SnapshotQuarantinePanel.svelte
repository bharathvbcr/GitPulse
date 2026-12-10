<script lang="ts" module>
  import { createParseCache, type AnnotatedDiffLine } from "../diff/wordDiff";
  import { composeLineSpans, type DiffSpan } from "../diff/highlight";
  import type { SupportedLanguage } from "../files/syntaxHighlight";
  import type { QuarantineEntry, SnapshotReview } from "../snapshot/types";

  export interface SnapshotPanelRefusal {
    message: string;
    signInRequired: boolean;
    disabled: boolean;
  }

  export interface SnapshotPanelSnapshotState {
    review: SnapshotReview | null;
    entries: QuarantineEntry[];
    targetBranch: string;
    selectedFilePath: string | null;
    diffScrollTop: number;
    refusal: SnapshotPanelRefusal | null;
    actionError: string | null;
  }

  /** Synchronizes panel state when an incoming imported/prop review switches to a different snapshot. */
  export function syncIncomingReview(
    state: SnapshotPanelSnapshotState,
    incoming: SnapshotReview | null,
    preferredBranch: string | null,
  ): SnapshotPanelSnapshotState {
    if (!incoming || incoming.id === state.review?.id) return state;
    return {
      ...state,
      review: incoming,
      targetBranch: preferredBranch ?? incoming.lane,
      selectedFilePath: incoming.files[0]?.path ?? null,
      diffScrollTop: 0,
      refusal: null,
      actionError: null,
    };
  }

  /** Clears stale snapshot review state when `loadReview` fails with a refusal. */
  export function applyLoadRefusal(
    state: SnapshotPanelSnapshotState,
    refusal: SnapshotPanelRefusal,
  ): SnapshotPanelSnapshotState {
    return {
      ...state,
      review: null,
      entries: [],
      selectedFilePath: null,
      diffScrollTop: 0,
      refusal,
    };
  }

  const parseCache = createParseCache();
  const spanCache = new WeakMap<AnnotatedDiffLine, { sig: string; spans: DiffSpan[] }>();

  function spansFor(
    line: AnnotatedDiffLine,
    text: string,
    language: SupportedLanguage,
  ): DiffSpan[] {
    const sig = `${language}|${line.segments ? 1 : 0}`;
    const hit = spanCache.get(line);
    if (hit && hit.sig === sig) return hit.spans;
    const spans = composeLineSpans(
      text,
      language,
      line.segments,
      line.type === "del" ? "Removed" : "Added",
      [],
      { syntax: true },
    );
    spanCache.set(line, { sig, spans });
    return spans;
  }
</script>

<script lang="ts">
  import { untrack } from "svelte";
  import { AlertTriangle, ArrowLeft, Check, ShieldAlert, ShieldCheck, X } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { askConfirm } from "../stores/modalStore";
  import { densityStore } from "../stores/densityStore";
  import { rowHeight } from "../ui/density";
  import { buildOutline, churnSummary, languagePathForLine, sectionAt } from "../diff/outline";
  import { detectLanguageFromPath, tokenClass } from "../files/syntaxHighlight";
  import { snapshotClient, type SnapshotClient } from "../snapshot/client";
  import { isSignInRequired, refusalMessage } from "../snapshot/availability";
  import { groupBySeverity, secretsHeadline, shortOid } from "../snapshot/groups";
  import { clearQuarantineReview, snapshotReviewStore } from "../snapshot/reviewStore";
  import VirtualList from "./VirtualList.svelte";
  import LanguageLogo from "./LanguageLogo.svelte";
  import Skeleton from "./Skeleton.svelte";

  /**
   * Quarantined snapshot review inside History → Diff.
   *
   * Shows the quarantine banner, secret-scan status, severity-grouped risks,
   * changed files list, and unified diff without touching the working tree or
   * staging controls. Accept delegates to Rust's native OS confirmation dialog;
   * Reject deletes the quarantine refs after an explicit confirmation prompt.
   */
  let {
    repoPath,
    client = snapshotClient,
    initialReview = null,
  }: {
    repoPath?: string;
    client?: SnapshotClient;
    initialReview?: SnapshotReview | null;
  } = $props();

  const ROW_HEIGHT = $derived(rowHeight("diff", $densityStore));
  const effectiveRepo = $derived((repoPath ?? $currentRepoPath ?? "").trim());
  const storeState = $derived($snapshotReviewStore);

  let review = $state<SnapshotReview | null>(
    untrack(() => initialReview ?? $snapshotReviewStore.initialReview),
  );
  let entries = $state<QuarantineEntry[]>([]);
  let targetBranch = $state(
    untrack(
      () =>
        $snapshotReviewStore.preferredBranch ??
        initialReview?.lane ??
        $snapshotReviewStore.initialReview?.lane ??
        "",
    ),
  );
  let loading = $state(false);
  let busy = $state(false);
  let refusal = $state<SnapshotPanelRefusal | null>(null);
  let actionError = $state<string | null>(null);
  let selectedFilePath = $state<string | null>(
    untrack(() => (initialReview ?? $snapshotReviewStore.initialReview)?.files[0]?.path ?? null),
  );
  let diffScrollTop = $state(0);
  let loadEpoch = 0;

  function applyRefusalCause(cause: unknown) {
    const signInRequired = isSignInRequired(cause);
    const disabled = false;
    const next = applyLoadRefusal(
      { review, entries, targetBranch, selectedFilePath, diffScrollTop, refusal, actionError },
      {
        message: refusalMessage(cause),
        signInRequired,
        disabled,
      },
    );
    review = next.review;
    entries = next.entries;
    selectedFilePath = next.selectedFilePath;
    diffScrollTop = next.diffScrollTop;
    refusal = next.refusal;
  }

  let lastIncoming: SnapshotReview | null | undefined = undefined;
  let lastStoreState: typeof storeState | undefined = undefined;
  $effect(() => {
    const currentStore = storeState;
    const incoming = initialReview ?? currentStore.initialReview;
    const storeReimported =
      currentStore !== lastStoreState && currentStore.initialReview !== null && initialReview == null;
    lastStoreState = currentStore;
    if (!incoming || (incoming === lastIncoming && !storeReimported)) {
      lastIncoming = incoming;
      return;
    }
    lastIncoming = incoming;
    const preferredBranch = currentStore.preferredBranch;
    untrack(() => {
      if (incoming.id !== review?.id) {
        const next = syncIncomingReview(
          { review, entries, targetBranch, selectedFilePath, diffScrollTop, refusal, actionError },
          incoming,
          preferredBranch,
        );
        review = next.review;
        targetBranch = next.targetBranch;
        selectedFilePath = next.selectedFilePath;
        diffScrollTop = next.diffScrollTop;
        refusal = next.refusal;
        actionError = next.actionError;
      }
    });
  });

  async function loadReview(repo: string, requestedId: string | null) {
    if (!repo) return;
    const epoch = ++loadEpoch;
    loading = true;
    refusal = null;
    actionError = null;
    try {
      const list = await client.list(repo);
      if (epoch !== loadEpoch) return;
      entries = list;
      const targetId = requestedId ?? review?.id ?? list[0]?.id ?? null;
      if (!targetId) {
        review = null;
        selectedFilePath = null;
        diffScrollTop = 0;
        return;
      }
      if (review && review.id === targetId && (initialReview || storeState.initialReview)) {
        targetBranch = storeState.preferredBranch ?? review.lane;
        return;
      }
      const fetched = await client.review(repo, targetId);
      if (epoch !== loadEpoch) return;
      const switched = fetched.id !== review?.id;
      review = fetched;
      targetBranch = storeState.preferredBranch ?? fetched.lane;
      selectedFilePath = fetched.files[0]?.path ?? null;
      if (switched) {
        diffScrollTop = 0;
      }
    } catch (cause) {
      if (epoch !== loadEpoch) return;
      applyRefusalCause(cause);
    } finally {
      if (epoch === loadEpoch) {
        loading = false;
      }
    }
  }

  $effect(() => {
    const repo = effectiveRepo;
    const requestedId = storeState.activeId;
    if (!repo) return;
    if (initialReview && !requestedId) {
      entries = [
        {
          id: initialReview.id,
          lane: initialReview.lane,
          quarantine_ref: initialReview.quarantine_ref,
          tip_oid: initialReview.manifest.tip_oid,
        },
      ];
      return;
    }
    void loadReview(repo, requestedId);
  });

  const groups = $derived(review ? groupBySeverity(review.risks) : []);
  const secrets = $derived(review ? secretsHeadline(review.secrets) : null);
  const parsedLines = $derived(review ? parseCache.parse(review.diff) : []);
  const outline = $derived(buildOutline(parsedLines));
  const gutterDigits = $derived(Math.max(3, String(parsedLines.length).length));

  const riskCountsByFile = $derived.by(() => {
    const counts = new Map<string, number>();
    if (!review) return counts;
    for (const flag of review.risks) {
      counts.set(flag.path, (counts.get(flag.path) ?? 0) + 1);
    }
    return counts;
  });

  const secretFiles = $derived.by(() => {
    const set = new Set<string>();
    if (!review) return set;
    if (review.secrets.status !== "not_scanned") {
      for (const finding of review.secrets.findings) {
        set.add(finding.path);
      }
    }
    return set;
  });

  function severityTone(severity: string): "danger" | "warn" | "neutral" {
    if (severity === "critical" || severity === "high") return "danger";
    if (severity === "medium") return "warn";
    return "neutral";
  }

  function jumpToFile(path: string) {
    selectedFilePath = path;
    const section = outline.files.find((f) => f.path === path);
    if (section) {
      diffScrollTop = section.index * ROW_HEIGHT;
    }
  }

  async function selectSnapshot(id: string) {
    if (!effectiveRepo || !id) return;
    const epoch = ++loadEpoch;
    loading = true;
    refusal = null;
    actionError = null;
    try {
      const fetched = await client.review(effectiveRepo, id);
      if (epoch !== loadEpoch) return;
      review = fetched;
      targetBranch = fetched.lane;
      selectedFilePath = fetched.files[0]?.path ?? null;
      diffScrollTop = 0;
    } catch (cause) {
      if (epoch !== loadEpoch) return;
      const signInRequired = isSignInRequired(cause);
      if (signInRequired) {
        applyRefusalCause(cause);
      } else {
        actionError = refusalMessage(cause);
      }
    } finally {
      if (epoch === loadEpoch) {
        loading = false;
      }
    }
  }

  async function handleAccept() {
    if (!review || !effectiveRepo || !targetBranch.trim() || busy) return;
    busy = true;
    actionError = null;
    try {
      const outcome = await client.accept(effectiveRepo, review.id, targetBranch.trim());
      toastStore.success(
        `${outcome.created ? "Created" : "Advanced"} ${outcome.branch} at ${shortOid(outcome.after_oid)}.`,
      );
      void repoStore.refresh(effectiveRepo);
      clearQuarantineReview();
    } catch (cause) {
      actionError = refusalMessage(cause);
    } finally {
      busy = false;
    }
  }

  async function handleReject() {
    if (!review || !effectiveRepo || busy) return;
    const confirmed = await askConfirm({
      title: "Reject quarantined snapshot?",
      message:
        "Delete the quarantine refs for this snapshot. Your working tree and branches stay unchanged.",
      confirmLabel: "Reject snapshot",
      destructive: true,
    });
    if (!confirmed) return;
    busy = true;
    actionError = null;
    try {
      await client.reject(effectiveRepo, review.id);
      toastStore.info("Snapshot rejected; its quarantine refs were deleted.");
      clearQuarantineReview();
    } catch (cause) {
      actionError = refusalMessage(cause);
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex-1 flex flex-col min-h-0 gap-3 p-3 bg-background" data-testid="snapshot-quarantine-panel">
  <!-- Top amber quarantine banner + decision bar -->
  <div
    class="gp-notice shrink-0 flex flex-col gap-2"
    data-tone="warn"
    data-testid="snapshot-quarantine-banner"
    data-section="manifest"
  >
    <div class="flex flex-wrap items-center gap-2">
      <ShieldAlert size={15} class="text-warn shrink-0" />
      <span class="text-meta font-semibold text-textPrimary">Snapshot pending review</span>
      {#if review && !refusal}
        <span class="gp-chip font-mono" data-tone="accent" data-kind="label">
          {review.quarantine_ref}
        </span>
      {/if}
      {#if entries.length > 1 && review && !refusal}
        <select
          class="gp-select text-meta"
          aria-label="Quarantined snapshot"
          value={review.id}
          onchange={(e) => void selectSnapshot((e.currentTarget as HTMLSelectElement).value)}
          disabled={busy || loading}
        >
          {#each entries as entry (entry.id)}
            <option value={entry.id}>{entry.lane} ({shortOid(entry.tip_oid)})</option>
          {/each}
        </select>
      {/if}
      <div class="ml-auto flex items-center gap-2">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="snapshot-back-to-diff-btn"
          onclick={clearQuarantineReview}
        >
          <ArrowLeft size={13} />
          Back to diff
        </button>
      </div>
    </div>

    {#if review && !refusal}
      <div class="flex flex-wrap items-center gap-x-4 gap-y-1 text-micro text-textMuted">
        <span>Target branch: <span class="font-mono text-textPrimary">{review.lane}</span></span>
        <span>
          Base <span class="font-mono">{shortOid(review.manifest.base_oid)}</span> → Tip
          <span class="font-mono">{shortOid(review.manifest.tip_oid)}</span>
        </span>
        <span>{review.files_total} {review.files_total === 1 ? "file" : "files"} changed{review.files_truncated ? " (list truncated)" : ""}</span>
        <span>Created {review.manifest.created_at}</span>
      </div>

      {#if review.manifest.diverged_from_head}
        <div
          class="gp-notice text-meta"
          data-tone="warn"
          data-testid="snapshot-diverged-notice"
          role="status"
        >
          Remote history diverged from <span class="font-mono">{shortOid(review.manifest.diverged_from_head)}</span>
          (amended or rebased) and was recovered against common ancestor
          <span class="font-mono">{shortOid(review.manifest.base_oid)}</span>.
          Accept onto a new local branch name to keep these changes.
        </div>
      {/if}

      <div class="flex flex-wrap items-center gap-2 pt-1" data-section="decision">
        <label for="snapshot-target-branch" class="text-meta text-textMuted shrink-0">
          Accept into branch
        </label>
        <input
          id="snapshot-target-branch"
          type="text"
          bind:value={targetBranch}
          placeholder="Target branch name"
          class="gp-field min-w-48 flex-1 max-w-80 font-mono text-meta"
          disabled={busy}
        />
        <button
          type="button"
          class="gp-btn-primary shrink-0"
          data-size="sm"
          data-testid="snapshot-accept-btn"
          onclick={() => void handleAccept()}
          disabled={busy || !targetBranch.trim()}
        >
          <Check size={13} />
          Accept
        </button>
        <button
          type="button"
          class="gp-btn-danger shrink-0"
          data-size="sm"
          data-testid="snapshot-reject-btn"
          onclick={() => void handleReject()}
          disabled={busy}
        >
          <X size={13} />
          Reject
        </button>
        <span class="text-micro text-textMuted">
          Accept creates the branch or fast-forwards from the reviewed base after confirmation. Your working tree is never changed.
        </span>
      </div>
    {/if}
  </div>

  {#if !effectiveRepo}
    <div class="gp-notice" data-tone="neutral" role="status">
      Open a repository to review quarantined snapshots.
    </div>
  {:else if refusal}
    <div
      class="gp-notice flex flex-wrap items-center gap-3"
      data-tone="warn"
      role="alert"
      data-testid="snapshot-refusal-notice"
    >
      <AlertTriangle size={15} class="text-warn shrink-0" />
      <span class="text-meta text-textPrimary flex-1 min-w-0">{refusal.message}</span>
    </div>
  {:else if loading && !review}
    <div class="flex-1 flex flex-col gap-3 p-4" role="status" aria-busy="true">
      <Skeleton variant="text" width="40%" height="1rem" />
      <Skeleton variant="card" />
      <Skeleton variant="text" count={5} />
    </div>
  {:else if !review}
    <div class="gp-notice flex items-center justify-between gap-3" data-tone="neutral" role="status">
      <span class="text-meta text-textMuted">No snapshots are waiting in quarantine for this repository.</span>
      <button type="button" class="gp-btn" data-size="sm" onclick={clearQuarantineReview}>
        Back to diff
      </button>
    </div>
  {:else}
    {#if actionError}
      <div class="gp-notice shrink-0 text-meta text-danger" data-tone="danger" role="alert">
        {actionError}
      </div>
    {/if}

    <!-- Secret scan & Flagged risks summary (sharp, unblurred) -->
    <div class="shrink-0 flex flex-col gap-2" data-section="risks">
      {#if secrets}
        <div
          class="gp-notice flex flex-col gap-1.5"
          data-secrets={secrets.tone}
          data-tone={secrets.tone === "clean" ? "ok" : secrets.tone === "found" ? "danger" : "warn"}
        >
          <div class="flex items-center gap-2 text-meta">
            {#if secrets.tone === "clean"}
              <ShieldCheck size={14} class="text-ok shrink-0" />
            {:else}
              <AlertTriangle size={14} class={secrets.tone === "found" ? "text-danger shrink-0" : "text-warn shrink-0"} />
            {/if}
            <span class="font-medium text-textPrimary">Secret scan:</span>
            <span class="text-textPrimary">{secrets.text}</span>
          </div>
          {#if review.secrets.status !== "not_scanned" && review.secrets.findings.length > 0}
            <ul class="space-y-0.5 pl-5 text-micro font-mono">
              {#each review.secrets.findings as finding (finding.path + ":" + finding.line + ":" + finding.kind)}
                <li>
                  <span>{finding.path}:{finding.line}</span>
                  <span class="text-textMuted"> · {finding.kind} · {finding.redacted}</span>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      {/if}

      {#if groups.length === 0}
        <div class="gp-card px-3 py-2 text-micro text-textMuted">
          No path, mode or content rule flagged this change.
        </div>
      {:else}
        <div class="grid grid-cols-1 md:grid-cols-2 gap-2">
          {#each groups as group (group.severity)}
            <div class="gp-card p-2.5 flex flex-col gap-1.5" data-severity={group.severity}>
              <div class="flex items-center gap-2">
                <span class="gp-chip" data-tone={severityTone(group.severity)} data-kind="label">
                  {group.severity} ({group.flags.length})
                </span>
              </div>
              <ul class="space-y-1">
                {#each group.flags as flag (flag.rule + flag.path + flag.reason)}
                  <li class="text-micro flex flex-col gap-0.5">
                    <span class="font-mono text-textPrimary truncate">{flag.path}</span>
                    <span class="text-textMuted">{flag.reason}</span>
                  </li>
                {/each}
              </ul>
            </div>
          {/each}
        </div>
      {/if}
    </div>

    <!-- Two-column diff area: Changed files + Unified diff -->
    <div class="flex-1 min-h-0 flex gap-3" data-section="diff">
      <aside class="w-72 shrink-0 bg-surface rounded-xl flex flex-col overflow-hidden">
        <div class="px-3 py-2 flex items-center justify-between gap-2 shrink-0">
          <span class="text-meta font-medium text-textMuted">Changed files</span>
          <span class="gp-chip" data-tone="neutral" data-kind="label">
            {review.files_truncated ? `${review.files.length} of ${review.files_total}` : review.files_total}
          </span>
        </div>
        <div class="gp-separator shrink-0" aria-hidden="true"></div>
        <div class="flex-1 min-h-0 overflow-y-auto p-1.5 space-y-0.5">
          {#each review.files as file (file.path)}
            {@const riskCount = riskCountsByFile.get(file.path) ?? 0}
            {@const hasSecret = secretFiles.has(file.path)}
            <button
              type="button"
              onclick={() => jumpToFile(file.path)}
              class="w-full px-2 py-1.5 rounded-lg text-left flex items-center gap-2 text-micro hover:bg-surfaceHover {selectedFilePath === file.path ? 'bg-surfaceHover text-textPrimary' : 'text-textMuted'}"
            >
              <LanguageLogo filePath={file.path} size={13} class="shrink-0" />
              <span class="min-w-0 flex-1 truncate font-mono">{file.path}</span>
              {#if hasSecret}
                <span class="gp-chip shrink-0" data-tone="danger" data-kind="label">secret scan</span>
              {:else if riskCount > 0}
                <span class="gp-chip shrink-0" data-tone="warn" data-kind="label">
                  {riskCount} {riskCount === 1 ? "finding" : "findings"}
                </span>
              {/if}
              <span class="font-mono text-textMuted shrink-0">{file.status}</span>
            </button>
          {/each}
        </div>
      </aside>

      <section class="flex-1 min-w-0 bg-surface rounded-xl flex flex-col overflow-hidden" aria-label="Quarantined diff">
        {#if review.diff_truncated}
          <div class="gp-notice m-2 mb-0 shrink-0 text-micro" data-tone="warn">
            {#if review.files_truncated}
              This diff is truncated at 512 KiB; check the risk review above for the full snapshot.
            {:else}
              The diff is cut off at 512 KiB; the file list and risk review above cover the whole change.
            {/if}
          </div>
        {/if}
        <div class="flex-1 min-h-0 font-mono text-code">
          {#if parsedLines.length === 0}
            <div class="p-4 text-meta text-textMuted">No textual diff lines in this snapshot.</div>
          {:else}
            <VirtualList
              items={parsedLines}
              rowHeight={ROW_HEIGHT}
              contentWidth
              bind:scrollTop={diffScrollTop}
              class="h-full"
            >
              {#snippet row(line, index)}
                {#if line}
                  {@const langPath = languagePathForLine(outline, index, selectedFilePath)}
                  {@const language = langPath ? detectLanguageFromPath(langPath) : "plaintext"}
                  {@const tint =
                    line.type === "add"
                      ? "bg-ok/15"
                      : line.type === "del"
                        ? "bg-danger/15"
                        : line.type === "hdr" || line.type === "meta"
                          ? "bg-surfaceHover/70"
                          : line.type === "binary"
                            ? "bg-warn/10"
                            : ""}
                  <div
                    class="flex w-full items-center {tint}"
                    style="height: {ROW_HEIGHT}px"
                  >
                    <span class="sticky left-0 flex shrink-0 self-stretch bg-background">
                      <span class="flex select-none items-center gap-1 self-stretch px-2 {tint}">
                        <span
                          class="shrink-0 text-right text-micro tabular-nums text-faint"
                          style="width: {gutterDigits}ch">{line.oldNo ?? ""}</span
                        >
                        <span
                          class="shrink-0 text-right text-micro tabular-nums text-faint"
                          style="width: {gutterDigits}ch">{line.newNo ?? ""}</span
                        >
                        <span
                          class="w-2 shrink-0 text-center font-semibold {line.type === 'add'
                            ? 'text-ok'
                            : line.type === 'del'
                              ? 'text-danger'
                              : 'text-transparent'}"
                          >{line.type === "add" ? "+" : line.type === "del" ? "-" : " "}</span
                        >
                      </span>
                    </span>

                    {#if line.type === "meta" && line.content.startsWith("diff --git ")}
                      {@const section = sectionAt(outline, index)}
                      <span class="flex min-w-0 flex-1 items-center gap-2 pr-3 font-sans text-meta">
                        {#if section?.path}
                          <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
                          <span class="truncate font-semibold text-textPrimary">{section.path}</span>
                          <span class="ml-auto shrink-0 font-mono text-micro tabular-nums text-textMuted">
                            {churnSummary(section.additions, section.deletions)}
                          </span>
                        {:else}
                          <span class="truncate font-mono text-textMuted">{line.content}</span>
                        {/if}
                      </span>
                    {:else if line.type === "meta"}
                      <span class="min-w-0 pr-3 text-micro italic text-faint whitespace-pre">{line.content}</span>
                    {:else if line.type === "binary"}
                      <span class="flex min-w-0 items-center gap-2 pr-3 text-meta text-warn">
                        <span class="shrink-0 rounded-sm bg-warn/20 px-1 font-sans">Binary</span>
                        <span class="whitespace-pre">{line.content}</span>
                      </span>
                    {:else if line.type === "hdr"}
                      <span class="min-w-0 pr-3 text-meta text-textMuted whitespace-pre">{line.content}</span>
                    {:else}
                      {@const bodyText = line.content.slice(1)}
                      <span class="min-w-0 pr-3 whitespace-pre text-textPrimary">
                        {#each spansFor(line, bodyText, language) as span}<span class={tokenClass(span.token)}>{span.text}</span>{/each}
                      </span>
                    {/if}
                  </div>
                {/if}
              {/snippet}
            </VirtualList>
          {/if}
        </div>
      </section>
    </div>
  {/if}
</div>
