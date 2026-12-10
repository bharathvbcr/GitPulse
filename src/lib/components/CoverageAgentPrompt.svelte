<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { Check, Clipboard, LoaderCircle, Terminal, RefreshCw } from "@lucide/svelte";
  import {
    formatCoverageAgentPrompt,
    type CoverageExclusionNotice,
    type CoverageAgentFocus,
    type FailedCoverageScript,
  } from "../coverage/report";
  import {
    formatBeforeAfterRange,
    formatDeltaCompact,
    type CoverageVerificationDelta,
  } from "../coverage/verification";
  import type { CoverageReport } from "../coverage/types";
  import { copyText } from "../desktop/clipboard";
  import { repoStore } from "../stores/repoStore";
  import { PROMPT_LAUNCHERS, terminalLaunchRequests, type PromptLauncher } from "../terminal/launchRequests";
  import { PROVIDER_LABELS } from "../workbench/taskHandoff";
  import { describeFailure, type FailureCopy } from "../ui/copy/describeFailure";
  import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
  import Checkbox from "./Checkbox.svelte";

  const DELAYED_RECHECK_MS = 2000;

  let {
    repoPath,
    report,
    exclusions = [],
    scanFailed = false,
    unsuccessfulScripts = [],
    focus,
    selectedScope = $bindable(false),
    onRescan,
    onAgentLaunch,
    verificationDelta = null,
    scanning = false,
  }: {
    repoPath: string | null;
    report: CoverageReport | null;
    exclusions?: readonly CoverageExclusionNotice[];
    scanFailed?: boolean;
    unsuccessfulScripts?: readonly FailedCoverageScript[];
    focus?: CoverageAgentFocus;
    selectedScope?: boolean;
    onRescan: () => void;
    onAgentLaunch?: () => void;
    verificationDelta?: CoverageVerificationDelta | null;
    scanning?: boolean;
  } = $props();

  const prompt = $derived(
    formatCoverageAgentPrompt(
      report,
      repoPath ?? "Open a repository first",
      exclusions,
      scanFailed,
      selectedScope ? focus : undefined,
      unsuccessfulScripts,
    ),
  );
  const agentSessions = terminalLaunchRequests.sessions;
  // One checkout, however it is spelled: the same rule the tab strip and the
  // terminal registry match on.
  const pathOptions = { caseInsensitive: isCaseInsensitiveFs() };
  const recentSession = $derived(repoPath
    ? $agentSessions.filter(session => sameRepo(session.repoPath, repoPath, pathOptions)).at(-1)
    : undefined);
  let launcher = $state<PromptLauncher>("claude");
  const actionLabel = $derived(selectedScope && focus ? "Improve this file" : report && report.overall.lines_found > 0 ? "Improve coverage" : "Generate coverage");
  let copied = $state(false);
  let copying = $state(false);
  let launching = $state(false);
  let previewOpen = $state(false);
  let failure = $state<FailureCopy | null>(null);
  const uid = $props.id();
  const focusId = `coverage-focus-${uid}`;
  let notice = $state<string | null>(null);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  let delayedCheckTimer: ReturnType<typeof setTimeout> | undefined;
  let launchController: AbortController | undefined;
  let destroyed = false;

  // Post-exit automatic verification state: each exited session triggers at
  // most one automatic rescan, with one 2-second delayed check if totals are
  // unchanged (to catch late artifact flushes).
  let trackedSessionId: string | null = null;
  let trackedSessionStatus: string | null = null;
  const verifiedSessionIds = new Set<string>();
  let verificationPhase = $state<"idle" | "verifying" | "rechecking" | "verified" | "failed">("idle");
  let awaitingRescanForSession: string | null = null;
  let sawScanningForSession = false;
  let delayedCheckScheduledForSession: string | null = null;

  function clearDelayedCheck() {
    if (delayedCheckTimer !== undefined) {
      clearTimeout(delayedCheckTimer);
      delayedCheckTimer = undefined;
    }
  }

  $effect(() => {
    // Feedback always refers to the snapshot currently shown in the preview.
    void prompt;
    copied = false;
    failure = null;
    clearTimeout(copyTimer);
  });

  // Trigger one automatic forced rescan when the active agent session exits.
  $effect(() => {
    const id = recentSession?.id ?? null;
    const status = recentSession?.status ?? null;
    untrack(() => {
      if (id !== trackedSessionId) {
        clearDelayedCheck();
        trackedSessionId = id;
        trackedSessionStatus = status;
        awaitingRescanForSession = null;
        sawScanningForSession = false;
        delayedCheckScheduledForSession = null;
        verificationPhase = "idle";
        return;
      }
      const prevStatus = trackedSessionStatus;
      trackedSessionStatus = status;
      if (
        id &&
        (prevStatus === "starting" || prevStatus === "running") &&
        status === "exited" &&
        !verifiedSessionIds.has(id)
      ) {
        verifiedSessionIds.add(id);
        clearDelayedCheck();
        awaitingRescanForSession = id;
        sawScanningForSession = false;
        delayedCheckScheduledForSession = null;
        verificationPhase = "verifying";
        onRescan();
      }
    });
  });

  // Track post-exit rescan completion and schedule one 2s delayed check when
  // the first rescan returns unchanged totals.
  $effect(() => {
    const isScanningNow = scanning;
    const failed = scanFailed;
    const delta = verificationDelta;
    untrack(() => {
      // If coverage changed during the 2s delayed-recheck window (e.g. from an
      // external measurement), surface the verified delta immediately.
      if (verificationPhase === "rechecking" && delta && !delta.unchanged) {
        clearDelayedCheck();
        verificationPhase = "verified";
        return;
      }
      if (awaitingRescanForSession === null) return;
      if (isScanningNow) {
        sawScanningForSession = true;
        return;
      }
      if (!sawScanningForSession) return;
      const finishedSessionId = awaitingRescanForSession;
      awaitingRescanForSession = null;
      sawScanningForSession = false;
      if (failed) {
        verificationPhase = "failed";
        return;
      }
      if (delta?.unchanged && delayedCheckScheduledForSession !== finishedSessionId) {
        delayedCheckScheduledForSession = finishedSessionId;
        verificationPhase = "rechecking";
        clearDelayedCheck();
        delayedCheckTimer = setTimeout(() => {
          delayedCheckTimer = undefined;
          if (destroyed || trackedSessionId !== finishedSessionId) return;
          awaitingRescanForSession = finishedSessionId;
          sawScanningForSession = false;
          verificationPhase = "verifying";
          onRescan();
        }, DELAYED_RECHECK_MS);
        return;
      }
      verificationPhase = "verified";
    });
  });

  onDestroy(() => {
    destroyed = true;
    clearTimeout(copyTimer);
    clearDelayedCheck();
    launchController?.abort();
  });

  function triggerManualRescan() {
    clearDelayedCheck();
    if (trackedSessionId && trackedSessionStatus === "exited") {
      awaitingRescanForSession = trackedSessionId;
      sawScanningForSession = false;
      delayedCheckScheduledForSession = trackedSessionId;
      verificationPhase = "verifying";
    }
    onRescan();
  }

  async function copyPrompt() {
    if (!repoPath || copying) return;
    const text = prompt;
    copying = true;
    copied = false;
    failure = null;
    const ok = await copyText(text);
    if (destroyed) return;
    copying = false;
    if (prompt !== text) return;
    if (ok) {
      copied = true;
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => { copied = false; }, 1800);
    } else {
      failure = describeFailure({ verb: "copy", object: "the prompt" }, "Select and copy it from the preview.");
      previewOpen = true;
    }
  }

  async function runAgent(launcher: PromptLauncher) {
    if (!repoPath || launching) return;
    launching = true;
    failure = null;
    notice = null;
    launchController = new AbortController();
    try {
      const opened = terminalLaunchRequests.request(repoPath, launcher, prompt, launchController.signal);
      repoStore.setTerminalOpen(true);
      await opened;
      if (!destroyed) {
        onAgentLaunch?.();
        notice = "Agent session opened in the terminal. Coverage will rescan automatically when it exits.";
      }
    } catch (err: unknown) {
      if (!destroyed) failure = describeFailure({ verb: "run", object: "the agent" }, err);
    } finally {
      if (!destroyed) launching = false;
    }
  }

  const verificationToneClass = $derived.by(() => {
    if (!verificationDelta || verificationDelta.unchanged) return "text-textMuted";
    if (verificationDelta.overall.percentageDelta > 0 || verificationDelta.overall.linesHitDelta > 0) return "text-ok";
    if (verificationDelta.overall.percentageDelta < 0 || verificationDelta.overall.linesHitDelta < 0) return "text-danger";
    return "text-textMuted";
  });
</script>

<!--
  One toolbar line, not a four-row card.

  This is an action bar, and it was laid out as a feature panel: a heading, a
  subtitle restating the two buttons beside it, then the focus toggle and the
  preview disclosure each on a row of its own. Standing permanently above the
  coverage data, that cost about a hundred pixels to say what the buttons
  already say. The heading is now the button's own label, the subtitle is its
  tooltip, and the preview stays a `<details>` — a chip on this row when
  closed, a full-width panel when open.
-->
<section aria-label="Generate coverage with a coding agent" class="shrink-0 bg-surface/40 px-4 py-1.5 font-sans max-h-[45%] overflow-y-auto">
  <div class="flex flex-wrap items-center gap-x-2 gap-y-1.5">
    <Terminal size={13} class="shrink-0 text-textMuted" />
    <span class="gp-label shrink-0">Agent</span>
    <select aria-label="Coverage coding agent" bind:value={launcher} class="gp-select max-w-40">
      {#each PROMPT_LAUNCHERS as kind (kind)}<option value={kind}>{PROVIDER_LABELS[kind]}</option>{/each}
    </select>
    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      aria-label={`Run in ${PROVIDER_LABELS[launcher]}`}
      title="Runs in Waylode’s terminal with this repository as the working directory"
      disabled={!repoPath || launching}
      onclick={() => void runAgent(launcher)}
    >
      {#if launching}<LoaderCircle size={12} class="animate-spin" />{:else}<Terminal size={12} />{/if} {actionLabel}
    </button>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      title="Copy the prompt for an agent session you already have open"
      disabled={!repoPath || copying}
      onclick={() => void copyPrompt()}
      aria-label={copied ? "Agent prompt copied" : "Copy agent prompt"}
    >
      {#if copying}<LoaderCircle size={12} class="animate-spin" />{:else if copied}<Check size={12} />{:else}<Clipboard size={12} />{/if}
      {copied ? "Copied" : "Copy prompt"}
    </button>
    {#if focus}
      <span class="gp-chip min-w-0" data-tone="neutral" title="Scope the prompt to {focus.file.path}">
        <Checkbox id={focusId} ariaLabel="Focus on {focus.file.path}" checked={selectedScope} onchange={(next) => { selectedScope = next; }} />
        <label for={focusId} class="min-w-0 cursor-pointer truncate hover:text-textPrimary">Focus on {focus.file.path}</label>
      </span>
    {/if}
    <!-- Full width only while open, so the closed disclosure costs this row's
         tail rather than a row of its own. -->
    <details class="text-meta {previewOpen ? 'w-full' : 'ml-auto shrink-0'}" bind:open={previewOpen}>
      <summary class="gp-chip w-fit cursor-pointer hover:text-textPrimary" data-tone="neutral" data-kind="label">Preview prompt</summary>
      <p class="my-2 text-textMuted">Includes this checkout’s path, accepted report locations and coverage snapshot. The agent runs tests using its configured permissions; artifacts appear after Rescan.</p>
      <textarea aria-label="Coverage agent prompt" readonly value={prompt} spellcheck={false} class="gp-field gp-field-multi h-48 w-full resize-y p-3 font-mono text-meta leading-relaxed"></textarea>
    </details>
  </div>
  {#if recentSession}
    <div class="mt-1.5 flex flex-wrap items-center gap-2 text-meta" data-coverage-agent-session>
      <span class="text-textMuted">{PROVIDER_LABELS[recentSession.launcher]} session: {recentSession.status}</span>
      <button type="button" class="gp-btn" data-size="sm" onclick={() => { repoStore.setTerminalOpen(true); recentSession?.reveal(); }}>View agent session</button>
      <button type="button" class="gp-btn" data-size="sm" disabled={scanning} onclick={triggerManualRescan}><RefreshCw size={11} /> Rescan results</button>
      {#if verificationPhase === "verifying"}
        <span role="status" class="inline-flex items-center gap-1 text-textMuted" data-coverage-verification="verifying">
          <LoaderCircle size={11} class="animate-spin" /> Verifying coverage…
        </span>
      {:else if verificationPhase === "rechecking"}
        <span role="status" class="text-textMuted" data-coverage-verification="rechecking">
          Coverage unchanged — rechecking in 2s…
        </span>
      {:else if verificationPhase === "failed"}
        <span role="status" class="text-danger" data-coverage-verification="failed">
          Verification scan failed. Click Rescan results to retry.
        </span>
      {:else if verificationPhase === "verified"}
        {#if verificationDelta}
          {#if verificationDelta.unchanged}
            <span role="status" class="text-textMuted tabular-nums" data-coverage-verification="unchanged">
              No coverage change ({formatBeforeAfterRange(verificationDelta.overall)})
            </span>
          {:else}
            <span role="status" class="tabular-nums {verificationToneClass}" data-coverage-verification="verified">
              Verified: {formatDeltaCompact(verificationDelta.overall)} ({formatBeforeAfterRange(verificationDelta.overall)}){#if selectedScope && verificationDelta.focusedFile} · {verificationDelta.focusedFile.path}: {formatDeltaCompact(verificationDelta.focusedFile)}{/if}
            </span>
          {/if}
        {:else}
          <span role="status" class="text-textMuted" data-coverage-verification="verified">Coverage rescanned after exit.</span>
        {/if}
      {:else if recentSession.status === "starting" || recentSession.status === "running"}
        <span class="text-textMuted">Coverage rescans automatically when the session exits.</span>
      {:else}
        <span class="text-textMuted">Session status does not verify coverage. Rescan after the report is written.</span>
      {/if}
    </div>
  {/if}
  {#if !repoPath}<p class="mt-1.5 text-meta text-textMuted">Open a repository to generate its coverage prompt.</p>{/if}
  {#if launching}<p role="status" class="mt-1.5 text-meta text-textMuted">Opening agent terminal…</p>{/if}
  {#if copied}<p role="status" class="sr-only">Agent prompt copied</p>{/if}
  {#if failure}
    <div class="mt-1.5">
      <div role="alert" class="gp-notice text-meta" data-tone="danger">{failure.headline}{#if failure.detail} {failure.detail}{/if}</div>
    </div>
  {/if}
  {#if notice && !recentSession}<p role="status" class="mt-1.5 text-meta text-textMuted">{notice}</p>{/if}
</section>
