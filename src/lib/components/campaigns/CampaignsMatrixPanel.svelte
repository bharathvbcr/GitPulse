<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Award from "@lucide/svelte/icons/award";
  import Copy from "@lucide/svelte/icons/copy";
  import CircleHelp from "@lucide/svelte/icons/circle-help";
  import Download from "@lucide/svelte/icons/download";
  import FileDiff from "@lucide/svelte/icons/file-diff";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import Play from "@lucide/svelte/icons/play";
  import Plus from "@lucide/svelte/icons/plus";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import Scale from "@lucide/svelte/icons/scale";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import Trophy from "@lucide/svelte/icons/trophy";
  import Workflow from "@lucide/svelte/icons/workflow";
  import X from "@lucide/svelte/icons/x";
  import XCircle from "@lucide/svelte/icons/x-circle";
  import { fade, scale } from "svelte/transition";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { createFailureQuestions, type FailureQuestion } from "../../trace/failureAnalysis";
  import {
    applyBestOfNRaceUpdate,
    BEST_OF_N_PROVIDERS,
    applyCampaignUpdate,
    BEST_OF_N_UPDATED_EVENT,
    CAMPAIGN_UPDATED_EVENT,
    cancelBestOfNRace,
    cancelCampaign,
    compareBestOfNRace,
    candidateCiChip,
    computeCampaignDagLayers,
    createCampaign,
    exportCampaignReplayBundle,
    formatDurationMs,
    formatPromotionOutcome,
    getBestOfNCandidateCompareDiff,
    getBestOfNCandidateCompareFiles,
    getCandidatePromotionState,
    landCampaign,
    listBestOfNRaces,
    listCampaigns,
    MAX_RACE_CANDIDATES,
    MIN_RACE_CANDIDATES,
    normalizeCandidateSpecs,
    promoteBestOfNWinner,
    startBestOfNRace,
    startCampaign,
    syncMatrixWithRaceUpdate,
    uncommittedLabel,
    verifyBestOfNCandidate,
    type BestOfNCandidateSpec,
    type BestOfNRaceView,
    type BestOfNUpdatedEvent,
    type CampaignDagView,
    type CampaignNodeSpec,
    type CampaignUpdatedEvent,
    type ComparisonMatrix,
    type ComparisonRow,
    type ReplayBundleExport,
  } from "../../campaigns/client";
  import { canCancelRace, confirmCancelRace, savedLaneNotes } from "../../campaigns/retiredLanes";
  import {
    agreedCampaign,
    campaignConsentText,
    raceConsentText,
  } from "../../campaigns/raceConsent";
  import type { CompareFiles } from "../../diff/compareTypes";
  import { createListenerTracker } from "../../dom/listenerTracker";
  import { portal } from "../../dom/portal";
  import { isTauri } from "../../platform";
  import type { DiffPayload } from "../../repos/storeTypes";
  import { currentRepoPath } from "../../stores/repoStore";
  import { copyText } from "../../desktop/clipboard";
  import { trapFocus } from "../../ui/focusTrap";
  import { formatError } from "../../ui/formatError";
  import { LAYERS } from "../../ui/layers";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../../ui/transitions";
  import Checkbox from "../Checkbox.svelte";
  import SettledFiles from "../SettledFiles.svelte";
  import FailureAnswer from "./FailureAnswer.svelte";
  import type { AutoResolvedFile } from "../../branches/types";

  let {
    active = true,
    initialTab = "campaigns",
  }: { active?: boolean; initialTab?: "campaigns" | "races" } = $props();

  let selectedTab = $state<"campaigns" | "races" | null>(null);
  const tab = $derived(selectedTab ?? initialTab);
  let campaigns = $state<CampaignDagView[]>([]);
  let races = $state<BestOfNRaceView[]>([]);
  let matrices = $state<Record<string, ComparisonMatrix>>({});
  let verifyingKey = $state<string | null>(null);
  let comparingRaceId = $state<string | null>(null);
  let cancellingRaceId = $state<string | null>(null);
  let inspectedRaceId = $state<string | null>(null);
  let inspectedCandidateId = $state<string | null>(null);
  let inspectedCandidateLabel = $state<string>("");
  let inspectedBranch = $state<string>("");
  let inspectedBaseOid = $state<string>("");
  let inspectedWorktreePath = $state<string | null>(null);
  let inspectedFiles = $state<CompareFiles | null>(null);
  let inspectedSelectedFile = $state<string | null>(null);
  let inspectedDiff = $state<DiffPayload | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let loading = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let warning = $state<string | null>(null);
  /** The files a promotion settled by rule, shown with its `warning`. */
  let settled = $state<AutoResolvedFile[]>([]);
  let notice = $state<string | null>(null);
  let replayExport = $state<ReplayBundleExport | null>(null);
  /** The step whose "Why did this fail?" is open, and its answer. */
  let why = $state.raw<FailureQuestion | null>(null);
  const questions = createFailureQuestions((question) => (why = question));

  // Campaign creator state
  let campTitle = $state("");
  // Per-campaign consent: every step's agent runs preapproved, so each start
  // needs its own tick, which holds for exactly the campaign it was given for.
  // Cleared before awaiting so it never carries over.
  let agreedCampaignKey = $state<string | null>(null);
  let startingCampaignId = $state<string | null>(null);
  let cancellingCampaignKey = $state<string | null>(null);
  let landingCampaignId = $state<string | null>(null);
  let draftNodes = $state<CampaignNodeSpec[]>([
    { id: "impl", title: "Implement change", task_id: null, depends_on: [], launcher: "claude", role: "author" },
    { id: "verify", title: "Adversarial review", task_id: null, depends_on: ["impl"], launcher: "codex", role: "verifier" },
  ]);

  // Best-of-N race creator state
  let raceTitle = $state("");
  let racePrompt = $state("");
  let raceCandidates = $state<BestOfNCandidateSpec[]>([
    { label: "Claude Sonnet", provider: "claude", model: "sonnet" },
    { label: "Codex", provider: "codex", model: null },
  ]);
  // Per-race consent: no candidate asks before each step, so each race needs its
  // own tick. The tick holds for exactly the race it was given for: any change
  // to that race takes it away, also one that is changed back, and so does a start.
  const raceOnScreen = $derived(
    JSON.stringify([$currentRepoPath, raceTitle, racePrompt, raceCandidates]),
  );
  let agreedRace = $state<string | null>(null);
  const raceConsent = $derived(agreedRace !== null && agreedRace === raceOnScreen);
  $effect.pre(() => {
    void raceOnScreen;
    agreedRace = null;
  });

  interface PendingPromotion {
    raceId: string;
    raceTitle: string;
    baseOid: string;
    candidateId: string;
    candidateLabel: string;
    branch: string;
    dirtyFiles: number;
    losingCount: number;
    overrideCi: boolean;
  }

  let pendingPromotion = $state<PendingPromotion | null>(null);
  let overrideCiConfirmed = $state(false);

  let refreshGuard: AsyncGuard | null = null;
  let diffGuard: AsyncGuard | null = null;
  let eventCompareGuard: AsyncGuard | null = null;
  let lastRepoPath: string | null | undefined = undefined;

  function resetRepoState() {
    refreshGuard?.cancel();
    refreshGuard = null;
    eventCompareGuard?.cancel();
    eventCompareGuard = null;
    campaigns = [];
    races = [];
    matrices = {};
    replayExport = null;
    questions.close();
    error = null;
    warning = null;
    notice = null;
    verifyingKey = null;
    comparingRaceId = null;
    cancellingRaceId = null;
    startingCampaignId = null;
    cancellingCampaignKey = null;
    landingCampaignId = null;
    agreedCampaignKey = null;
    loading = false;
    busy = false;
    pendingPromotion = null;
    overrideCiConfirmed = false;
    closeDiffInspector();
  }

  async function refresh() {
    const repo = $currentRepoPath;
    if (!repo) return;
    refreshGuard?.cancel();
    const guard = createAsyncGuard();
    refreshGuard = guard;
    loading = true;
    error = null;
    try {
      const [nextCampaigns, nextRaces] = await Promise.all([
        listCampaigns(repo),
        listBestOfNRaces(repo),
      ]);
      if (!guard.isLive() || $currentRepoPath !== repo) return;
      campaigns = nextCampaigns;
      races = nextRaces;
      const nextMatrices: Record<string, ComparisonMatrix> = {};
      if (nextRaces.length > 0) {
        const settled = await Promise.allSettled(
          nextRaces.map((r) => compareBestOfNRace(repo, r.id)),
        );
        if (!guard.isLive() || $currentRepoPath !== repo) return;
        for (const result of settled) {
          if (result.status === "fulfilled") {
            nextMatrices[result.value.race_id] = result.value;
          }
        }
      }
      matrices = nextMatrices;
    } catch (err) {
      if (guard.isLive() && $currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if (guard.isLive()) {
        loading = false;
      }
    }
  }

  async function refreshMatrixForEvent(repo: string, raceId: string) {
    eventCompareGuard?.cancel();
    const guard = createAsyncGuard();
    eventCompareGuard = guard;
    try {
      const matrix = await compareBestOfNRace(repo, raceId);
      if (!guard.isLive() || $currentRepoPath !== repo) return;
      matrices = { ...matrices, [raceId]: matrix };
      applyMatrixToRaces(matrix);
    } catch {
      // Best-effort background matrix refresh on live event.
    }
  }

  function handleCampaignUpdated(payload: CampaignUpdatedEvent) {
    const repo = $currentRepoPath;
    const eventRepo = payload.repo_path || payload.campaign.repo_path;
    if (!repo || eventRepo !== repo) return;
    campaigns = applyCampaignUpdate(campaigns, payload.campaign);
  }

  function handleBestOfNUpdated(payload: BestOfNUpdatedEvent) {
    const repo = $currentRepoPath;
    const eventRepo = payload.repo_path || payload.race.repo_path;
    if (!repo || eventRepo !== repo) return;
    races = applyBestOfNRaceUpdate(races, payload.race);
    matrices = syncMatrixWithRaceUpdate(matrices, payload.race);
    if (
      (payload.race.status === "cancelled" || payload.race.status === "promoted") &&
      inspectedRaceId === payload.race.id
    ) {
      closeDiffInspector();
    }
    if (
      (payload.race.status === "cancelled" || payload.race.status === "promoted") &&
      pendingPromotion?.raceId === payload.race.id
    ) {
      closePromoteDialog(true);
    }
    if (payload.race.status === "ready_for_selection") {
      void refreshMatrixForEvent(repo, payload.race.id);
    }
  }

  $effect(() => {
    const repo = $currentRepoPath;
    const isActive = active;
    if (repo !== lastRepoPath) {
      lastRepoPath = repo;
      untrack(() => resetRepoState());
    }
    if (isActive && repo) {
      untrack(() => {
        void refresh();
      });
    }
  });

  onMount(() => {
    const listeners = createListenerTracker();
    if (isTauri()) {
      void listen<BestOfNUpdatedEvent>(BEST_OF_N_UPDATED_EVENT, (event) => {
        handleBestOfNUpdated(event.payload);
      })
        .then((unlisten) => listeners.track(unlisten))
        .catch(() => {});
      void listen<CampaignUpdatedEvent>(CAMPAIGN_UPDATED_EVENT, (event) => {
        handleCampaignUpdated(event.payload);
      })
        .then((unlisten) => listeners.track(unlisten))
        .catch(() => {});
    }
    return () => {
      listeners.dispose();
      refreshGuard?.cancel();
      diffGuard?.cancel();
      eventCompareGuard?.cancel();
      questions.close();
    };
  });

  // A campaign is one chain ending in the verifier, so a new step goes before it.
  function addDraftNode() {
    const idx = draftNodes.length + 1;
    const added: CampaignNodeSpec = {
      id: `step-${idx}`,
      title: `Step ${idx}`,
      task_id: null,
      depends_on: [],
      launcher: "claude",
      role: "author",
    };
    draftNodes = [...draftNodes.slice(0, -1), added, ...draftNodes.slice(-1)];
  }

  function chained(nodes: CampaignNodeSpec[]): CampaignNodeSpec[] {
    return nodes.map((node, i) => ({ ...node, depends_on: i > 0 ? [nodes[i - 1]!.id] : [] }));
  }

  function consentKey(campaign: CampaignDagView): string {
    return JSON.stringify([$currentRepoPath, campaign.id, agreedCampaign(campaign)]);
  }

  async function handleCreateCampaign(event: SubmitEvent) {
    event.preventDefault();
    const repo = $currentRepoPath;
    if (!repo || !campTitle.trim()) return;
    busy = true;
    error = null;
    notice = null;
    try {
      const created = await createCampaign(repo, campTitle.trim(), 1, chained(draftNodes));
      if ($currentRepoPath !== repo) return;
      campaigns = applyCampaignUpdate(campaigns, created);
      campTitle = "";
      notice = `Created campaign "${created.title}". Read its steps, tick the consent box and press Start.`;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo) {
        busy = false;
      }
    }
  }

  async function handleStartCampaign(campaign: CampaignDagView) {
    const repo = $currentRepoPath;
    if (!repo || agreedCampaignKey !== consentKey(campaign)) return;
    agreedCampaignKey = null;
    busy = true;
    startingCampaignId = campaign.id;
    error = null;
    notice = null;
    try {
      const started = await startCampaign(repo, campaign.id, agreedCampaign(campaign), true);
      if ($currentRepoPath !== repo) return;
      campaigns = applyCampaignUpdate(campaigns, started);
      notice = `Started campaign "${started.title}".`;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo) {
        busy = false;
        startingCampaignId = null;
      }
    }
  }

  async function handleCancelCampaign(campaignId: string, nodeId?: string) {
    const repo = $currentRepoPath;
    if (!repo) return;
    const key = nodeId ? `${campaignId}:${nodeId}` : campaignId;
    busy = true;
    cancellingCampaignKey = key;
    error = null;
    notice = null;
    try {
      const cancelled = await cancelCampaign(repo, campaignId, nodeId ?? null);
      if ($currentRepoPath !== repo) return;
      campaigns = applyCampaignUpdate(campaigns, cancelled);
      notice = nodeId
        ? `Cancelled node "${nodeId}" in campaign "${cancelled.title}".`
        : `Cancelled campaign "${cancelled.title}".`;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo) {
        busy = false;
        cancellingCampaignKey = null;
      }
    }
  }

  async function handleLandCampaign(campaignId: string) {
    const repo = $currentRepoPath;
    if (!repo) return;
    busy = true;
    landingCampaignId = campaignId;
    error = null;
    notice = null;
    try {
      const landed = await landCampaign(repo, campaignId);
      if ($currentRepoPath !== repo) return;
      campaigns = applyCampaignUpdate(campaigns, landed);
      notice = `Landed campaign "${landed.title}".`;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo) {
        busy = false;
        landingCampaignId = null;
      }
    }
  }

  async function handleExportReplay(campaignId: string, nodeId: string) {
    const repo = $currentRepoPath;
    if (!repo) return;
    busy = true;
    error = null;
    try {
      const exported = await exportCampaignReplayBundle(repo, campaignId, nodeId);
      if ($currentRepoPath !== repo) return;
      replayExport = exported;
      notice = `Exported replay bundle ${exported.bundle_id}. It holds the prompt, the reply, the tool calls and the diff. ${exported.redacted_secrets_count} known secret(s) were removed; read it before you share it.`;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo) {
        busy = false;
      }
    }
  }

  const whyButtonId = (campaignId: string, nodeId: string) => `why-${campaignId}-${nodeId}`;

  function askWhy(campaignId: string, nodeId: string, title: string) {
    const repo = $currentRepoPath;
    if (repo) void questions.ask(repo, { campaignId, nodeId, title });
  }

  /** Focus goes back to the button that opened the answer, which has the close button in it. */
  function closeWhy({ campaignId, nodeId }: FailureQuestion) {
    questions.close();
    document.getElementById(whyButtonId(campaignId, nodeId))?.focus();
  }

  function addCandidateSpec() {
    if (raceCandidates.length >= MAX_RACE_CANDIDATES) return;
    const n = raceCandidates.length + 1;
    raceCandidates = [...raceCandidates, { label: `Candidate ${n}`, provider: "claude", model: null }];
  }

  function removeCandidateSpec(index: number) {
    if (raceCandidates.length <= MIN_RACE_CANDIDATES) return;
    raceCandidates = raceCandidates.filter((_, idx) => idx !== index);
  }

  async function handleStartRace(event: SubmitEvent) {
    event.preventDefault();
    const repo = $currentRepoPath;
    if (!repo || !raceTitle.trim() || !racePrompt.trim() || !raceConsent) return;
    const acknowledged = raceConsent;
    agreedRace = null;
    busy = true;
    error = null;
    notice = null;
    try {
      const normalized = normalizeCandidateSpecs(raceCandidates);
      const created = await startBestOfNRace(
        repo,
        raceTitle.trim(),
        racePrompt.trim(),
        normalized,
        acknowledged,
      );
      if ($currentRepoPath !== repo) return;
      races = [created, ...races];
      raceTitle = "";
      racePrompt = "";
      notice = `Started Best-of-${created.candidates.length} race "${created.title}".`;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo) {
        busy = false;
      }
    }
  }

  function applyMatrixToRaces(matrix: ComparisonMatrix) {
    const byId = new Map<string, ComparisonRow>(matrix.rows.map((row) => [row.candidate_id, row]));
    races = races.map((race) => {
      if (race.id !== matrix.race_id) return race;
      return {
        ...race,
        candidates: race.candidates.map((cand) => {
          const row = byId.get(cand.id);
          if (!row) return cand;
          return {
            ...cand,
            status: row.status,
            ci_passed: row.ci_passed,
            ci_narrowed: row.ci_narrowed,
            own_checks: row.own_checks,
            edits_withheld: row.edits_withheld,
            files_changed: row.files_changed,
            insertions: row.insertions,
            deletions: row.deletions,
            dirty_files: row.dirty_files,
            dirty_unknown: row.dirty_unknown,
            duration_ms: row.duration_ms,
            cost_usd: row.cost_usd,
            score: row.score,
          };
        }),
      };
    });
  }

  async function handleCompareRace(raceId: string) {
    const repo = $currentRepoPath;
    if (!repo) return;
    comparingRaceId = raceId;
    error = null;
    try {
      const matrix = await compareBestOfNRace(repo, raceId);
      if ($currentRepoPath !== repo) return;
      matrices = { ...matrices, [raceId]: matrix };
      applyMatrixToRaces(matrix);
      notice = `Refreshed comparison matrix for "${matrix.title}".`;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo && comparingRaceId === raceId) {
        comparingRaceId = null;
      }
    }
  }

  async function handleVerifyCandidate(raceId: string, candidateId: string) {
    const repo = $currentRepoPath;
    if (!repo) return;
    const key = `${raceId}:${candidateId}`;
    verifyingKey = key;
    error = null;
    notice = null;
    try {
      const matrix = await verifyBestOfNCandidate(repo, raceId, candidateId);
      if ($currentRepoPath !== repo) return;
      matrices = { ...matrices, [raceId]: matrix };
      applyMatrixToRaces(matrix);
      const row = matrix.rows.find((r) => r.candidate_id === candidateId);
      notice = row
        ? `Verified ${row.label}: ${row.ci_summary} (rank #${row.rank}).`
        : `Verified candidate ${candidateId}.`;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo && verifyingKey === key) {
        verifyingKey = null;
      }
    }
  }

  async function handleCancelRace(race: BestOfNRaceView) {
    const repo = $currentRepoPath;
    if (!repo) return;
    const raceId = race.id;
    if (!(await confirmCancelRace(repo, race))) return;
    if ($currentRepoPath !== repo) return;
    cancellingRaceId = raceId;
    error = null;
    warning = null;
    notice = null;
    try {
      const updated = await cancelBestOfNRace(repo, raceId);
      if ($currentRepoPath !== repo) return;
      races = races.map((r) => (r.id === updated.id ? updated : r));
      if (inspectedRaceId === raceId) {
        closeDiffInspector();
      }
      if (pendingPromotion?.raceId === raceId) {
        closePromoteDialog(true);
      }
      notice =
        updated.status === "promoted"
          ? `Removed the remaining worktrees of race "${updated.title}".`
          : `Cancelled race "${updated.title}" and retired all candidate worktrees.`;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo && cancellingRaceId === raceId) {
        cancellingRaceId = null;
      }
    }
  }

  function closeDiffInspector() {
    diffGuard?.cancel();
    diffGuard = null;
    inspectedRaceId = null;
    inspectedCandidateId = null;
    inspectedCandidateLabel = "";
    inspectedBranch = "";
    inspectedBaseOid = "";
    inspectedWorktreePath = null;
    inspectedFiles = null;
    inspectedSelectedFile = null;
    inspectedDiff = null;
    diffError = null;
    diffLoading = false;
  }

  async function handleInspectCandidateDiff(race: BestOfNRaceView, row: ComparisonRow) {
    const repo = $currentRepoPath;
    if (!repo) return;
    if (inspectedRaceId === race.id && inspectedCandidateId === row.candidate_id) {
      closeDiffInspector();
      return;
    }
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    const candidate = race.candidates.find((c) => c.id === row.candidate_id);
    const worktreePath = candidate?.worktree_path || undefined;
    inspectedRaceId = race.id;
    inspectedCandidateId = row.candidate_id;
    inspectedCandidateLabel = row.label;
    inspectedBranch = row.branch;
    inspectedBaseOid = race.base_oid;
    inspectedWorktreePath = worktreePath ?? null;
    inspectedSelectedFile = null;
    inspectedFiles = null;
    inspectedDiff = null;
    diffError = null;
    diffLoading = true;
    try {
      const [files, diff] = await Promise.all([
        getBestOfNCandidateCompareFiles(repo, race.base_oid, row.branch, worktreePath),
        getBestOfNCandidateCompareDiff(repo, race.base_oid, row.branch, undefined, worktreePath),
      ]);
      if (!guard.isLive() || $currentRepoPath !== repo) return;
      inspectedFiles = files;
      inspectedDiff = diff;
    } catch (err) {
      if (guard.isLive() && $currentRepoPath === repo) {
        diffError = formatError(err);
      }
    } finally {
      if (guard.isLive()) {
        diffLoading = false;
      }
    }
  }

  async function handleSelectDiffFile(filePath: string | null) {
    const repo = $currentRepoPath;
    const baseOid = inspectedBaseOid;
    const branch = inspectedBranch;
    if (!repo || !baseOid || !branch) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    inspectedSelectedFile = filePath;
    diffLoading = true;
    diffError = null;
    try {
      const diff = await getBestOfNCandidateCompareDiff(
        repo,
        baseOid,
        branch,
        filePath ?? undefined,
        inspectedWorktreePath ?? undefined,
      );
      if (!guard.isLive() || $currentRepoPath !== repo) return;
      inspectedDiff = diff;
    } catch (err) {
      if (guard.isLive() && $currentRepoPath === repo) {
        diffError = formatError(err);
      }
    } finally {
      if (guard.isLive()) {
        diffLoading = false;
      }
    }
  }

  function diffLineClass(line: string): string {
    if (line.startsWith("+") && !line.startsWith("+++")) return "text-ok";
    if (line.startsWith("-") && !line.startsWith("---")) return "text-danger";
    if (line.startsWith("@@")) return "text-accent";
    return "text-textMuted";
  }

  function displayRows(race: BestOfNRaceView): ComparisonRow[] {
    const matrix = matrices[race.id];
    if (matrix && matrix.rows.length > 0) {
      return matrix.rows;
    }
    return race.candidates.map((c, idx) => ({
      rank: idx + 1,
      candidate_id: c.id,
      label: c.label,
      provider: c.provider,
      model: c.model,
      branch: c.branch,
      status: c.status,
      ci_passed: c.ci_passed,
      ci_narrowed: c.ci_narrowed,
      own_checks: c.own_checks,
      edits_withheld: c.edits_withheld,
      ci_summary: c.ci_passed === true ? (c.ci_narrowed ? "affected tests only" : "CI passed") : c.ci_passed === false ? "CI failed" : (c.own_checks ?? "not verified"),
      files_changed: c.files_changed,
      insertions: c.insertions,
      deletions: c.deletions,
      dirty_files: c.dirty_files ?? 0,
      dirty_unknown: c.dirty_unknown ?? false,
      duration_ms: c.duration_ms,
      cost_usd: c.cost_usd,
      score: c.score,
      rationale: "Run Compare Matrix or Verify CI to inspect score rationale.",
    }));
  }

  function openPromoteDialog(
    race: BestOfNRaceView,
    row: ComparisonRow,
    overrideCi: boolean,
  ) {
    const losingCount = race.candidates.filter(
      (cand) => cand.id !== row.candidate_id && cand.status !== "retired",
    ).length;
    pendingPromotion = {
      raceId: race.id,
      raceTitle: race.title,
      baseOid: race.base_oid,
      candidateId: row.candidate_id,
      candidateLabel: row.label,
      branch: row.branch,
      dirtyFiles: row.dirty_files ?? 0,
      losingCount,
      overrideCi,
    };
    overrideCiConfirmed = false;
  }

  function closePromoteDialog(force = false) {
    if (busy && !force) return;
    pendingPromotion = null;
    overrideCiConfirmed = false;
  }

  async function confirmPromoteWinner() {
    const target = pendingPromotion;
    if (!target || busy) return;
    if (target.overrideCi && !overrideCiConfirmed) return;
    await handlePromoteWinner(
      target.raceId,
      target.candidateId,
      target.overrideCi ? false : undefined,
    );
    closePromoteDialog(true);
  }

  async function handlePromoteWinner(
    raceId: string,
    candidateId: string,
    requireCiPass?: boolean,
  ) {
    const repo = $currentRepoPath;
    if (!repo) return;
    busy = true;
    error = null;
    warning = null;
    notice = null;
    try {
      const { race: updated, report } = await promoteBestOfNWinner(
        repo,
        raceId,
        candidateId,
        requireCiPass,
      );
      if ($currentRepoPath !== repo) return;
      races = races.map((r) => (r.id === updated.id ? updated : r));
      const refreshed = await compareBestOfNRace(repo, raceId).catch(() => null);
      if ($currentRepoPath !== repo) return;
      if (refreshed) {
        matrices = { ...matrices, [raceId]: refreshed };
      }
      const outcome = formatPromotionOutcome(updated.title, report);
      notice = outcome.notice;
      warning = outcome.warning;
      settled = outcome.settled;
    } catch (err) {
      if ($currentRepoPath === repo) {
        error = formatError(err);
      }
    } finally {
      if ($currentRepoPath === repo) {
        busy = false;
      }
    }
  }

  function statusTone(status: string): string {
    const s = status.toLowerCase();
    if (["passed", "completed", "done", "winner", "verified", "landed"].includes(s)) return "ok";
    // A waiting step needs the person; a blocked one never ran, because one before it failed.
    if (["interrupted", "imported", "waiting", "blocked"].includes(s)) return "warn";
    if (s === "failed" || s === "error") return "danger";
    if (s === "running" || s === "in_progress") return "accent";
    // Also "cancelled": a person stopped it, so it is no fault and needs nothing.
    return "neutral";
  }
</script>

<section class="gp-card p-4 flex flex-col gap-3" data-testid="campaigns-matrix-panel" aria-label="Campaign DAGs and Best-of-N Races">
  <header class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2">
      <Workflow size={15} class="text-accent" />
      <h3 class="text-xs font-semibold text-textPrimary">Campaign DAGs &amp; Best-of-N Worktree Races</h3>
    </div>
    <div class="flex items-center gap-2">
      <div class="gp-segmented" role="group" aria-label="Orchestration mode">
        <button
          type="button"
          class="gp-seg-btn"
          aria-pressed={tab === "campaigns"}
          data-active={tab === "campaigns"}
          onclick={() => (selectedTab = "campaigns")}
        >
          Campaign DAGs ({campaigns.length})
        </button>
        <button
          type="button"
          class="gp-seg-btn"
          aria-pressed={tab === "races"}
          data-active={tab === "races"}
          onclick={() => (selectedTab = "races")}
        >
          Best-of-N Matrix ({races.length})
        </button>
      </div>
      <button type="button" class="gp-btn" data-size="sm" disabled={loading} onclick={() => void refresh()}>
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
    </div>
  </header>

  {#if error}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if warning}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="promotion-removal-warning">
      <div class="min-w-0 flex-1">
        {warning}
        <SettledFiles files={settled} />
      </div>
    </div>
  {/if}
  {#if notice}
    <div class="gp-notice text-meta" data-tone="ok" role="status" data-testid="promotion-notice">{notice}</div>
  {/if}

  {#if tab === "campaigns"}
    <form class="gp-card p-3 bg-background/60 flex flex-col gap-2" onsubmit={handleCreateCampaign}>
      <div class="flex items-center gap-2 flex-wrap">
        <input
          type="text"
          class="gp-field flex-1"
          placeholder="Campaign title (e.g. Auth refactor + verifier gate)"
          bind:value={campTitle}
          aria-label="Campaign title"
          data-testid="campaign-title-input"
        />
        <button type="button" class="gp-btn" data-size="sm" onclick={addDraftNode}>
          <Plus size={11} />
          <span>Add step</span>
        </button>
        <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy || !campTitle.trim()} data-testid="campaign-create-btn">
          <Play size={11} />
          <span>Create campaign</span>
        </button>
      </div>
      <div class="flex flex-wrap gap-2">
        {#each draftNodes as node, idx (node.id)}
          <div class="gp-card px-2 py-1.5 text-micro flex items-center gap-1.5 bg-surface">
            <input type="text" class="gp-field w-48" bind:value={draftNodes[idx]!.title} aria-label="What this step does" />
            <select class="gp-select" bind:value={draftNodes[idx]!.role} aria-label="Node role">
              <option value="author">author</option>
              <option value="verifier">verifier</option>
            </select>
            <select class="gp-select" bind:value={draftNodes[idx]!.launcher} aria-label="Node launcher">
              {#each BEST_OF_N_PROVIDERS as provider (provider)}
                <option value={provider}>{provider}</option>
              {/each}
            </select>
          </div>
        {/each}
      </div>
      <p class="text-micro text-textMuted">
        Steps run one after the other and the last one is the verifier. It must pass the exact commit that lands.
      </p>
    </form>

    {#if campaigns.length === 0}
      <p class="text-meta text-textMuted">No Campaign DAGs recorded for this repository yet.</p>
    {:else}
      <div class="flex flex-col gap-3">
        {#each campaigns as campaign (campaign.id)}
          {@const layout = computeCampaignDagLayers(campaign.nodes)}
          <div class="gp-card p-3 bg-background/40 flex flex-col gap-2" data-testid="campaign-dag-card">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="text-xs font-medium text-textPrimary">
                {campaign.title}
                <span class="gp-chip ml-1.5" data-tone={statusTone(campaign.status)}>{campaign.status}</span>
              </div>
              <div class="flex items-center gap-2">
                {#if campaign.status === "pending" || campaign.status === "waiting"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={busy || agreedCampaignKey !== consentKey(campaign)}
                    onclick={() => void handleStartCampaign(campaign)}
                    data-testid="campaign-start-btn"
                  >
                    <Play size={10} />
                    <span>{startingCampaignId === campaign.id ? "Starting…" : campaign.status === "waiting" ? "Continue" : "Start"}</span>
                  </button>
                {/if}
                {#if ["running", "pending", "waiting", "imported"].includes(campaign.status)}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy}
                    onclick={() => void handleCancelCampaign(campaign.id)}
                    data-testid="campaign-cancel-btn"
                  >
                    <XCircle size={10} />
                    <span>{cancellingCampaignKey === campaign.id ? "Cancelling…" : "Cancel"}</span>
                  </button>
                {/if}
                {#if campaign.status === "verified"}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={busy}
                    title={`Runs the repository's checks, and with them the changed code, on the verified commit, then fast-forwards ${campaign.target_branch ?? "its branch"} to it`}
                    onclick={() => void handleLandCampaign(campaign.id)}
                    data-testid="campaign-land-btn"
                  >
                    <ShieldCheck size={10} />
                    <span>{landingCampaignId === campaign.id ? "Landing…" : "Land"}</span>
                  </button>
                {/if}
              </div>
            </div>
            {#if campaign.status === "pending" || campaign.status === "waiting"}
              <Checkbox
                label="Run this campaign's agents without asking before each step"
                description={campaignConsentText(campaign)}
                checked={agreedCampaignKey === consentKey(campaign)}
                onchange={(next) => {
                  agreedCampaignKey = next ? consentKey(campaign) : null;
                }}
                testId="campaign-consent-checkbox"
              />
            {/if}
            {#if campaign.notes?.length}
              <ul class="text-micro text-textMuted flex flex-col gap-0.5" data-testid="campaign-notes">
                {#each campaign.notes as line, i (i)}
                  <li class="break-all">{line}</li>
                {/each}
              </ul>
            {/if}
            {#if layout.hasCycle || layout.missingDeps.length > 0}
              <div class="gp-notice text-micro" data-tone="warn">
                DAG integrity warning: {layout.hasCycle ? "cycle detected" : `missing dependencies: ${layout.missingDeps.join(", ")}`}
              </div>
            {/if}
            <div class="flex items-stretch gap-3 overflow-x-auto pb-1">
              {#each layout.layers as layer, layerIdx (`${campaign.id}:${layerIdx}`)}
                <div class="flex flex-col gap-2 min-w-44 max-w-80 shrink-0">
                  <div class="text-micro text-textMuted font-mono">Stage {layerIdx + 1}</div>
                  {#each layer as node (node.id)}
                    <div class="gp-card p-2 bg-surface flex flex-col gap-1" data-testid="campaign-dag-node">
                      <div class="flex items-center justify-between gap-1">
                        <span class="text-xs font-medium text-textPrimary truncate">{node.title}</span>
                        <span class="gp-chip" data-tone={statusTone(node.status)}>{node.status}</span>
                      </div>
                      <div class="text-micro text-textMuted font-mono">
                        {node.role} · {node.launcher}
                        {#if node.depends_on.length > 0}· after {node.depends_on.join(", ")}{/if}
                      </div>
                      {#if node.error}
                        <div role="alert" class="text-micro text-danger wrap-anywhere">{node.error}</div>
                      {/if}
                      <div class="flex flex-wrap items-center gap-1 mt-0.5">
                        {#if node.status === "running" || node.status === "pending"}
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            disabled={busy}
                            onclick={() => void handleCancelCampaign(campaign.id, node.id)}
                            data-testid="campaign-cancel-node-btn"
                            title="Stops the campaign: the later steps need this one"
                          >
                            <XCircle size={10} />
                            <span>{cancellingCampaignKey === `${campaign.id}:${node.id}` ? "Cancelling…" : "Cancel"}</span>
                          </button>
                        {/if}
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={busy}
                          onclick={() => void handleExportReplay(campaign.id, node.id)}
                          data-testid="campaign-export-replay-btn"
                        >
                          <Download size={10} />
                          <span>Export Replay Bundle</span>
                        </button>
                        {#if ["failed", "blocked", "cancelled"].includes(node.status)}
                          {@const open = why?.campaignId === campaign.id && why.nodeId === node.id}
                          <button
                            type="button"
                            id={whyButtonId(campaign.id, node.id)}
                            class="gp-btn relative"
                            data-size="sm"
                            aria-expanded={open}
                            aria-controls={open ? `why-answer-${campaign.id}` : undefined}
                            onclick={() => (open ? questions.close() : askWhy(campaign.id, node.id, node.title))}
                            data-testid="campaign-why-btn"
                          >
                            <CircleHelp size={10} />
                            <span>Why did this fail?<span class="sr-only"> Step {node.title}</span></span>
                          </button>
                        {/if}
                      </div>
                    </div>
                  {/each}
                </div>
              {/each}
            </div>
            {#if why && why.campaignId === campaign.id}
              {@const question = why}
              <FailureAnswer
                id={`why-answer-${campaign.id}`}
                {question}
                onclose={() => closeWhy(question)}
                onretry={() => askWhy(question.campaignId, question.nodeId, question.title)}
              />
            {/if}
          </div>
        {/each}
      </div>
    {/if}

    {#if replayExport}
      <div class="gp-card p-3 bg-background/60 flex flex-col gap-1.5" data-testid="campaign-replay-preview">
        <div class="flex items-center justify-between gap-2 text-xs">
          <span class="font-medium text-textPrimary">
            Replay bundle <code class="font-mono">{replayExport.bundle_id}</code> · base {replayExport.base_sha.slice(0, 8)} · {replayExport.redacted_secrets_count} secret(s) redacted
          </span>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void copyText(replayExport?.bundle_json ?? "")}>
            <Copy size={11} />
            <span>Copy JSON</span>
          </button>
        </div>
        <pre class="text-micro font-mono text-textMuted max-h-36 overflow-auto p-2 rounded bg-surface border border-edge">{replayExport.bundle_json}</pre>
      </div>
    {/if}
  {:else}
    <form class="gp-card p-3 bg-background/60 flex flex-col gap-2" onsubmit={handleStartRace}>
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
        <input type="text" class="gp-field" placeholder="Race title" bind:value={raceTitle} aria-label="Race title" data-testid="race-title-input" />
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={raceCandidates.length >= MAX_RACE_CANDIDATES}
            onclick={addCandidateSpec}
            data-testid="add-candidate-btn"
          >
            <Plus size={11} />
            <span>Add candidate</span>
          </button>
          <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" disabled={busy || !raceTitle.trim() || !racePrompt.trim() || !raceConsent} data-testid="race-start-btn">
            <Play size={11} />
            <span>Start Best-of-{raceCandidates.length}</span>
          </button>
        </div>
      </div>
      <textarea class="gp-field-multi min-h-16" placeholder="Shared prompt across all candidate worktrees…" bind:value={racePrompt} aria-label="Race prompt" data-testid="race-prompt-input"></textarea>
      <Checkbox
        label="Run every candidate preapproved for this race"
        description={raceConsentText(raceCandidates)}
        checked={raceConsent}
        testId="race-consent-checkbox"
        onchange={(next) => {
          agreedRace = next ? raceOnScreen : null;
        }}
      />
      <div class="flex flex-wrap gap-2">
        {#each raceCandidates as candidate, idx (`${idx}`)}
          <div class="gp-card px-2 py-1 text-micro flex items-center gap-1.5 bg-surface" data-testid="race-candidate-row">
            <input type="text" class="gp-field w-28" bind:value={raceCandidates[idx]!.label} aria-label="Candidate label" data-testid="candidate-label-input" />
            <select
              class="gp-select"
              bind:value={raceCandidates[idx]!.provider}
              aria-label="Candidate provider"
              data-testid="candidate-provider-select"
            >
              {#each BEST_OF_N_PROVIDERS as provider (provider)}
                <option value={provider}>{provider}</option>
              {/each}
            </select>
            <input
              type="text"
              class="gp-field w-36"
              placeholder="Model (optional)"
              value={candidate.model ?? ""}
              oninput={(e) => {
                raceCandidates[idx]!.model = (e.currentTarget as HTMLInputElement).value;
              }}
              aria-label="Candidate model"
              data-testid="candidate-model-input"
            />
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={raceCandidates.length <= MIN_RACE_CANDIDATES}
              onclick={() => removeCandidateSpec(idx)}
              aria-label={`Remove candidate ${candidate.label || idx + 1}`}
              data-testid="remove-candidate-btn"
            >
              <X size={11} />
            </button>
          </div>
        {/each}
      </div>
    </form>

    {#if races.length === 0}
      <p class="text-meta text-textMuted">No Best-of-N worktree races started yet.</p>
    {:else}
      <div class="flex flex-col gap-3">
        {#each races as race (race.id)}
          {@const matrix = matrices[race.id]}
          {@const rows = displayRows(race)}
          {@const recommendedRow = matrix?.recommended_winner_id
            ? rows.find((r) => r.candidate_id === matrix.recommended_winner_id)
            : null}
          <div class="gp-card p-3 bg-background/40 flex flex-col gap-2" data-testid="best-of-n-matrix">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                <Trophy size={13} class="text-accent" />
                <span>{race.title}</span>
                <span class="gp-chip" data-tone={statusTone(race.status)}>{race.status}</span>
                {#if recommendedRow && !race.winner_id}
                  <span class="gp-chip" data-tone="ok" data-testid="recommended-winner-badge">
                    <Award size={10} />
                    <span>Recommended: {recommendedRow.label}</span>
                  </span>
                {/if}
              </div>
              <div class="flex items-center gap-2">
                <span class="text-micro text-textMuted">{race.candidates.length} candidates</span>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy || comparingRaceId === race.id}
                  onclick={() => void handleCompareRace(race.id)}
                  data-testid="compare-matrix-btn"
                >
                  <Scale size={11} />
                  <span>{comparingRaceId === race.id ? "Comparing…" : "Compare Matrix"}</span>
                </button>
                {#if canCancelRace(race)}
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="danger"
                    data-size="sm"
                    disabled={busy || cancellingRaceId === race.id}
                    onclick={() => void handleCancelRace(race)}
                    data-testid="cancel-race-btn"
                  >
                    <XCircle size={11} />
                    <span>
                      {#if race.status === "promoted"}
                        {cancellingRaceId === race.id ? "Removing…" : "Remove remaining worktrees"}
                      {:else}
                        {cancellingRaceId === race.id ? "Cancelling…" : "Cancel Race"}
                      {/if}
                    </span>
                  </button>
                {/if}
              </div>
            </div>
            {#each savedLaneNotes(race) as note (note.candidateId)}
              <div class="gp-notice text-micro flex flex-col! items-start! gap-1" data-tone="ok" data-testid="saved-lane-note">
                <span>{note.text}</span>
                {#each note.states as { label, command } (command)}
                  <span class="text-textMuted">{label}:</span>
                  <div class="flex items-center gap-2">
                    <code class="font-mono break-all select-text">{command}</code>
                    <button type="button" class="gp-btn" data-size="sm" onclick={() => void copyText(command)}>
                      <Copy size={11} />
                      <span>Copy</span>
                    </button>
                  </div>
                {/each}
              </div>
            {/each}
            {#if matrix?.tie_break_rule}
              <p class="text-micro text-textMuted" data-testid="matrix-tie-break-rule">
                Ranking rule: {matrix.tie_break_rule}
              </p>
            {/if}
            <div class="overflow-x-auto">
              <table class="w-full text-meta border-collapse">
                <thead>
                  <tr class="text-left text-micro text-textMuted">
                    <th class="py-1.5 pr-3">Rank</th>
                    <th class="py-1.5 pr-3">Candidate</th>
                    <th class="py-1.5 pr-3">Verdict</th>
                    <th class="py-1.5 pr-3">Diff</th>
                    <th class="py-1.5 pr-3">Duration</th>
                    <th class="py-1.5 pr-3">Spend</th>
                    <th class="py-1.5 pr-3">Score</th>
                    <th class="py-1.5 text-right">Action</th>
                  </tr>
                </thead>
                <tbody>
                  {#each rows as c (c.candidate_id)}
                    {@const isVerifying = verifyingKey === `${race.id}:${c.candidate_id}`}
                    {@const isRecommended = matrix?.recommended_winner_id === c.candidate_id}
                    {@const uncommitted = uncommittedLabel(c)}
                    {@const isClosed = race.status === "promoted" || race.status === "cancelled"}
                    {@const promo = getCandidatePromotionState(c)}
                    {@const ciChip = candidateCiChip(c)}
                    <tr class="hover:bg-surfaceHover/40" data-testid="best-of-n-candidate">
                      <td class="py-1.5 pr-3 font-mono text-micro">
                        <span
                          class="gp-chip"
                          data-tone={c.rank === 1 && isRecommended ? "ok" : "neutral"}
                          data-testid="candidate-rank-badge"
                        >
                          #{c.rank}
                        </span>
                      </td>
                      <td class="py-1.5 pr-3">
                        <div class="font-medium text-textPrimary flex items-center gap-1.5">
                          <span>{c.label}</span>
                          {#if isRecommended && !race.winner_id}
                            <span class="gp-chip" data-tone="accent">Top pick</span>
                          {/if}
                        </div>
                        <div class="text-micro text-textMuted font-mono flex items-center gap-1">
                          <GitBranch size={10} />
                          <span>{c.branch} · {c.provider}{c.model ? `/${c.model}` : ""}</span>
                        </div>
                        {#if c.edits_withheld}
                          <div class="text-micro text-textMuted" data-testid="candidate-edits-withheld">
                            Not given permission to edit without asking, because {c.edits_withheld}.
                          </div>
                        {/if}
                      </td>
                      <td class="py-1.5 pr-3">
                        <div class="flex flex-col gap-0.5 items-start">
                          <span class="gp-chip" data-tone={ciChip.tone} data-testid="candidate-ci-chip">
                            {ciChip.label}
                          </span>
                          <span class="text-micro text-textMuted" data-testid="candidate-ci-summary">{c.ci_summary}</span>
                        </div>
                      </td>
                      <td class="py-1.5 pr-3 font-mono text-micro">
                        <div class="flex flex-col gap-0.5 items-start">
                          <span>
                            {c.files_changed}f · <span class="text-ok">+{c.insertions}</span> <span class="text-danger">-{c.deletions}</span>
                          </span>
                          {#if uncommitted}
                            <span class="gp-chip" data-tone="warn" data-testid="candidate-dirty-badge">
                              {uncommitted}
                            </span>
                          {/if}
                        </div>
                      </td>
                      <td class="py-1.5 pr-3 font-mono text-micro">{formatDurationMs(c.duration_ms)}</td>
                      <td class="py-1.5 pr-3 font-mono text-micro">${c.cost_usd.toFixed(3)}</td>
                      <td class="py-1.5 pr-3 font-mono text-micro">
                        <span
                          class="underline decoration-dotted cursor-help"
                          title={c.rationale}
                          aria-label={`Score ${c.score.toFixed(2)}: ${c.rationale}`}
                          data-testid="candidate-score-rationale"
                        >
                          {c.score.toFixed(2)}
                        </span>
                      </td>
                      <td class="py-1.5 text-right">
                        <div class="flex items-center justify-end gap-1.5">
                          {#if !isClosed}
                            <button
                              type="button"
                              class="gp-btn"
                              data-size="sm"
                              disabled={busy}
                              onclick={() => void handleInspectCandidateDiff(race, c)}
                              data-testid="inspect-candidate-diff-btn"
                            >
                              <FileDiff size={11} />
                              <span>
                                {inspectedRaceId === race.id && inspectedCandidateId === c.candidate_id
                                  ? "Hide Diff"
                                  : "Inspect Diff"}
                              </span>
                            </button>
                            <button
                              type="button"
                              class="gp-btn"
                              data-size="sm"
                              disabled={busy || verifyingKey !== null}
                              onclick={() => void handleVerifyCandidate(race.id, c.candidate_id)}
                              data-testid="verify-candidate-btn"
                            >
                              <ShieldCheck size={11} />
                              <span>{isVerifying ? "Verifying…" : "Verify CI"}</span>
                            </button>
                          {/if}
                          {#if race.winner_id === c.candidate_id}
                            <span class="gp-chip" data-tone="ok"><Award size={10} /> Winner</span>
                          {:else if !isClosed}
                            {#if promo.canOverrideCi}
                              <button
                                type="button"
                                class="gp-btn"
                                data-size="sm"
                                disabled={busy || verifyingKey !== null}
                                title="Promote without passing CI (requires confirmation)"
                                onclick={() => openPromoteDialog(race, c, true)}
                                data-testid="promote-override-ci-btn"
                              >
                                Override CI
                              </button>
                            {/if}
                            <button
                              type="button"
                              class="gp-btn"
                              data-variant="primary"
                              data-size="sm"
                              disabled={busy || verifyingKey !== null || !promo.canPromote}
                              title={promo.reason ?? undefined}
                              onclick={() => openPromoteDialog(race, c, false)}
                              data-testid="promote-winner-btn"
                            >
                              Promote Winner
                            </button>
                          {/if}
                        </div>
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
            {#if inspectedRaceId === race.id}
              <div class="gp-card p-3 bg-surface flex flex-col gap-2" data-testid="candidate-diff-drawer">
                <div class="flex items-center justify-between gap-2 flex-wrap">
                  <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5 flex-wrap">
                    <FileDiff size={12} class="text-accent" />
                    <span>Patch diff: {inspectedCandidateLabel}</span>
                    <code class="text-micro font-mono text-textMuted">
                      {inspectedBaseOid.slice(0, 8)}..{inspectedBranch}
                    </code>
                  </div>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    onclick={closeDiffInspector}
                    aria-label="Close diff drawer"
                  >
                    <X size={11} />
                    <span>Close</span>
                  </button>
                </div>

                {#if diffError}
                  <div class="gp-notice text-micro" data-tone="danger" role="alert">{diffError}</div>
                {:else if diffLoading && !inspectedFiles}
                  <p class="text-micro text-textMuted">Loading changed files and unified diff…</p>
                {:else}
                  <div class="grid grid-cols-1 md:grid-cols-3 gap-2">
                    <div class="flex flex-col gap-1 border border-edge rounded p-2 bg-background/60 max-h-64 overflow-y-auto" data-testid="candidate-diff-file-list">
                      <button
                        type="button"
                        class="gp-btn justify-start text-left"
                        data-size="sm"
                        data-variant={inspectedSelectedFile === null ? "primary" : undefined}
                        onclick={() => void handleSelectDiffFile(null)}
                      >
                        All files ({inspectedFiles?.files.length ?? 0})
                      </button>
                      {#if inspectedFiles && inspectedFiles.files.length > 0}
                        {#each inspectedFiles.files as file (file.path)}
                          <button
                            type="button"
                            class="gp-btn justify-between text-left font-mono text-micro"
                            data-size="sm"
                            data-variant={inspectedSelectedFile === file.path ? "primary" : undefined}
                            onclick={() => void handleSelectDiffFile(file.path)}
                          >
                            <span class="truncate">{file.path}</span>
                            <span class="shrink-0 text-textMuted">{file.status_code}</span>
                          </button>
                        {/each}
                      {:else}
                        <p class="text-micro text-textMuted px-1 py-1">No committed file changes yet.</p>
                      {/if}
                    </div>
                    <div class="md:col-span-2 border border-edge rounded p-2 bg-background/60 max-h-64 overflow-auto" data-testid="candidate-diff-patch">
                      {#if diffLoading}
                        <p class="text-micro text-textMuted">Loading patch…</p>
                      {:else if inspectedDiff?.text}
                        {#if inspectedDiff.truncated}
                          <div class="gp-notice text-micro mb-1.5" data-tone="warn">
                            Diff truncated{inspectedDiff.truncation_reason ? `: ${inspectedDiff.truncation_reason}` : "."}
                          </div>
                        {/if}
                        <pre class="text-micro font-mono leading-relaxed whitespace-pre-wrap break-all">{#each inspectedDiff.text.split("\n") as line, lineIdx (`${lineIdx}`)}<span class={`block ${diffLineClass(line)}`}>{line}</span>{/each}</pre>
                      {:else}
                        <p class="text-micro text-textMuted">No patch hunks between base commit and candidate branch.</p>
                      {/if}
                    </div>
                  </div>
                {/if}
              </div>
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  {/if}
</section>

{#if pendingPromotion}
  <div
    use:portal={"body"}
    role="dialog"
    aria-modal="true"
    aria-labelledby="promote-winner-dialog-title"
    aria-describedby="promote-winner-dialog-description"
    aria-busy={busy}
    tabindex="-1"
    in:fade|global={backdropFade()}
    out:fade|global={backdropFadeOut()}
    class="gp-scrim bg-black/40 flex items-center justify-center p-4 gp-gpu"
    style="z-index: {LAYERS.MODAL}"
    data-testid="promote-winner-dialog"
    onclick={(event) => event.target === event.currentTarget && closePromoteDialog()}
    onkeydown={(event) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        closePromoteDialog();
      }
    }}
  >
    <div
      use:trapFocus
      in:scale|global={cardScale()}
      out:scale|global={cardScaleOut()}
      class="gp-card gp-gpu w-full max-w-md rounded-2xl shadow-float flex flex-col overflow-hidden text-textPrimary text-xs"
    >
      <div class="px-5 pt-4 pb-3 flex items-center justify-between gap-3">
        <h2 id="promote-winner-dialog-title" class="text-sm font-semibold text-textPrimary">
          Confirm winner promotion
        </h2>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="md"
          aria-label="Close promotion dialog"
          disabled={busy}
          onclick={() => closePromoteDialog()}
          data-testid="close-promote-dialog-btn"
        >
          <X size={15} />
        </button>
      </div>

      <div class="px-5 pb-4 flex flex-col gap-3">
        <div class="rounded-xl bg-background border border-edge p-3 flex flex-col gap-2">
          <div class="flex items-center justify-between gap-3">
            <span class="text-micro text-textMuted">Winner</span>
            <span class="font-medium text-textPrimary truncate" data-testid="promote-dialog-winner-label">
              {pendingPromotion.candidateLabel}
            </span>
          </div>
          <div class="flex items-center justify-between gap-3">
            <span class="text-micro text-textMuted">Source branch</span>
            <code class="text-micro font-mono text-accent break-all text-right" data-testid="promote-dialog-winner-branch">
              {pendingPromotion.branch}
            </code>
          </div>
          <div class="flex items-center justify-between gap-3 pt-1">
            <span class="text-micro text-textMuted">Race started at</span>
            <code class="text-micro font-mono text-textPrimary bg-surface px-1.5 py-0.5 rounded border border-edge" data-testid="promote-dialog-base-oid">
              {pendingPromotion.baseOid.slice(0, 8)}
            </code>
          </div>
        </div>

        <p
          id="promote-winner-dialog-description"
          class="gp-notice text-meta"
          data-tone="warn"
          data-testid="promote-dialog-retire-warning"
        >
          <AlertTriangle size={14} class="shrink-0 mt-0.5" />
          <span>
            Promotion merges this branch and permanently retires {pendingPromotion.losingCount} losing {pendingPromotion.losingCount === 1 ? "worktree and branch" : "worktrees and branches"}.
          </span>
        </p>

        {#if pendingPromotion.dirtyFiles > 0}
          <p class="gp-notice text-meta" data-tone="warn" data-testid="promote-dialog-dirty-warning">
            <AlertTriangle size={14} class="shrink-0 mt-0.5" />
            <span>
              This candidate has {pendingPromotion.dirtyFiles} uncommitted {pendingPromotion.dirtyFiles === 1 ? "file" : "files"} in its worktree. Uncommitted and untracked files that aren't ignored will be committed to the branch and merged too.
            </span>
          </p>
        {/if}

        {#if pendingPromotion.overrideCi}
          <p class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="promote-dialog-ci-override-warning">
            <AlertTriangle size={14} class="shrink-0 mt-0.5" />
            <span>
              CI verification has not passed for this candidate. Promoting without passing CI skips the verification gate.
            </span>
          </p>
          <Checkbox
            label="Promote without passing CI verification"
            description="I understand CI checks have not passed and want to merge this candidate anyway."
            checked={overrideCiConfirmed}
            disabled={busy}
            testId="promote-override-ci-checkbox"
            onchange={(next) => {
              overrideCiConfirmed = next;
            }}
          />
        {/if}
      </div>

      <div class="px-5 py-3.5 bg-background/60 flex items-center justify-end gap-2">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy}
          onclick={() => closePromoteDialog()}
          data-testid="cancel-promote-dialog-btn"
        >
          Cancel
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant={pendingPromotion.overrideCi ? "danger" : "primary"}
          data-size="sm"
          disabled={busy || (pendingPromotion.overrideCi && !overrideCiConfirmed)}
          onclick={() => void confirmPromoteWinner()}
          data-testid="confirm-promote-dialog-btn"
        >
          {busy ? "Promoting…" : "Confirm Promotion"}
        </button>
      </div>
    </div>
  </div>
{/if}
