import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import { computeChangeFingerprint, type CollisionInsight } from "../agents/changeFingerprint";
import type { LiveAgentCard, LiveFollowSnapshot } from "../agents/liveFollow";
import LiveAgentFollowView from "./LiveAgentFollowView.svelte";

function makeCard(overrides: Partial<LiveAgentCard> = {}): LiveAgentCard {
  const modifiedFiles = overrides.modifiedFiles ?? [
    {
      path: "src/lib/agents/plane.ts",
      status: "M",
      added: 24,
      removed: 6,
      artifact: false,
      source: "mavi",
      touchCount: 2,
      lastTouchedAt: 100_000,
    },
  ];
  return {
    id: overrides.id ?? "plane:alpha",
    source: "plane",
    session: "Claude Alpha",
    kind: "claude",
    launcher: "claude",
    repoPath: "/repo/GitPulse",
    repoLabel: "GitPulse",
    worktreePath: "/repo/GitPulse/.claude/worktrees/alpha",
    checkout: "agent/alpha",
    checkoutPath: "/repo/GitPulse/.claude/worktrees/alpha",
    phase: "working",
    phaseLabel: "Working",
    statusDetail: "Wiring live collision insights",
    lastActivityAt: 100_000,
    live: true,
    plan: {
      steps: [
        { id: "1", label: "Build change fingerprint", activeLabel: null, status: "completed", source: "todo" },
        { id: "2", label: "Render collision radar", activeLabel: "Rendering collision radar", status: "in_progress", source: "todo" },
        { id: "3", label: "Add component tests", activeLabel: null, status: "pending", source: "todo" },
      ],
      completed: 1,
      inProgress: 1,
      pending: 1,
      blocked: 0,
      total: 3,
      percent: 33,
      activeStep: { id: "2", label: "Render collision radar", activeLabel: "Rendering collision radar", status: "in_progress", source: "todo" },
    },
    subagents: [],
    modifiedFiles,
    unlistedDirtyCount: 0,
    dirtyKnown: true,
    dirtyFiles: modifiedFiles.length,
    fingerprint: computeChangeFingerprint(modifiedFiles),
    collisions: [],
    collidingPaths: new Set(),
    highestCollisionSeverity: null,
    planeRow: null,
    maviRow: null,
    ...overrides,
  };
}

function makeSnapshot(overrides: Partial<LiveFollowSnapshot> = {}): LiveFollowSnapshot {
  const cards = overrides.cards ?? [makeCard()];
  const collisions = overrides.collisions ?? [];
  return {
    cards,
    collisions,
    coverage: overrides.coverage ?? {
      scanComplete: true,
      scannedWorktrees: 3,
      unscannedWorktrees: 0,
      failedWorktrees: 0,
      truncated: false,
      sessionsOk: true,
      errors: [],
    },
    summary: overrides.summary ?? {
      totalAgents: cards.length,
      activeAgents: cards.filter((c) => c.live).length,
      attentionAgents: 0,
      collidingAgents: cards.filter((c) => c.collisions.length > 0).length,
      totalCollisions: collisions.length,
      criticalCollisions: collisions.filter((c) => c.severity === "critical").length,
      totalModifiedFiles: 1,
      planCompleted: 1,
      planTotal: 3,
    },
  };
}

describe("LiveAgentFollowView", () => {
  it("renders active progress, structured execution plan, modified-file list, and code-change fingerprint", () => {
    const card = makeCard();
    const html = render(LiveAgentFollowView, {
      props: { snapshot: makeSnapshot({ cards: [card] }), now: 105_000 },
    }).body;

    expect(html).toContain('data-testid="live-follow-view"');
    expect(html).toContain('data-testid="live-follow-card"');
    expect(html).toContain("Claude Alpha");
    expect(html).toContain("Working");
    expect(html).toContain(card.fingerprint.digest);
    expect(html).toContain('data-testid="live-follow-plan"');
    expect(html).toContain("1/3 (33%)");
    expect(html).toContain("Build change fingerprint");
    expect(html).toContain("Rendering collision radar");
    expect(html).toContain('data-testid="live-follow-files"');
    expect(html).toContain("src/lib/agents/plane.ts");
    expect(html).toContain("+24");
    expect(html).toContain("-6");
    expect(html).not.toContain('data-testid="live-follow-collision-radar"');
  });

  it("renders collision radar and inline file collision badges when cross-worktree overlaps exist", () => {
    const insight: CollisionInsight = {
      id: "/repo/GitPulse\0src/lib/agents/plane.ts",
      repoPath: "/repo/GitPulse",
      repoLabel: "GitPulse",
      path: "src/lib/agents/plane.ts",
      severity: "critical",
      kind: "shared_symbol",
      reason: "Concurrent edits touch shared symbol: projectAgentPlane.",
      sharedSymbols: ["projectAgentPlane"],
      contendedLines: [[120, 145]],
      parties: [
        {
          agentId: "plane:alpha",
          label: "Claude Alpha",
          worktreePath: "/repo/GitPulse/.claude/worktrees/alpha",
          branch: "agent/alpha",
          kind: "claude",
          fingerprint: "fp-1111aaaa",
        },
        {
          agentId: "plane:beta",
          label: "Codex Beta",
          worktreePath: "/repo/GitPulse/.codex/worktrees/beta",
          branch: "agent/beta",
          kind: "codex",
          fingerprint: "fp-2222bbbb",
        },
      ],
      source: "both",
    };

    const card = makeCard({
      collisions: [insight],
      collidingPaths: new Set(["src/lib/agents/plane.ts"]),
      highestCollisionSeverity: "critical",
    });

    const html = render(LiveAgentFollowView, {
      props: {
        snapshot: makeSnapshot({ cards: [card], collisions: [insight] }),
        now: 105_000,
      },
    }).body;

    expect(html).toContain('data-testid="live-follow-collision-radar"');
    expect(html).toContain('data-testid="live-follow-collision-item"');
    expect(html).toContain("Shared symbol");
    expect(html).toContain("projectAgentPlane");
    expect(html).toContain("L120-145");
    expect(html).toContain("Codex Beta");
    expect(html).toContain('data-testid="live-follow-card-collision"');
    expect(html).toContain('data-colliding="true"');
  });

  it("surfaces partial collision scan coverage and unlisted dirty file counts honestly", () => {
    const card = makeCard({
      modifiedFiles: [],
      unlistedDirtyCount: 4,
      dirtyFiles: 4,
      fingerprint: computeChangeFingerprint([]),
    });

    const html = render(LiveAgentFollowView, {
      props: {
        snapshot: makeSnapshot({
          cards: [card],
          coverage: {
            scanComplete: false,
            scannedWorktrees: 1,
            unscannedWorktrees: 2,
            failedWorktrees: 0,
            truncated: false,
            sessionsOk: true,
            errors: [],
          },
        }),
        now: 105_000,
      },
    }).body;

    expect(html).toContain('data-testid="live-follow-coverage-gap"');
    expect(html).toContain("2 unscanned");
    expect(html).toContain('data-testid="live-follow-unlisted-dirty"');
    expect(html).toContain("4 uncommitted files");
  });

  it("renders a clear empty state when no agents exist", () => {
    const html = render(LiveAgentFollowView, {
      props: { snapshot: makeSnapshot({ cards: [], collisions: [] }), now: 105_000 },
    }).body;

    expect(html).toContain('data-testid="live-follow-empty"');
    expect(html).toContain("No agents to follow yet");
  });
});
