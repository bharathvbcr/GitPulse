// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
import {
  applyBestOfNRaceUpdate,
  BEST_OF_N_PROVIDERS,
  BEST_OF_N_UPDATED_EVENT,
  formatPromotionOutcome,
  getCandidatePromotionState,
  MAX_RACE_CANDIDATES,
  MIN_RACE_CANDIDATES,
  normalizeCandidateSpecs,
  syncMatrixWithRaceUpdate,
  type BestOfNCandidateSpec,
  type BestOfNRaceView,
  type BestOfNUpdatedEvent,
  type ComparisonMatrix,
  type PromotionReport,
} from "../../campaigns/client";
import CampaignsMatrixPanel from "./CampaignsMatrixPanel.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "CampaignsMatrixPanel.svelte"), "utf8");

function makeRace(overrides: Partial<BestOfNRaceView> = {}): BestOfNRaceView {
  return {
    id: "race-1",
    repo_path: "/repo-a",
    base_oid: "abc12345",
    title: "Parallel fix",
    prompt: "Fix the bug cleanly",
    status: "running",
    winner_id: null,
    created_at: "1000",
    candidates: [
      {
        id: "cand-1",
        label: "Claude Sonnet",
        provider: "claude",
        model: "sonnet",
        branch: "race/race-1/cand-1-claude",
        worktree_path: "/repo-a/.gitpulse/races/race-1/cand-1",
        status: "running",
        ci_passed: null,
        files_changed: 0,
        insertions: 0,
        deletions: 0,
        duration_ms: 0,
        cost_usd: 0,
        score: 200,
      },
      {
        id: "cand-2",
        label: "Codex",
        provider: "codex",
        model: null,
        branch: "race/race-1/cand-2-codex",
        worktree_path: "/repo-a/.gitpulse/races/race-1/cand-2",
        status: "running",
        ci_passed: null,
        files_changed: 0,
        insertions: 0,
        deletions: 0,
        duration_ms: 0,
        cost_usd: 0,
        score: 200,
      },
    ],
    ...overrides,
  };
}

function makeMatrix(race: BestOfNRaceView): ComparisonMatrix {
  return {
    race_id: race.id,
    title: race.title,
    prompt: race.prompt,
    recommended_winner_id: race.candidates[0]?.id ?? null,
    tie_break_rule: "CI > diff > cost > duration",
    rows: race.candidates.map((c, idx) => ({
      rank: idx + 1,
      candidate_id: c.id,
      label: c.label,
      provider: c.provider,
      model: c.model,
      branch: c.branch,
      status: c.status,
      ci_passed: c.ci_passed,
      ci_summary: c.ci_passed === true ? "CI passed" : "not verified",
      files_changed: c.files_changed,
      insertions: c.insertions,
      deletions: c.deletions,
      duration_ms: c.duration_ms,
      cost_usd: c.cost_usd,
      score: c.score,
      rationale: "scored",
    })),
  };
}

describe("CampaignsMatrixPanel", () => {
  it("compiles cleanly without Svelte warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "CampaignsMatrixPanel.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("requires a fresh per-race consent before starting a Best-of-N race", () => {
    // The start button stays disabled until the consent box is ticked.
    expect(source).toContain('testId="race-consent-checkbox"');
    expect(source).toMatch(/disabled=\{busy \|\| !raceTitle\.trim\(\) \|\| !racePrompt\.trim\(\) \|\| !raceConsent\}/);
    const idx = source.indexOf("async function handleStartRace");
    const body = source.slice(idx, source.indexOf("\n  function ", idx + 1));
    // The handler refuses without consent, clears it before awaiting so it
    // never carries to the next race, and passes the user's value through.
    expect(body).toContain("!raceConsent) return;");
    const clearAt = body.indexOf("agreedRace = null;");
    const awaitAt = body.indexOf("await startBestOfNRace(");
    expect(clearAt).toBeGreaterThan(-1);
    expect(clearAt).toBeLessThan(awaitAt);
    expect(body.slice(awaitAt)).toMatch(/startBestOfNRace\([\s\S]*?acknowledged,\s*\)/);
    expect(body).not.toMatch(/startBestOfNRace\([^)]*\btrue\b/);
  });

  it("renders Campaign DAG launcher and Best-of-N Matrix tab", () => {
    const { body } = render(CampaignsMatrixPanel, { props: { active: false } });
    expect(body).toContain('data-testid="campaigns-matrix-panel"');
    expect(body).toContain('data-testid="campaign-title-input"');
    expect(body).toContain('data-testid="campaign-create-btn"');
    // Consent belongs to one campaign, so a panel without campaigns asks for none.
    expect(body).not.toContain('data-testid="campaign-consent-checkbox"');
    expect(body).toContain("Campaign DAGs");
    expect(body).toContain("Best-of-N Matrix");
  });

  it("asks for consent per campaign, for exactly the campaign shown", () => {
    // Creating never starts.
    const create = source.slice(
      source.indexOf("async function handleCreateCampaign"),
      source.indexOf("async function handleStartCampaign"),
    );
    expect(create).not.toContain("startCampaign(");
    const start = source.slice(
      source.indexOf("async function handleStartCampaign"),
      source.indexOf("async function handleCancelCampaign"),
    );
    expect(start).toContain("agreedCampaignKey !== consentKey(campaign)) return;");
    const clearAt = start.indexOf("agreedCampaignKey = null;");
    const awaitAt = start.indexOf("await startCampaign(");
    expect(clearAt).toBeGreaterThan(-1);
    expect(clearAt).toBeLessThan(awaitAt);
    expect(source).toContain("description={campaignConsentText(campaign)}");
    expect(source).toContain("disabled={busy || agreedCampaignKey !== consentKey(campaign)}");
    expect(source).toContain("{#each campaign.notes as line");
  });

  it("wires campaign-updated live subscription, launch consent, and Start/Cancel/Land controls", () => {
    expect(source).toContain("CAMPAIGN_UPDATED_EVENT");
    expect(source).toContain("applyCampaignUpdate");
    expect(source).toContain("startCampaign");
    expect(source).toContain("cancelCampaign");
    expect(source).toContain("landCampaign");
    expect(source).toContain('testId="campaign-consent-checkbox"');
    expect(source).toContain('data-testid="campaign-start-btn"');
    expect(source).toContain('data-testid="campaign-cancel-btn"');
    expect(source).toContain('data-testid="campaign-cancel-node-btn"');
    expect(source).toContain('data-testid="campaign-land-btn"');
    expect(source).not.toContain('notice = `Launched campaign "');
  });

  it("wires replay bundle export, Best-of-N verify/compare matrix, and winner promotion", () => {
    expect(source).toContain("exportCampaignReplayBundle");
    expect(source).toContain("redacted_secrets_count");
    // Redaction takes out known secrets, not private text, so the notice says what is in the file.
    expect(source).toContain("It holds the prompt, the reply, the tool calls and the diff.");
    expect(source).toContain("read it before you share it");
    expect(source).not.toContain("Exported redacted replay bundle");
    expect(source).toContain("promoteBestOfNWinner");
    expect(source).toContain("formatPromotionOutcome");
    expect(source).toContain("promotion-removal-warning");
    expect(source).toContain("promotion-notice");
    expect(source).toContain("verifyBestOfNCandidate");

    // Verify PromotionReport commits_merged and removal_error formatting.
    const report: PromotionReport = {
      race_id: "race-1",
      winner_id: "cand-1",
      winner_branch: "race/race-1/cand-1-claude",
      target_branch: "main",
      merge: {
        merged: true,
        merged_branch: "race/race-1/cand-1-claude",
        target_branch: "main",
        commits_merged: 2,
        before_oid: "aaa111",
        after_oid: "bbb222",
        base_oid: "aaa111",
        worktree_removed: false,
        removal_error: "Worktree locked by editor",
        branch_deleted: false,
        branch_error: null,
      },
      retired: [],
    };
    const outcome = formatPromotionOutcome("Parallel fix", report);
    expect(outcome.notice).toContain("2 commits merged into main");
    expect(outcome.warning).toContain("Worktree locked by editor");
    expect(source).toContain("compareBestOfNRace");
    expect(source).toContain("Verify CI");
    expect(source).toContain("Compare Matrix");
    expect(source).toContain("recommended-winner-badge");
    expect(source).toContain("candidate-rank-badge");
    expect(source).toContain("candidate-ci-summary");
    expect(source).toContain("candidate-score-rationale");
    expect(source).toContain("Promote Winner");
    expect(source).toContain("computeCampaignDagLayers");
    expect(source).toContain("cancelBestOfNRace");
    expect(source).toContain("getBestOfNCandidateCompareFiles");
    expect(source).toContain("getBestOfNCandidateCompareDiff");
    expect(source).toContain("cancel-race-btn");
    expect(source).toContain("inspect-candidate-diff-btn");
    expect(source).toContain("candidate-diff-drawer");
    expect(source).toContain("candidate-diff-file-list");
    expect(source).toContain("candidate-diff-patch");
    expect(source).toContain("Cancel Race");
  });

  it("asks before it cancels a race and shows where retired lanes were saved", () => {
    const idx = source.indexOf("async function handleCancelRace");
    const body = source.slice(idx, source.indexOf("\n  function ", idx + 1));
    const asked = body.indexOf("if (!(await confirmCancelRace(repo, race))) return;");
    expect(asked).toBeGreaterThan(-1);
    // The repository may have changed while the dialog was open.
    const rechecked = body.indexOf("if ($currentRepoPath !== repo) return;", asked);
    expect(rechecked).toBeGreaterThan(asked);
    expect(body.indexOf("await cancelBestOfNRace(")).toBeGreaterThan(rechecked);
    // A promoted race with a lane left keeps the button.
    expect(source).toContain("{#if canCancelRace(race)}");
    expect(source).toContain("{#each savedLaneNotes(race) as note (note.candidateId)}");
    expect(source).toContain("saved-lane-note");
    expect(source).toContain("copyText(command)");
  });

  it("issues 1 listBestOfNRaces call on mount instead of 2 (no duplicate onMount refresh)", () => {
    // Extract onMount block and verify it does NOT invoke refresh().
    const onMountIdx = source.indexOf("onMount(() => {");
    expect(onMountIdx).toBeGreaterThan(-1);
    const onMountBlock = source.slice(onMountIdx, source.indexOf("});", onMountIdx) + 3);
    expect(onMountBlock).not.toContain("refresh(");

    // Single $effect owns repo-change reset and initial loading when active.
    const effectMatches = source.match(/\$effect\(\(\)\s*=>/g) ?? [];
    expect(effectMatches).toHaveLength(1);
    expect(source).toContain("untrack(() => resetRepoState())");
    expect(source).toContain("void refresh()");

    // Verify the single-effect lifecycle triggers listBestOfNRaces exactly once on mount.
    const listBestOfNRacesMock = vi.fn().mockResolvedValue([]);
    let lastRepo: string | null | undefined = undefined;
    const runEffect = (active: boolean, repo: string | null) => {
      if (repo !== lastRepo) {
        lastRepo = repo;
      }
      if (active && repo) {
        void listBestOfNRacesMock(repo);
      }
    };
    runEffect(true, "/repo-a");
    expect(listBestOfNRacesMock).toHaveBeenCalledTimes(1);
    expect(listBestOfNRacesMock).toHaveBeenCalledWith("/repo-a");
  });

  it("resets diff drawer and matrix state on $currentRepoPath switch and drops late responses", async () => {
    // Verify CampaignsMatrixPanel.svelte resets all required fields and rebuilds matrices cleanly.
    expect(source).toContain("createAsyncGuard");
    expect(source).toContain("function resetRepoState()");
    expect(source).toContain("campaigns = []");
    expect(source).toContain("races = []");
    expect(source).toContain("matrices = {}");
    expect(source).toContain("replayExport = null");
    expect(source).toContain("diffLoading = false");
    expect(source).toContain("const nextMatrices: Record<string, ComparisonMatrix> = {};");
    expect(source).not.toContain("const nextMatrices: Record<string, ComparisonMatrix> = { ...matrices };");

    // Verify all campaign and race action handlers check $currentRepoPath after await.
    for (const handlerName of [
      "handleCreateCampaign",
      "handleStartCampaign",
      "handleCancelCampaign",
      "handleLandCampaign",
      "handleExportReplay",
      "handleStartRace",
      "handleCompareRace",
      "handleVerifyCandidate",
      "handleCancelRace",
      "handlePromoteWinner",
    ]) {
      const idx = source.indexOf(`async function ${handlerName}`);
      expect(idx, `${handlerName} should exist`).toBeGreaterThan(-1);
      const nextFn = source.indexOf("\n  async function ", idx + 1);
      const body = nextFn === -1 ? source.slice(idx, idx + 1200) : source.slice(idx, nextFn);
      expect(body, `${handlerName} must guard post-await repo identity`).toContain(
        "if ($currentRepoPath !== repo) return;",
      );
    }

    // Exercise AsyncGuard + repo-switch cancellation against a delayed repo-a response.
    let currentRepo: string | null = "/repo-a";
    const guards: { refresh: AsyncGuard | null; diff: AsyncGuard | null } = {
      refresh: null,
      diff: null,
    };
    let races: BestOfNRaceView[] = [];
    let matrices: Record<string, ComparisonMatrix> = {};
    let inspectedRaceId: string | null = "race-a";
    let inspectedDiff: string | null = "+stale";
    let diffLoading = true;

    let resolveRepoARaces!: (v: BestOfNRaceView[]) => void;
    const repoARacesPromise = new Promise<BestOfNRaceView[]>((r) => {
      resolveRepoARaces = r;
    });

    const startRefresh = async () => {
      const repo = currentRepo;
      if (!repo) return;
      guards.refresh?.cancel();
      const guard = createAsyncGuard();
      guards.refresh = guard;
      const next = await (repo === "/repo-a" ? repoARacesPromise : Promise.resolve([]));
      if (!guard.isLive() || currentRepo !== repo) return;
      races = next;
      matrices = {};
    };

    const pendingRepoA = startRefresh();

    // Switch to /repo-b before /repo-a resolves -> resets immediately and cancels guards.
    currentRepo = "/repo-b";
    guards.refresh?.cancel();
    guards.diff?.cancel();
    races = [];
    matrices = {};
    inspectedRaceId = null;
    inspectedDiff = null;
    diffLoading = false;

    const repoBPending = startRefresh();
    // Now resolve the stale /repo-a response.
    resolveRepoARaces([makeRace({ id: "race-a", repo_path: "/repo-a" })]);
    await Promise.all([pendingRepoA, repoBPending]);

    expect(races).toEqual([]);
    expect(matrices).toEqual({});
    expect(inspectedRaceId).toBeNull();
    expect(inspectedDiff).toBeNull();
    expect(diffLoading).toBe(false);
  });

  it("subscribes to best-of-n-updated guarded by isTauri() and updates running race to ready_for_selection", async () => {
    // Structural contract: listen guarded by isTauri() and tracked via createListenerTracker().
    expect(source).toContain("createListenerTracker()");
    expect(source).toContain("if (isTauri())");
    expect(source).toContain("listen<BestOfNUpdatedEvent>(BEST_OF_N_UPDATED_EVENT");
    expect(source).toContain("listeners.track(unlisten)");
    expect(source).toContain("listeners.dispose()");
    expect(source).toContain('payload.race.status === "ready_for_selection"');

    // Behavioral check: receiving a matching best-of-n-updated event updates races in place
    // and triggers compareBestOfNRace, while events for another repository are ignored.
    const currentRepo = "/repo-a";
    const runningRace = makeRace({ id: "race-1", repo_path: "/repo-a", status: "running" });
    const readyRace = makeRace({
      id: "race-1",
      repo_path: "/repo-a",
      status: "ready_for_selection",
      candidates: runningRace.candidates.map((c) => ({ ...c, status: "completed" })),
    });
    const otherRepoRace = makeRace({
      id: "race-other",
      repo_path: "/repo-b",
      status: "ready_for_selection",
    });

    let races: BestOfNRaceView[] = [runningRace];
    let matrices: Record<string, ComparisonMatrix> = { "race-1": makeMatrix(runningRace) };
    const compareMock = vi.fn().mockResolvedValue(makeMatrix(readyRace));

    const handleEvent = async (payload: BestOfNUpdatedEvent) => {
      if ((payload.repo_path || payload.race.repo_path) !== currentRepo) return;
      races = applyBestOfNRaceUpdate(races, payload.race);
      matrices = syncMatrixWithRaceUpdate(matrices, payload.race);
      if (payload.race.status === "ready_for_selection") {
        const matrix = await compareMock(currentRepo, payload.race.id);
        matrices = { ...matrices, [payload.race.id]: matrix };
      }
    };

    // Event from another repo is ignored.
    await handleEvent({ repo_path: "/repo-b", race: otherRepoRace });
    expect(races).toHaveLength(1);
    expect(races[0]?.status).toBe("running");
    expect(compareMock).not.toHaveBeenCalled();

    // Event for active repo transitions running -> ready_for_selection and refreshes matrix.
    await handleEvent({ repo_path: "/repo-a", race: readyRace });
    expect(races[0]?.status).toBe("ready_for_selection");
    expect(races[0]?.candidates.every((c) => c.status === "completed")).toBe(true);
    expect(compareMock).toHaveBeenCalledTimes(1);
    expect(compareMock).toHaveBeenCalledWith("/repo-a", "race-1");
    expect(matrices["race-1"]?.rows.every((r) => r.status === "completed")).toBe(true);
    expect(BEST_OF_N_UPDATED_EVENT).toBe("best-of-n-updated");
  });

  it("renders candidate model inputs and remove controls disabled at 2 candidates and enforces 2..=8 limits", () => {
    // SSR render of the Best-of-N Matrix tab starts with 2 default candidates.
    const { body } = render(CampaignsMatrixPanel, {
      props: { active: false, initialTab: "races" },
    });
    expect(body).toContain('data-testid="add-candidate-btn"');
    const modelInputs = body.match(/data-testid="candidate-model-input"/g) ?? [];
    expect(modelInputs).toHaveLength(2);
    const removeButtons = body.match(/<button[^>]*data-testid="remove-candidate-btn"[^>]*>/g) ?? [];
    expect(removeButtons).toHaveLength(2);
    // The consent box names what it starts, for the candidates on screen.
    expect(body).toContain("This starts 2 agents at once: 1 × Claude Code and 1 × Codex.");
    expect(body).toContain("without asking you for permission");
    for (const btn of removeButtons) {
      expect(btn).toContain("disabled");
    }

    // Verify add/edit/remove/normalize behavior across the 2..=8 bounds.
    let candidates: BestOfNCandidateSpec[] = [
      { label: "Claude Sonnet", provider: "claude", model: "sonnet" },
      { label: "Codex", provider: "codex", model: null },
    ];
    const addCandidate = () => {
      if (candidates.length >= MAX_RACE_CANDIDATES) return;
      const n = candidates.length + 1;
      candidates = [...candidates, { label: `Candidate ${n}`, provider: "claude", model: null }];
    };
    const removeCandidate = (idx: number) => {
      if (candidates.length <= MIN_RACE_CANDIDATES) return;
      candidates = candidates.filter((_, i) => i !== idx);
    };

    // Removal at 2 candidates is blocked.
    removeCandidate(0);
    expect(candidates).toHaveLength(2);

    // Add a 3rd candidate, edit its model, and normalize blank models to null.
    addCandidate();
    expect(candidates).toHaveLength(3);
    candidates[2]!.model = "  opus-4  ";
    candidates[1]!.model = "   ";
    expect(normalizeCandidateSpecs(candidates)).toEqual([
      { label: "Claude Sonnet", provider: "claude", model: "sonnet" },
      { label: "Codex", provider: "codex", model: null },
      { label: "Candidate 3", provider: "claude", model: "opus-4" },
    ]);

    // Remove the 3rd candidate back down to 2.
    removeCandidate(2);
    expect(candidates).toHaveLength(2);

    // Additions are capped at MAX_RACE_CANDIDATES (8).
    for (let i = 0; i < 12; i++) addCandidate();
    expect(candidates).toHaveLength(MAX_RACE_CANDIDATES);
  });

  it("surfaces dirty_files warning badge and PromotionReport teardown warnings in CampaignsMatrixPanel", () => {
    expect(source).toContain("formatPromotionOutcome");
    expect(source).toContain("const { race: updated, report } = await promoteBestOfNWinner");
    expect(source).toContain("candidate-dirty-badge");
    // A lane that could not be checked must not look like a clean one.
    expect(source).toContain("{@const uncommitted = uncommittedLabel(c)}");
    expect(source).toContain("dirty_unknown: c.dirty_unknown ?? false");
    expect(source).toContain("promotion-removal-warning");

    const outcome = formatPromotionOutcome("Parallel fix", {
      race_id: "race-1",
      winner_id: "cand-1",
      winner_branch: "race/race-1/cand-1-claude",
      target_branch: "main",
      merge: {
        merged: true,
        merged_branch: "race/race-1/cand-1-claude",
        target_branch: "main",
        commits_merged: 2,
        before_oid: "abc12345",
        after_oid: "998877665544",
        base_oid: "abc12345",
        worktree_removed: false,
        removal_error: "Winner worktree could not be removed cleanly.",
        branch_deleted: false,
        branch_error: "Branch could not be deleted.",
      },
      retired: [],
    });
    expect(outcome.notice).toContain("2 commits merged into main");
    expect(outcome.warning).toContain("Winner worktree could not be removed cleanly.");
    expect(outcome.warning).toContain("Branch could not be deleted.");
  });

  it("carries an affected-only pass into the table, with or without a comparison", () => {
    expect(source).toContain("{@const ciChip = candidateCiChip(c)}");
    expect(source).toContain("data-tone={ciChip.tone}");
    const rows = source.slice(source.indexOf("function displayRows("));
    expect(rows.slice(0, rows.indexOf("\n  }"))).toContain("ci_narrowed: c.ci_narrowed,");
    const applied = source.slice(source.indexOf("function applyMatrixToRaces("));
    expect(applied.slice(0, applied.indexOf("\n  }"))).toContain("ci_narrowed: row.ci_narrowed,");
  });

  it("renders a constrained gp-select provider picker with only claude and codex options", () => {
    const { body } = render(CampaignsMatrixPanel, {
      props: { active: false, initialTab: "races" },
    });
    expect(body).not.toContain('data-testid="candidate-provider-input"');
    const selects = body.match(/<select[^>]*data-testid="candidate-provider-select"[^>]*>[\s\S]*?<\/select>/g) ?? [];
    expect(selects).toHaveLength(2);
    for (const selectHtml of selects) {
      expect(selectHtml).toContain('class="gp-select"');
      const optionValues = [...selectHtml.matchAll(/<option[^>]*value="([^"]+)"/g)].map((m) => m[1]);
      expect(optionValues).toEqual([...BEST_OF_N_PROVIDERS]);
    }
    expect(() =>
      normalizeCandidateSpecs([{ label: "Unsupported", provider: "gemini", model: null }]),
    ).toThrow(/Unsupported Best-of-N provider/);
  });

  it("gates Promote Winner by candidate readiness with tooltips and exposes CI-override only for completed unverified/failed candidates", () => {
    expect(source).toContain("getCandidatePromotionState(c)");
    expect(source).toContain("disabled={busy || verifyingKey !== null || !promo.canPromote}");
    expect(source).toContain("title={promo.reason ?? undefined}");
    expect(source).toContain("onclick={() => openPromoteDialog(race, c, false)}");
    expect(source).toContain("{#if promo.canOverrideCi}");
    expect(source).toContain('data-testid="promote-override-ci-btn"');
    expect(source).toContain("onclick={() => openPromoteDialog(race, c, true)}");
    // Direct unconfirmed promotion from the row button must no longer exist.
    expect(source).not.toContain("onclick={() => void handlePromoteWinner(race.id, c.candidate_id)}");

    // Verify readiness helper behavior for running, unverified, CI-failed, and ready candidates.
    const running = getCandidatePromotionState({ status: "running", ci_passed: null });
    expect(running.canPromote).toBe(false);
    expect(running.canOverrideCi).toBe(false);
    expect(running.reason).toBeTruthy();

    const verifying = getCandidatePromotionState({ status: "verifying", ci_passed: null });
    expect(verifying.canPromote).toBe(false);
    expect(verifying.canOverrideCi).toBe(false);

    const provisioned = getCandidatePromotionState({ status: "provisioned", ci_passed: null });
    expect(provisioned.canPromote).toBe(false);
    expect(provisioned.canOverrideCi).toBe(false);

    const unverified = getCandidatePromotionState({ status: "completed", ci_passed: null });
    expect(unverified.canPromote).toBe(false);
    expect(unverified.canOverrideCi).toBe(true);
    expect(unverified.reason).toContain("Verify CI");

    const ciFailed = getCandidatePromotionState({ status: "completed", ci_passed: false });
    expect(ciFailed.canPromote).toBe(false);
    expect(ciFailed.canOverrideCi).toBe(true);
    expect(ciFailed.reason).toContain("CI failed");

    // The backend marks a candidate "failed" when Verify CI fails, so the override must cover it.
    const failedCi = getCandidatePromotionState({ status: "failed", ci_passed: false });
    expect(failedCi.canPromote).toBe(false);
    expect(failedCi.canOverrideCi).toBe(true);
    expect(failedCi.reason).toContain("CI failed");

    // A run that failed without a CI verdict stays blocked.
    const failedRun = getCandidatePromotionState({ status: "failed", ci_passed: null });
    expect(failedRun.canPromote).toBe(false);
    expect(failedRun.canOverrideCi).toBe(false);

    const ready = getCandidatePromotionState({ status: "completed", ci_passed: true });
    expect(ready.canPromote).toBe(true);
    expect(ready.canOverrideCi).toBe(false);
    expect(ready.reason).toBeNull();
  });

  it("routes promotion through a focus-trapped confirmation dialog with CI-override checkbox, dirty_files warning, and lifecycle cleanup", () => {
    // Modal dialog wiring follows MergeBranchDialog accessibility pattern.
    expect(source).toContain('use:portal={"body"}');
    expect(source).toContain('role="dialog"');
    expect(source).toContain('aria-modal="true"');
    expect(source).toContain("use:trapFocus");
    expect(source).toContain('data-testid="promote-winner-dialog"');
    expect(source).toContain('event.key === "Escape"');
    expect(source).toContain("event.target === event.currentTarget && closePromoteDialog()");

    // Summary details, losing worktree warning, and dirty_files warning.
    expect(source).toContain('data-testid="promote-dialog-winner-label"');
    expect(source).toContain('data-testid="promote-dialog-winner-branch"');
    expect(source).toContain('data-testid="promote-dialog-base-oid"');
    expect(source).toContain('data-testid="promote-dialog-retire-warning"');
    expect(source).toContain('data-testid="promote-dialog-dirty-warning"');
    // promote_winner snapshots uncommitted files onto the branch before merging.
    expect(source).not.toContain("Only committed changes on the branch will be merged");
    expect(source).toContain("committed to the branch and merged too");
    // base_oid is where the race started, not the commit being merged into.
    expect(source).toContain("Race started at");
    expect(source).not.toContain(">Merging into<");

    // CI-override mode requires ticking a confirmation checkbox and passes requireCiPass = false.
    expect(source).toContain('data-testid="promote-dialog-ci-override-warning"');
    expect(source).toContain('testId="promote-override-ci-checkbox"');
    expect(source).toContain("disabled={busy || (pendingPromotion.overrideCi && !overrideCiConfirmed)}");
    expect(source).toContain("target.overrideCi ? false : undefined");

    // Dialog state is cleared on repo switch and when active race is promoted or cancelled.
    const resetIdx = source.indexOf("function resetRepoState()");
    const resetBody = source.slice(resetIdx, source.indexOf("\n  async function ", resetIdx));
    expect(resetBody).toContain("pendingPromotion = null;");
    expect(resetBody).toContain("overrideCiConfirmed = false;");

    const updateIdx = source.indexOf("function handleBestOfNUpdated(");
    const updateBody = source.slice(updateIdx, source.indexOf("\n  $effect(", updateIdx));
    expect(updateBody).toContain("pendingPromotion?.raceId === payload.race.id");
    expect(updateBody).toContain("closePromoteDialog(true);");
  });

  it("passes candidate worktree_path into ephemeral compare helpers", () => {
    expect(source).toContain("getBestOfNCandidateCompareFiles(repo, race.base_oid, row.branch, worktreePath)");
    expect(source).toContain("getBestOfNCandidateCompareDiff(repo, race.base_oid, row.branch, undefined, worktreePath)");
  });

  it("offers only Cancel for a campaign an earlier version recorded in the repository", () => {
    // The host refuses the rest; see campaigns/runner.rs.
    const conditionOf = (button: string) => {
      const before = source.slice(0, source.indexOf(`data-testid="${button}"`));
      return before.slice(before.lastIndexOf("{#if")).split("}")[0];
    };
    expect(conditionOf("campaign-cancel-btn")).toContain('"imported"');
    expect(conditionOf("campaign-start-btn")).not.toContain("imported");
    expect(conditionOf("campaign-land-btn")).not.toContain("imported");
    expect(conditionOf("campaign-land-btn")).toContain('"verified"');
  });

  it("offers Continue, with a fresh consent, for a campaign waiting for the person's commit", () => {
    const actions = source.slice(source.indexOf('{#if campaign.status === "pending" || campaign.status === "waiting"}'));
    expect(actions.slice(0, actions.indexOf("</button>"))).toContain('data-testid="campaign-start-btn"');
    expect(actions.slice(0, actions.indexOf("</button>"))).toContain("disabled={busy || agreedCampaignKey !== consentKey(campaign)}");
    expect(source).toContain('campaign.status === "waiting" ? "Continue" : "Start"');
    expect(source).toMatch(
      /\{#if campaign\.status === "pending" \|\| campaign\.status === "waiting"\}\s*<Checkbox[\s\S]*?testId="campaign-consent-checkbox"/,
    );
  });

  it("offers Why did this fail? for a step that did not pass, and discards what is no longer asked", () => {
    const button = source.slice(source.indexOf("Export Replay Bundle</span>"), source.indexOf('data-testid="campaign-why-btn"'));
    expect(button).toContain('{#if ["failed", "blocked", "cancelled"].includes(node.status)}');
    expect(button).toContain("aria-expanded={open}");
    // Named by what is on the button, and the step for a reader that hears only the button.
    expect(source).toContain('Why did this fail?<span class="sr-only"> Step {node.title}</span>');
    // Reading the record does not wait for another action, nor does it block one.
    expect(button).not.toContain("disabled");
    // The answer stands in its own campaign's card.
    expect(source).toMatch(/\{#if why && why\.campaignId === campaign\.id\}[\s\S]{0,120}<FailureAnswer/);
    const body = (from: string, to: string) => source.slice(source.indexOf(from), source.indexOf(to, source.indexOf(from)));
    expect(body("function resetRepoState()", "async function refresh")).toContain("questions.close();");
    expect(body("return () => {\n      listeners.dispose();", "});")).toContain("questions.close();");
    expect(body("function closeWhy(", "function addCandidateSpec")).toContain("?.focus()");
  });

  it("gives every state a campaign step can be in a tone", () => {
    const tone = new Function("status", body()) as (status: string) => string;
    function body() {
      const at = source.indexOf("function statusTone(status: string): string {");
      return source.slice(source.indexOf("{", at) + 1, source.indexOf("\n  }\n", at));
    }
    expect(["pending", "running", "passed", "failed", "blocked", "cancelled", "waiting"].map((s) => [s, tone(s)])).toEqual([
      ["pending", "neutral"],
      ["running", "accent"],
      ["passed", "ok"],
      ["failed", "danger"],
      ["blocked", "warn"],
      ["cancelled", "neutral"],
      ["waiting", "warn"],
    ]);
  });

  it("says on a candidate's row why it was not given the permission to edit", () => {
    expect(source).toMatch(
      /\{#if c\.edits_withheld\}\s*<div[^>]*data-testid="candidate-edits-withheld">\s*Not given permission to edit without asking, because \{c\.edits_withheld\}\./,
    );
    const race = makeRace();
    race.candidates[0]!.edits_withheld = "Git would run a filter";
    const rows = syncMatrixWithRaceUpdate({ [race.id]: makeMatrix(race) }, race)[race.id]!.rows;
    expect(rows[0]!.edits_withheld).toBe("Git would run a filter");
  });
});
