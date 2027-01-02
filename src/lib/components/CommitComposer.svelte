<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { tick, untrack } from "svelte";
  import { ensureHarnessProbed } from "../boot/postReady";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import {
    harnessStore,
    aiReadiness,
    describeAiTarget,
    verdictDetail,
    verdictLabel,
    type AiGeneration,
    type PolicyVerdict,
  } from "../stores/harnessStore";
  import Send from "@lucide/svelte/icons/send";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Loader from "@lucide/svelte/icons/loader";
  import Users from "@lucide/svelte/icons/users";
  import Bot from "@lucide/svelte/icons/bot";
  import SlidersHorizontal from "@lucide/svelte/icons/sliders-horizontal";
  import X from "@lucide/svelte/icons/x";
  import { AGENT_COMMIT_CLEAN } from "../commit/agentCommit";
  import { isCoAuthorTrailerOnly } from "../commit/coAuthors";
  import { isUneditedTemplate, noteTemplate, templateDraft } from "../commit/commitTemplate";
  import { reportPanelError } from "../diagnostics/report";
  import {
    resolveCommitSession,
    sessionDisplayLabel,
  } from "../commit/sessionAttribution";
  import { terminalSessions } from "../terminal/sessionRegistry";
  import Checkbox from "./Checkbox.svelte";
  import CommitOptionsPopover from "./CommitOptionsPopover.svelte";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import HookRunNotice from "./HookRunNotice.svelte";
  import IdentityPrompt from "./IdentityPrompt.svelte";
  import { ipcErrorKind, shownFindings, type IpcErrorKind, type ShownFindings } from "../ipc/invoke";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { repoScope } from "../repos/repoScope.svelte";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { previewStore, previewSummary } from "../codeintel/previewStore";
  import { getImpactLayeredMany, cancelCodeintelQuery, newCodeintelCancelToken } from "../codeintel/client";
  import {
    composeLayeredImpacts,
    emptyComposedBlast,
    type ComposedBlastRadius,
  } from "../codeintel/blastCompose";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import LazyMount from "./LazyMount.svelte";
  import { loadAgentCommitMenu, loadBlastRadiusPanel, loadCoAuthorsPopover, loadMarkdownBody } from "./lazyLoaders";
  import { tooltipWalkIncomplete } from "../codeintel/walkIncomplete";
  // The rail already derives its per-file verdict from these; the composer
  // used to re-render the raw report beside it, which is how the two came to
  // describe the same preview differently.
  import { fileGlance, markerForHonesty } from "../codeintel/previewSummary";
  import { formatPathParts } from "../files/formatPath";
  import { capFanout, omittedLayeredImpact } from "../codeintel/fanout";
  import {
    appleIntelligenceStatus,
    appleReady,
    type AppleIntelligenceStatus,
  } from "../ai/appleIntelligence";

  let stagedFiles = $derived($repoStore.statuses.filter((s) => s.is_staged));
  let dirtyCount = $derived($repoStore.statuses.length);
  let conflictedCount = $derived($repoStore.conflictedCount);
  let aiReady = $derived($aiReadiness.ready);
  let aiTarget = $derived(describeAiTarget($aiReadiness));
  let apple = $state<AppleIntelligenceStatus | null>(null);
  $effect(() => {
    let live = true;
    void appleIntelligenceStatus().then((status) => {
      if (live) apple = status;
    });
    return () => {
      live = false;
    };
  });
  // Its own store: a keystroke must not republish the repository state.
  const commitDraft = repoStore.commitDraft;
  let commitMessage = $derived($commitDraft);
  let isAmending = $derived($repoStore.isAmending);
  let commitTarget = $derived($repoStore.commitTarget);
  let selectedCommitSession = $derived($repoStore.selectedCommitSession);
  let sessionAttribution = $derived(
    resolveCommitSession(selectedCommitSession, $terminalSessions, $currentRepoPath),
  );
  /** What the session chip says, or null when there is no session to attribute the commit to. */
  let sessionChip = $derived(
    sessionAttribution.ambiguous
      ? "Pick agent session"
      : sessionAttribution.selectedSession
        ? sessionDisplayLabel(sessionAttribution.selectedSession)
        : selectedCommitSession === "unattributed" && sessionAttribution.candidates.length > 0
          ? "Unattributed"
          : null,
  );
  let includeUnstaged = $state(false);
  let skipHooks = $state(false);
  /** Kept from one commit to the next: a project that requires it requires it every time. */
  let signOff = $state(false);
  /** This commit's signing: "git" leaves it to `commit.gpgSign`. */
  let signing = $state<"git" | "sign" | "unsigned">("git");
  /** What `commit.template` starts a new message with, once it has been read. */
  let commitTemplate = $state<string | null>(null);
  let coAuthorsOpen = $state(false);
  let optionsOpen = $state(false);
  let optionsTrigger = $state<HTMLButtonElement | null>(null);
  let sessionTrigger = $state<HTMLButtonElement | null>(null);
  /** Two buttons open the options; the panel hangs from, and Escape returns to, the one pressed. */
  let openedFromSession = $state(false);
  let optionsAnchor = $derived((openedFromSession ? sessionTrigger : null) ?? optionsTrigger);
  let isGenerating = $state(false);
  let generation = $state<AiGeneration | null>(null);
  let aiError = $state<string | null>(null);
  let messageEl = $state<HTMLTextAreaElement | null>(null);
  /** Per instance: a sidebar can keep more than one composer mounted, and ids must not collide. */
  const instanceId = $props.id();
  const keysId = `${instanceId}-commit-message-keys`;
  const optionsId = `${instanceId}-commit-options`;
  let commitError = $state<{ message: string; kind: IpcErrorKind; shown: ShownFindings | null } | null>(null);
  /** Whether the last commit attempt was a commit-all, so "Commit anyway" repeats that one. */
  let lastAttemptQuick = false;
  let isCommitting = $state(false);
  // `isCommitting` is dropped on a repository switch, so coming back to one
  // whose commit still runs needs the store's own record of it.
  const mutationActivity = repoStore.mutationActivity;
  let commitRunning = $derived(
    isCommitting ||
      Boolean($currentRepoPath && $mutationActivity[$currentRepoPath]?.includes("commit")),
  );
  let lastVerdict = $state<PolicyVerdict | null>(null);

  function commitTargetBadge(kind: "fixup" | "fixup-amend" | "fixup-reword" | "squash"): string {
    switch (kind) {
      case "fixup":
        return "fixup!";
      case "fixup-amend":
        return "fixup=amend!";
      case "fixup-reword":
        return "fixup=reword!";
      case "squash":
        return "squash!";
    }
  }

  let targetRequiresMessage = $derived(
    commitTarget?.kind === "fixup-amend" || commitTarget?.kind === "fixup-reword",
  );
  let targetAllowsEmptyIndex = $derived(commitTarget?.kind === "fixup-reword");
  let quickCommit = $derived(includeUnstaged && !isAmending && commitTarget === null);
  let commitCount = $derived(quickCommit ? dirtyCount : stagedFiles.length);
  let nothingToCommit = $derived(
    quickCommit ? dirtyCount === 0 : stagedFiles.length === 0 && !isAmending && !targetAllowsEmptyIndex,
  );
  let isTrailerOnlyAmend = $derived(isAmending && isCoAuthorTrailerOnly(commitMessage));
  /** What describes the message box: its chords always, and the amend note under it when one shows. */
  const describedBy = $derived(
    isAmending && !commitMessage.trim()
      ? `${keysId} ${keysId}-amend-hint`
      : isTrailerOnlyAmend
        ? `${keysId} ${keysId}-amend-warn`
        : keysId,
  );
  let uneditedTemplate = $derived(isUneditedTemplate(commitTemplate, commitMessage));
  let commitDisabled = $derived(
    commitRunning ||
      (!commitMessage.trim() && !isAmending && commitTarget === null) ||
      (!commitMessage.trim() && targetRequiresMessage) ||
      isTrailerOnlyAmend ||
      uneditedTemplate ||
      conflictedCount > 0 ||
      nothingToCommit,
  );
  let commitTitle = $derived(
    commitRunning
      ? "Committing…"
      : nothingToCommit
        ? AGENT_COMMIT_CLEAN
        : isTrailerOnlyAmend
          ? "Add a commit subject above the Co-authored-by: trailer, or clear the message to keep the existing one"
        : uneditedTemplate
          ? "Edit the commit template before you commit"
          : targetRequiresMessage && !commitMessage.trim()
            ? `Enter a replacement commit message for ${commitTarget ? commitTargetBadge(commitTarget.kind) : "fixup"}`
          : commitTarget
            ? `Create ${commitTargetBadge(commitTarget.kind)} commit targeting ${commitTarget.commitId.slice(0, 8)} (${shortcutTextLabel("⌘↵", $hostPlatform.os)})`
            : isAmending && !commitMessage.trim()
              ? `Amend previous commit keeping existing message (${shortcutTextLabel("⌘↵", $hostPlatform.os)})`
              : quickCommit
                ? `Stage all changes and commit (${shortcutTextLabel("⌘⇧↵", $hostPlatform.os)})`
                : `Commit staged files (${shortcutTextLabel("⌘↵", $hostPlatform.os)})`,
  );

  // A1: one preview batch for staged paths — DiffFileRail reads the same store.
  let previewPaths = $derived(stagedFiles.map((s) => s.path));
  let previewPathsKey = $derived(previewPaths.slice().sort().join("\0"));

  // The effects below key on the shared repository path and the staged-path
  // key, both compared by value, so a repoStore publish that changed neither
  // does not re-issue the preview batch or the layered walk.
  $effect(() => {
    const repo = $currentRepoPath;
    void previewPathsKey;
    untrack(() => {
      void previewStore.refresh(repo, previewPaths);
    });
  });

  // A3: blast radius over the staged set (layered — no min_rung).
  let blast = $state<ComposedBlastRadius | null>(null);
  let blastLoading = $state(false);
  let blastGuard: AsyncGuard | null = null;

  $effect(() => {
    const repo = $currentRepoPath;
    void previewPathsKey;
    untrack(() => {
      const paths = previewPaths;
      blastGuard?.cancel();
      if (!repo || paths.length === 0) {
        blast = null;
        blastLoading = false;
        return;
      }
      const guard = createAsyncGuard();
      const cancelToken = newCodeintelCancelToken();
      blastGuard = {
        isLive: () => guard.isLive(),
        cancel: () => {
          guard.cancel();
          void cancelCodeintelQuery(cancelToken);
        },
      };
      blastLoading = true;
      const { kept, omitted } = capFanout(paths);
      void getImpactLayeredMany(repo, kept, 800, cancelToken)
        .then((results) => {
          if (!guard.isLive()) return;
          blast = composeLayeredImpacts(
            [...results, ...omitted.map(omittedLayeredImpact)],
            paths,
          );
          blastLoading = false;
        })
        .catch(() => {
          if (!guard.isLive()) return;
          blast = emptyComposedBlast("layered impact request failed");
          blastLoading = false;
        });
    });
  });

  $effect(() => () => blastGuard?.cancel());

  /**
   * Mounted once per window, so a tab switch re-points the store (the draft and
   * the amend flag are session fields, and follow it) and nothing else. What is
   * local is the previous repository's last generation, error, verdict, the
   * "include unstaged" choice, an in-flight commit or generation and the blast
   * radius over its staged set: all of it described a commit that is not the
   * one on screen now. `apple` is a property of the host, not of a repository.
   */
  const tabScope = repoScope(
    () => $currentRepoPath,
    () => {
      includeUnstaged = false;
      skipHooks = false;
      signOff = false;
      signing = "git";
      commitTemplate = null;
      coAuthorsOpen = false;
      optionsOpen = false;
      repoStore.setCommitTarget(null);
      isGenerating = false;
      generation = null;
      aiError = null;
      commitError = null;
      isCommitting = false;
      lastVerdict = null;
      // Cancelled once, here, and let go: the blast effect cancels whatever
      // guard it finds when it re-runs for the new repository, and a guard
      // that is still held would be cancelled (and its query cancelled over
      // IPC) a second time.
      blastGuard?.cancel();
      blastGuard = null;
      blast = null;
      blastLoading = false;
    },
  );

  $effect(() => {
    const repo = $currentRepoPath;
    if (!repo) return;
    untrack(() => {
      const epoch = tabScope.epoch;
      repoStore.commitTemplate(repo).then(
        (text) => {
          noteTemplate(text);
          if (tabScope.isCurrent(epoch)) commitTemplate = text;
        },
        // A template that can't be read must not stand in the way of a commit.
        (err: unknown) => reportPanelError("commit", err),
      );
    });
  });

  // Runs when the template arrives and when the kind of commit changes, never
  // on a keystroke: a box the person emptied stays empty.
  $effect(() => {
    const template = commitTemplate;
    const startsNewMessage = !isAmending && commitTarget === null;
    untrack(() => {
      const next = templateDraft(template, commitMessage, startsNewMessage);
      if (next !== null) commitDraft.set(next);
    });
  });

  async function generateMessage() {
    const path = $repoStore.currentPath;
    if (!path || isGenerating) return;
    const epoch = tabScope.epoch;
    isGenerating = true;
    aiError = null;
    generation = null;
    try {
      const result = await harnessStore.generateCommitMessage(path);
      // The user may have switched repositories while generation ran; writing
      // the draft now would land it in the active session — the wrong repo.
      // The epoch also catches A -> B -> A, which a path comparison cannot.
      if (!tabScope.isCurrent(epoch)) return;
      generation = result;
      commitDraft.set(result.text);
    } catch (err: unknown) {
      if (!tabScope.isCurrent(epoch)) return;
      const failure = describeFailure({ verb: "write", object: "a commit message" }, err);
      aiError = failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
    } finally {
      if (tabScope.isCurrent(epoch)) isGenerating = false;
    }
  }

  async function finishCommit(
    outcome: { ok: boolean; error?: string; cause?: unknown; policy?: PolicyVerdict | null },
    epoch: number,
  ) {
    // The commit ran against the repository it was started in. When the person
    // has since switched, its verdict and error describe a commit that is not
    // on screen, and clearing the draft would clear the other repository's.
    if (!tabScope.isCurrent(epoch)) return;
    lastVerdict = outcome.policy ?? null;
    if (!outcome.ok) {
      // A refused commit keeps its message: the user has to change the action,
      // not retype the description of it.
      commitError = {
        message: outcome.error ?? "The commit did not run.",
        kind: ipcErrorKind(outcome.cause),
        shown: shownFindings(outcome.cause),
      };
      return;
    }
    commitDraft.set(commitTemplate ?? "");
    repoStore.setAmending(false);
    repoStore.setCommitTarget(null);
    skipHooks = false;
    signing = "git";
    coAuthorsOpen = false;
    optionsOpen = false;
    generation = null;
  }

  /**
   * `shown` only from the "Commit anyway" button under a
   * `secret_scan_blocked` refusal: the person has read what the scan found
   * (or could not read) and commits past that, and nothing found since.
   */
  async function handleCommit(forceQuick = false, shown: ShownFindings | null = null) {
    // A second commit would be queued behind this one and run again.
    if (commitRunning) return;
    const message = commitMessage.trim();
    const activeTarget = commitTarget;
    const useQuick = (forceQuick || includeUnstaged) && !isAmending && activeTarget === null;
    lastAttemptQuick = useQuick;
    if (!message && !isAmending && activeTarget === null) return;
    if (!message && (activeTarget?.kind === "fixup-amend" || activeTarget?.kind === "fixup-reword")) return;
    if (isAmending && isCoAuthorTrailerOnly(message)) return;
    if (uneditedTemplate) return;
    if (conflictedCount > 0) return;
    if (useQuick ? dirtyCount === 0 : stagedFiles.length === 0 && !isAmending && activeTarget?.kind !== "fixup-reword") return;
    const epoch = tabScope.epoch;
    commitError = null;
    isCommitting = true;
    const targetOpts = activeTarget
      ? activeTarget.kind === "fixup"
        ? { fixupTarget: activeTarget.commitId }
        : activeTarget.kind === "fixup-amend"
          ? { fixupTarget: activeTarget.commitId, fixupMode: "amend" as const }
          : activeTarget.kind === "fixup-reword"
            ? { fixupTarget: activeTarget.commitId, fixupMode: "reword" as const }
            : { squashTarget: activeTarget.commitId }
      : undefined;
    const sessionContext = sessionAttribution.context;
    const options = {
      signoff: signOff,
      sign: signing === "git" ? null : signing === "sign",
    };
    try {
      await finishCommit(
        useQuick
          ? await repoStore.quickCommit(message, shown, skipHooks, sessionContext, options)
          : activeTarget
            ? await repoStore.commit(message, false, shown, skipHooks, sessionContext, targetOpts, options)
            : await repoStore.commit(message, isAmending, shown, skipHooks, sessionContext, null, options),
        epoch,
      );
    } finally {
      if (tabScope.isCurrent(epoch)) isCommitting = false;
    }
  }

  function toggleOptions(fromSession: boolean) {
    if (!optionsOpen) openedFromSession = fromSession;
    optionsOpen = !optionsOpen;
  }

  /** The identity form unmounts under the focused control; the message box is where the next move is. */
  async function focusMessage() {
    await tick();
    messageEl?.focus({ preventScroll: true });
  }

  function onMessageKeydown(event: KeyboardEvent) {
    if (isImeComposition(event)) return;
    if (!(event.metaKey || event.ctrlKey) || event.key !== "Enter") return;
    event.preventDefault();
    if (commitRunning) return;
    if (event.shiftKey && !isAmending && commitTarget === null) {
      includeUnstaged = true;
      void handleCommit(true);
      return;
    }
    void handleCommit();
  }

  /** "1.4s", "820ms" — a model's latency is worth showing plainly. */
  function duration(ms: number): string {
    return ms >= 1000 ? `${(ms / 1000).toFixed(1)}s` : `${ms}ms`;
  }
</script>

<!-- Full width and flush to the sidebar's foot: rounded top corners and the
     surface step mark it off the list above (no rule), and the sidebar's own
     rounded edge clips its bottom. -->
<div
  role="region"
  aria-label="Commit changes"
  class="rounded-t-xl px-3 pt-2 pb-3 bg-surface flex flex-col gap-1.5 shrink-0"
  onfocusin={() => ensureHarnessProbed()}
>
  {#if stagedFiles.length > 0}
    <!-- A1: what this commit breaks — every PreviewReport honesty field. -->
    {#if $previewSummary}
      {@const caution =
        $previewSummary.unreliableFiles > 0 ||
        $previewSummary.unavailableFiles > 0 ||
        $previewSummary.brokenCallerTotal > 0}
      <!-- One line, like the blast radius under it: the finding and its
           caution stay on the row, the files behind it open on request. -->
      <details
        class="preview overflow-hidden rounded-lg border bg-background/50 {caution ? 'border-warn' : 'border-edge'}"
        data-testid="commit-preview-breaks"
      >
        <summary
          aria-label="What this commit breaks: {$previewSummary.headline}"
          title={$previewSummary.headline}
          class="flex cursor-pointer items-center gap-2 px-2.5 py-1.5 text-meta transition-colors hover:bg-surfaceHover/60"
        >
          <span class="size-1.5 shrink-0 rounded-full {caution ? 'bg-warn' : $previewSummary.claimClean ? 'bg-ok' : 'bg-accent/70'}" aria-hidden="true"></span>
          <span class="min-w-0 flex-1 truncate {caution ? 'text-warn' : 'text-textPrimary'}">{$previewSummary.headline}</span>
          {#if $previewStore.loading}
            <span class="shrink-0 text-micro text-textMuted" role="status">Checking…</span>
          {/if}
          <ChevronRight size={13} class="shrink-0 text-textMuted" aria-hidden="true" />
        </summary>
        <div class="flex flex-col gap-1 px-2 pb-2">
        {#if $previewSummary.outcomeReason}
          <p class="text-micro text-textMuted">{$previewSummary.outcomeReason}</p>
        {/if}
        <!-- One row per file: the filename, and the first thing the preview
             actually found. The per-field telemetry that used to fill six
             monospace lines per file is still reachable — it is the row's
             tooltip and the disclosure below — but it no longer outweighs the
             finding it was supposed to support. -->
        <ul class="flex max-h-32 flex-col gap-px overflow-y-auto gp-scroll">
          {#each $previewSummary.files as file (file.file_path)}
            {@const marker = markerForHonesty(file)}
            <li
              class="flex items-baseline gap-1.5 rounded px-1 py-0.5 text-micro leading-snug hover:bg-surfaceHover/50"
              title={marker.title}
            >
              <span
                class="mt-px size-1.5 shrink-0 rounded-full {marker.kind === 'breaks'
                  ? 'bg-danger'
                  : marker.kind === 'clean'
                    ? 'bg-ok'
                    : 'bg-warn'}"
                aria-hidden="true"
              ></span>
              <span class="min-w-0 shrink truncate font-mono text-textMuted">
                {formatPathParts(file.file_path).name}
              </span>
              <span
                class="min-w-0 flex-1 truncate text-right {marker.kind === 'clean'
                  ? 'text-textMuted'
                  : marker.kind === 'breaks'
                    ? 'text-danger'
                    : 'text-warn'}"
              >
                {fileGlance(file)}
              </span>
            </li>
          {/each}
        </ul>

        <!-- The raw report, for the reader who needs the exact fields. Kept
             verbatim: compressing the summary is not licence to lose the
             evidence behind it. -->
        {#if $previewSummary.files.length > 0}
          <details class="mt-1">
            <summary class="cursor-pointer text-micro text-textMuted hover:text-textPrimary">
              Preview details
            </summary>
            <ul class="mt-1 flex max-h-40 flex-col gap-1 overflow-y-auto gp-scroll">
              {#each $previewSummary.files as file (file.file_path)}
                <li
                  class="rounded bg-surface px-1.5 py-1 font-mono text-micro leading-relaxed text-textMuted"
                >
                  <div class="truncate text-textMuted" title={file.file_path}>
                    {file.file_path}
                  </div>
                  <div>
                    parse={file.parse_status}
                    · against={file.compared_against}
                    · indexed={file.file_is_indexed ? "yes" : "no"}
                    · delta={file.delta_available ? "yes" : "no"}
                  </div>
                  {#if file.degraded_reason}
                    <div class="text-warn">degraded: {file.degraded_reason}</div>
                  {/if}
                  <div>
                    bodies not compared={file.bodies_not_compared}
                    · ambiguous callers={file.ambiguous_callers}
                    · broken={file.broken_shown}/{file.broken_total}{file.broken_truncated
                      ? " (truncated)"
                      : ""}
                  </div>
                  {#if file.walk_incomplete}
                    {@const walk = tooltipWalkIncomplete([file.walk_incomplete])}
                    <div class="line-clamp-2 text-warn" title={walk}>
                      walk incomplete: {walk}
                    </div>
                  {/if}
                  {#if !file.available}
                    <div class="text-warn">unavailable: {file.reason}</div>
                  {:else if file.unreliable}
                    <div class="text-warn">unreliable preview — not "nothing breaks"</div>
                  {/if}
                </li>
              {/each}
            </ul>
          </details>
        {/if}
        </div>
      </details>
    {:else if $previewStore.loading}
      <p class="px-1 text-micro text-textMuted" role="status">Checking what this commit breaks…</p>
    {/if}

    <LazyMount
      load={loadBlastRadiusPanel}
      name="Blast radius"
      props={{
        blast,
        loading: blastLoading,
        title: stagedFiles.length === 1
          ? "Blast radius · 1 staged file"
          : `Blast radius · all ${stagedFiles.length} staged files`,
      }}
    />
  {/if}

  {#if commitTarget}
    <div
      class="flex items-center justify-between gap-2 rounded-lg bg-background px-2.5 py-1.5 text-micro"
      data-testid="commit-target-banner"
    >
      <div class="min-w-0 flex-1 truncate">
        <span class="font-mono font-semibold text-accent">{commitTargetBadge(commitTarget.kind)}</span>
        <span class="ml-1 font-mono text-textMuted">{commitTarget.commitId.slice(0, 8)}</span>
        {#if commitTarget.summary}
          <span class="ml-1 text-textPrimary">{commitTarget.summary}</span>
        {/if}
      </div>
      <button
        type="button"
        onclick={() => repoStore.setCommitTarget(null)}
        aria-label="Clear {commitTarget.kind} target"
        title="Cancel {commitTargetBadge(commitTarget.kind)} commit"
        data-testid="commit-target-dismiss"
        class="gp-icon-btn shrink-0"
        data-size="sm"
      >
        <X size={11} />
      </button>
    </div>
  {/if}

  <!-- One card: the message, and under it the tools that write into it. -->
  <div class="message-card border border-edge bg-background">
    <textarea
      bind:this={messageEl}
      value={commitMessage}
      oninput={(e) => commitDraft.set((e.currentTarget as HTMLTextAreaElement).value)}
      onkeydown={onMessageKeydown}
      aria-label="Commit message"
      aria-describedby={describedBy}
      placeholder={commitTarget
        ? commitTarget.kind === "fixup"
          ? "Optional note (leave empty for automatic fixup! message)…"
          : commitTarget.kind === "fixup-amend"
            ? "Replacement commit message (required for fixup=amend!)…"
            : commitTarget.kind === "fixup-reword"
              ? "Replacement commit message (required for fixup=reword!)…"
              : "Optional additional message (leave empty for --no-edit)…"
        : isAmending
          ? "New message…"
          : `Commit message (${shortcutTextLabel("⌘↵", $hostPlatform.os)} to commit)`}
      rows="2"
      class="gp-scroll block w-full bg-transparent px-3 pt-2 font-mono text-xs text-textPrimary outline-hidden placeholder:text-faint"
    ></textarea>
    <div class="flex items-center gap-0.5 px-1.5 pb-1" data-commit-tools>
      <button
        type="button"
        onclick={generateMessage}
        disabled={isGenerating || stagedFiles.length === 0}
        title={stagedFiles.length === 0
          ? "Stage a change to describe"
          : aiReady
            ? `Write a message for the staged diff with ${aiTarget}`
            : $aiReadiness.target === "cloud"
              ? `Write a message from the staged diff. ${$aiReadiness.reason} Until Claude is ready, Waylode assembles it from the change.`
            : appleReady(apple)
              ? "Write the message on-device. The patch is classified in the app; Apple Intelligence only phrases the subject."
              : "Write a message from the staged diff. No model is running, so Waylode assembles it from the change."}
        class="gp-btn"
        data-size="sm"
        data-variant="ghost"
      >
        {#if isGenerating}
          <Loader size={12} class="animate-spin" />
          <span>Writing…</span>
        {:else}
          <Sparkles size={12} />
          <span>Generate</span>
        {/if}
      </button>
      <button
        type="button"
        onclick={() => { coAuthorsOpen = !coAuthorsOpen; }}
        aria-expanded={coAuthorsOpen}
        aria-label="Co-authors"
        title="Add co-authors: insert Co-authored-by: trailers from recent authors or a custom Name <email>"
        class="gp-icon-btn ml-auto {coAuthorsOpen ? 'text-accent' : ''}"
        data-size="sm"
        data-testid="co-authors-toggle"
      >
        <Users size={13} />
      </button>
      <button
        bind:this={optionsTrigger}
        type="button"
        onclick={() => toggleOptions(false)}
        aria-expanded={optionsOpen}
        aria-haspopup="dialog"
        aria-controls={optionsOpen ? optionsId : undefined}
        aria-label="Commit options"
        title="Commit options: hooks, sign-off, signature and agent session"
        class="gp-icon-btn {optionsOpen ? 'text-accent' : ''}"
        data-size="sm"
        data-commit-options-trigger={optionsId}
        data-testid="commit-options-toggle"
      >
        <SlidersHorizontal size={13} />
      </button>
    </div>
  </div>
  {#if optionsOpen}
    <CommitOptionsPopover
      id={optionsId}
      anchor={optionsAnchor}
      {skipHooks}
      {signOff}
      {signing}
      attribution={sessionAttribution}
      chips={`${skipHooks}|${signOff}|${signing}|${sessionChip ?? ""}`}
      onSkipHooks={(next) => (skipHooks = next)}
      onSignOff={(next) => (signOff = next)}
      onSigning={(next) => (signing = next)}
      onSession={(next) => repoStore.setSelectedCommitSession(next)}
      onClose={() => { optionsOpen = false; }}
    />
  {/if}
  <span id={keysId} class="sr-only">Cmd/Ctrl Enter commits staged files. Cmd/Ctrl Shift Enter stages everything and commits.</span>

  {#if isAmending && !commitMessage.trim()}
    <p id="{keysId}-amend-hint" class="text-micro text-textMuted" data-testid="amend-no-edit-hint">
      Keep existing message (<code class="font-mono">--no-edit</code>), or type a new message.
    </p>
  {:else if isTrailerOnlyAmend}
    <p id="{keysId}-amend-warn" role="alert" class="text-micro text-warn flex items-start gap-1" data-testid="amend-trailer-only-warning">
      <AlertTriangle size={11} class="mt-px shrink-0" aria-hidden="true" />
      <span>Add a commit subject above the Co-authored-by: trailer, or clear the box to keep the existing message.</span>
    </p>
  {/if}

  {#if coAuthorsOpen}
    <LazyMount
      load={loadCoAuthorsPopover}
      name="Co-authors"
      props={{
        commitMessage,
        onUpdateMessage: (next: string) => commitDraft.set(next),
        onClose: () => { coAuthorsOpen = false; },
      }}
    />
  {/if}

  {#if generation}
    <!-- Provenance for the suggestion: which model wrote it, against how much
         context, from how much of the diff, and how long it took. -->
    <div class="text-micro text-textMuted leading-relaxed">
      <span class="font-mono">{generation.model}</span>
      · {generation.context_source}
      {#if generation.prompt_tokens > 0}
        · {generation.prompt_tokens} prompt tokens
      {/if}
      · {duration(generation.elapsed_ms)}
      {#if !generation.budget.planned_by_harness}
        · <span class="text-warn">budget estimated locally</span>
      {/if}
    </div>
    {#each generation.warnings as warning, index (index)}
      <div class="text-micro text-warn flex items-start gap-1">
        <AlertTriangle size={11} class="mt-px shrink-0" />
        <span>{warning}</span>
      </div>
    {/each}
  {/if}

  {#if aiError}
    <div role="alert" class="text-micro text-danger flex items-start gap-1">
      <AlertTriangle size={11} class="mt-px shrink-0" />
      <span>{aiError}</span>
    </div>
  {/if}

  {#if isCommitting}
    <HookRunNotice />
  {/if}

  <!-- The refusal's text names shape, path and line only; the toast announces
       it like any commit error. -->
  {#if commitError?.kind === "secret_scan_blocked"}
    <div data-secret-scan-blocked class="flex flex-col gap-1.5">
      <div class="text-micro text-danger whitespace-pre-wrap font-mono leading-relaxed">{commitError.message}</div>
      <div class="flex items-center gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="danger"
          title="Commit without the secret scan's approval. Anything credential-shaped stays in history even after it is removed."
          onclick={() => {
            // Read before the refusal is cleared.
            const shown = commitError?.shown ?? null;
            commitError = null;
            void handleCommit(lastAttemptQuick, shown);
          }}
        >
          Commit anyway
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="ghost"
          onclick={() => { commitError = null; void focusMessage(); }}
        >
          Dismiss
        </button>
      </div>
    </div>
  {:else if commitError?.kind === "identity_missing"}
    <IdentityPrompt
      onSaved={() => { commitError = null; void handleCommit(); void focusMessage(); }}
      onDismiss={() => { commitError = null; void focusMessage(); }}
    />
  {:else if commitError}
    <div aria-live="off" class="text-micro text-danger whitespace-pre-wrap font-mono leading-relaxed">{commitError.message}</div>
  {:else if lastVerdict}
    <div
      class="text-micro flex flex-col gap-0.5 {lastVerdict.status === 'unchecked'
        ? 'text-warn'
        : 'text-textMuted'}"
    >
      <div class="flex items-start gap-1">
        {#if lastVerdict.checked}
          <ShieldCheck size={11} class="mt-px shrink-0" />
        {:else}
          <ShieldAlert size={11} class="mt-px shrink-0" />
        {/if}
        <span>{verdictLabel(lastVerdict)}</span>
      </div>
      <LazyMount
        load={loadMarkdownBody}
        name="Verdict details"
        props={{
          source: verdictDetail(lastVerdict),
          class: "text-micro text-textMuted pl-4",
        }}
      />
    </div>
  {/if}

  <!-- Each option that changes this commit, named while it does. The panel
       that sets them is closed most of the time, so this row is what keeps a
       skipped hook or an attributed session from being a surprise. -->
  {#snippet optionChip(label: string, title: string, clearLabel: string, clear: () => void, warn: boolean, testId: string)}
    <span class="gp-chip min-w-0" data-kind="removable" data-tone={warn ? "warn" : "neutral"} {title} data-testid={testId}>
      <span class="min-w-0 truncate">{label}</span>
      <button type="button" class="gp-icon-btn shrink-0" data-size="sm" aria-label={clearLabel} onclick={() => { clear(); void focusMessage(); }}>
        <X size={10} />
      </button>
    </span>
  {/snippet}
  {#if skipHooks || signOff || signing !== "git" || sessionChip}
    <div class="flex min-w-0 flex-wrap items-center gap-1" data-testid="commit-active-options">
      {#if skipHooks}
        {@render optionChip("--no-verify", "Git hooks are skipped for this commit", "Run Git hooks again", () => (skipHooks = false), true, "skip-hooks-badge")}
      {/if}
      {#if signOff}
        {@render optionChip("Sign-off", "A Signed-off-by trailer is added", "Stop signing off", () => (signOff = false), false, "sign-off-chip")}
      {/if}
      {#if signing !== "git"}
        {@render optionChip(
          signing === "sign" ? "Signed" : "Not signed",
          signing === "sign" ? "This commit is signed with your Git signing key" : "This commit is not signed, whatever Git is configured to do",
          "Use Git's signing default",
          () => (signing = "git"),
          signing === "unsigned",
          "signing-chip",
        )}
      {/if}
      {#if sessionChip}
        <button
          bind:this={sessionTrigger}
          type="button"
          aria-expanded={optionsOpen}
          aria-haspopup="dialog"
          aria-controls={optionsOpen ? optionsId : undefined}
          class="gp-chip min-w-0 cursor-pointer"
          data-kind="label"
          data-tone={sessionAttribution.ambiguous ? "warn" : "neutral"}
          title={sessionAttribution.ambiguous
            ? "Multiple agent sessions are running in this checkout — pick one or leave unattributed"
            : sessionAttribution.selectedSession
              ? `Commits will be attributed to ${sessionChip}`
              : "Commits will be recorded without agent session attribution"}
          data-commit-options-trigger={optionsId}
          data-testid="commit-session-chip"
          onclick={() => toggleOptions(true)}
        >
          <Bot size={11} class="shrink-0" aria-hidden="true" />
          <span class="min-w-0 truncate">{sessionChip}</span>
        </button>
      {/if}
    </div>
  {/if}

  <!-- The two toggles keep their own text on one line and their row wraps
       when the sidebar is too narrow. Commit and Ask agent are one split pill
       as wide as the message box: Commit takes the width, the sparkle stays a
       fixed icon segment that opens the same agent dialog. -->
  <div class="flex flex-col gap-1">
    <div class="flex flex-wrap items-center gap-x-3 min-w-0">
      <span class="shrink-0 whitespace-nowrap">
        <Checkbox
          label="Amend"
          checked={isAmending}
          disabled={commitTarget !== null}
          onchange={(next) => {
            if (next) repoStore.setCommitTarget(null);
            repoStore.setAmending(next);
          }}
        />
      </span>
      <span
        class="shrink-0 whitespace-nowrap"
        title="Stage remaining files and commit them together (quick commit)"
      >
        <Checkbox
          label="Include unstaged"
          ariaLabel="Include unstaged files in this commit"
          checked={includeUnstaged}
          disabled={isAmending || commitTarget !== null}
          onchange={(next) => (includeUnstaged = next)}
        />
      </span>
    </div>
    <div
      role="group"
      aria-label="Commit"
      data-commit-split
      class="flex w-full min-w-0 items-stretch overflow-hidden rounded-full {commitDisabled
        ? ''
        : 'shadow-[var(--shadow-glow)]'}"
    >
      <button
        type="button"
        onclick={() => void handleCommit()}
        disabled={commitDisabled}
        title={commitTitle}
        class="gp-btn min-w-0 flex-1 justify-center rounded-none whitespace-nowrap"
        data-variant="primary"
      >
        <Send size={12} />
        <span>{commitTarget
          ? commitTarget.kind === "fixup-reword"
            ? "Fixup reword"
            : commitTarget.kind === "fixup-amend"
              ? `Fixup amend (${commitCount})`
              : commitTarget.kind === "fixup"
                ? `Fixup (${commitCount})`
                : `Squash (${commitCount})`
          : `${quickCommit ? "Commit all" : "Commit"} (${commitCount})`}</span>
      </button>
      <!-- Dims with Commit: a full-strength rule across a disabled pill read
           as a live seam. -->
      <span
        data-commit-split-divider
        class="w-px shrink-0 self-stretch bg-white/40 {commitDisabled ? 'opacity-40' : ''}"
        aria-hidden="true"
      ></span>
      <div class="flex shrink-0 self-stretch">
        <LazyMount load={loadAgentCommitMenu} name="Agent commit menu" props={{ segment: true, align: "right", direction: "up" }} />
      </div>
    </div>
  </div>
</div>

<!-- Scoped rather than utilities: this chunk is lazy, and the eager stylesheet
     is at its byte budget. -->
<style>
  .preview > summary {
    list-style: none;
  }
  .preview > summary::-webkit-details-marker {
    display: none;
  }
  .preview[open] > summary > :global(svg) {
    transform: rotate(90deg);
  }
  .message-card {
    border-radius: var(--gp-r-md);
  }
  .message-card:has(textarea:focus) {
    border-color: var(--field-focus-edge);
  }
  @media (prefers-contrast: more) {
    .message-card:has(textarea:focus) {
      box-shadow: var(--ring-focus);
    }
  }
  /* Two lines at rest, and it grows with the message. A WebView without
     `field-sizing` keeps the two lines, scrolls, and can be dragged taller. */
  textarea {
    resize: vertical;
    max-height: 30vh;
    /* WKWebView ignores `color` on form controls in a transparent window. */
    -webkit-text-fill-color: rgb(var(--c-text));
  }
  textarea::placeholder {
    -webkit-text-fill-color: rgb(var(--c-text-faint));
  }
  @supports (field-sizing: content) {
    textarea {
      field-sizing: content;
      min-height: calc(2lh + var(--gp-space-2));
      resize: none;
    }
  }
</style>
