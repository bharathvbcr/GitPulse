import { defaultCapabilitiesForHarness } from "@waylode/core/capabilities";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import {
  deriveAgentAlerts,
  formatPillAlertSummary,
  type MaviAlertRecord,
} from "./alerts";
import { pickNextAlert } from "./alertJump";
import type { AgentPlane, AgentRow } from "./plane";
import type { SessionActivity } from "../terminal/sessionActivity";
import { computeTabLayout } from "../repos/tabGroups";
import { terminalPillView } from "../terminal/statusPill";
import DockHeader from "../components/DockHeader.svelte";
import type { OpenRepoTab } from "../stores/repoStore";

const paths = { caseInsensitive: false };
const capabilities = defaultCapabilitiesForHarness("claude");

function makePlaneRow(overrides: Partial<AgentRow> & { id: string; repoPath: string }): AgentRow {
  return {
    parentId: null,
    children: [],
    rollup: { descendants: 0, live: 0, attention: [], unobserved: 0, subagents: 0, liveSubagents: 0 },
    attentionObserved: true,
    repoLabel: "app",
    kind: "claude",
    session: "Claude",
    checkout: "main",
    worktreePath: overrides.repoPath,
    checkoutPath: overrides.repoPath,
    origin: "terminal",
    presence: "live",
    presenceDetail: "Live",
    attention: [],
    attentionLabel: "",
    attentionUrgency: null,
    attentionEvent: null,
    attentionChannel: null,
    attentionDetail: null,
    attentionAt: null,
    launcher: "claude",
    sessionId: null,
    fullyIdle: false,
    providerSessionId: null,
    parallelCount: 0,
    parallelFloor: false,
    dirtyFiles: null,
    dirtyKnown: false,
    liveKey: null,
    taskRunId: null,
    activeSubagents: [],
    outsideSessions: 0,
    approvalChannel: capabilities.approval_channel,
    capabilities,
    capabilityBadges: [],
    ungated: capabilities.ungated,
    queuedSteeringCount: 0,
    ...overrides,
  };
}

function makeActivity(overrides: Partial<SessionActivity> = {}): SessionActivity {
  return {
    lastOutputAt: 1000,
    title: null,
    attention: null,
    ...overrides,
  };
}

function makeTab(overrides: Partial<OpenRepoTab> & { id: string; path: string }): OpenRepoTab {
  return {
    label: overrides.path.split("/").pop() ?? "repo",
    isActive: false,
    isDirty: false,
    conflictedCount: 0,
    ...overrides,
  } as OpenRepoTab;
}

describe("deriveAgentAlerts", () => {
  it("deduplicates an agent present in both terminalSessions and headerAgentPlane without double counting", () => {
    const activity = new Map<string, SessionActivity>([
      [
        "pty-1",
        makeActivity({
          attention: {
            kind: "error",
            urgency: "error",
            event: "error",
            channel: "hook",
            label: "Stopped on an error",
            detail: "Tests failed in checkout",
            at: 2000,
          },
        }),
      ],
    ]);

    const plane: Pick<AgentPlane, "roots"> = {
      roots: [
        makePlaneRow({
          id: "row-1",
          repoPath: "/repo/alpha",
          repoLabel: "alpha",
          session: "Fix auth",
          liveKey: "term-1",
          sessionId: "pty-1",
          attention: ["error"],
          attentionLabel: "Stopped on an error",
          attentionAt: 2000,
        }),
      ],
    };

    const snapshot = deriveAgentAlerts({
      plane,
      sessions: [
        {
          key: "term-1",
          repoPath: "/repo/alpha",
          label: "Claude",
          launcher: "claude",
          status: "running",
          sessionId: "pty-1",
          title: "Fix auth",
          reveal: () => {},
        },
      ],
      activity,
      paths,
    });

    expect(snapshot.total).toBe(1);
    expect(snapshot.failedCount).toBe(1);
    expect(snapshot.waitingCount).toBe(0);
    expect(snapshot.highestSeverity).toBe("danger");
    expect(snapshot.alerts[0]).toMatchObject({
      id: "pty:pty-1",
      severity: "danger",
      label: "Failed",
      agentName: "Fix auth",
      repository: "alpha",
      terminalKey: "term-1",
      sessionId: "pty-1",
      canReveal: true,
    });
  });

  it("upgrades severity to danger when plane reports error for a waiting terminal session without duplicating", () => {
    const snapshot = deriveAgentAlerts({
      plane: {
        roots: [
          makePlaneRow({
            id: "row-1",
            repoPath: "/repo/alpha",
            liveKey: "term-1",
            attention: ["error"],
            attentionDetail: "Process crashed",
            attentionAt: 3000,
          }),
        ],
      },
      sessions: [
        {
          key: "term-1",
          repoPath: "/repo/alpha",
          label: "Claude",
          launcher: "claude",
          status: "running",
          attention: "Needs input",
          reveal: () => {},
        },
      ],
      paths,
    });

    expect(snapshot.total).toBe(1);
    expect(snapshot.failedCount).toBe(1);
    expect(snapshot.waitingCount).toBe(0);
    expect(snapshot.alerts[0]?.severity).toBe("danger");
    expect(snapshot.alerts[0]?.label).toBe("Failed");
    expect(snapshot.alerts[0]?.detail).toBe("Process crashed");
  });

  it("sorts danger alerts before warn alerts and breaks ties by most recent timestamp", () => {
    const activity = new Map<string, SessionActivity>([
      [
        "pty-warn-new",
        makeActivity({
          attention: {
            kind: "needs-you",
            urgency: "blocking",
            label: "Needs your input",
            detail: null,
            at: 9000,
          },
        }),
      ],
      [
        "pty-err-old",
        makeActivity({
          attention: {
            kind: "error",
            urgency: "error",
            label: "Stopped on an error",
            detail: null,
            at: 1000,
          },
        }),
      ],
      [
        "pty-err-new",
        makeActivity({
          attention: {
            kind: "error",
            urgency: "error",
            label: "Stopped on an error",
            detail: null,
            at: 5000,
          },
        }),
      ],
    ]);

    const snapshot = deriveAgentAlerts({
      sessions: [
        {
          key: "k-warn",
          repoPath: "/repo/a",
          label: "Claude",
          launcher: "claude",
          status: "running",
          sessionId: "pty-warn-new",
          reveal: () => {},
        },
        {
          key: "k-err-old",
          repoPath: "/repo/b",
          label: "Codex",
          launcher: "codex",
          status: "running",
          sessionId: "pty-err-old",
          reveal: () => {},
        },
        {
          key: "k-err-new",
          repoPath: "/repo/c",
          label: "Claude",
          launcher: "claude",
          status: "running",
          sessionId: "pty-err-new",
          reveal: () => {},
        },
      ],
      activity,
      paths,
    });

    expect(snapshot.alerts.map((a) => a.sessionId)).toEqual([
      "pty-err-new",
      "pty-err-old",
      "pty-warn-new",
    ]);
    expect(snapshot.failedCount).toBe(2);
    expect(snapshot.waitingCount).toBe(1);
    expect(snapshot.highestSeverity).toBe("danger");
  });

  it("includes urgent maviStore threads alongside PTY sessions and ignores non-urgent Mavi statuses", () => {
    const mavi: MaviAlertRecord[] = [
      {
        record: {
          key: "thread-needs-you",
          title: "Approve migration",
          target: { kind: "local", root: "/repo/backend" },
          lastActivityAt: 4000,
          sessionId: "mavi-1",
        },
        status: "needs_you",
      },
      {
        record: {
          key: "thread-failed",
          title: "Build pipeline",
          target: { kind: "local", root: "/repo/frontend" },
          lastActivityAt: 3000,
          sessionId: "mavi-2",
        },
        status: "failed",
      },
      {
        record: {
          key: "thread-working",
          title: "Refactor tests",
          target: { kind: "local", root: "/repo/frontend" },
          lastActivityAt: 5000,
          sessionId: "mavi-3",
        },
        status: "working",
      },
    ];

    const snapshot = deriveAgentAlerts({
      sessions: [
        {
          key: "term-1",
          repoPath: "/repo/core",
          label: "Claude",
          launcher: "claude",
          status: "running",
          attention: "Needs input",
          reveal: () => {},
        },
      ],
      mavi,
      paths,
    });

    expect(snapshot.total).toBe(3);
    expect(snapshot.failedCount).toBe(1);
    expect(snapshot.waitingCount).toBe(2);
    expect(snapshot.alerts.map((a) => a.id)).toEqual([
      "mavi:thread-failed",
      "mavi:thread-needs-you",
      "term:term-1",
    ]);
    expect(formatPillAlertSummary(snapshot)).toBe("3 alerts");
  });

  it("produces consistent count=1 and danger severity across RepoTabBar, TerminalPill, and DockHeader for a single failed agent", () => {
    const snapshot = deriveAgentAlerts({
      sessions: [
        {
          key: "term-fail",
          repoPath: "/repo/alpha",
          label: "Claude",
          launcher: "claude",
          status: "error",
          sessionId: "pty-fail",
          title: "Run tests",
          reveal: () => {},
        },
      ],
      plane: {
        roots: [
          makePlaneRow({
            id: "row-fail",
            repoPath: "/repo/alpha",
            liveKey: "term-fail",
            sessionId: "pty-fail",
            attention: ["error"],
          }),
        ],
      },
      paths,
    });

    // 1. RepoTabBar via computeTabLayout (collapsed group)
    const tabs = [
      makeTab({ id: "t1", path: "/repo/alpha", group: "work" }),
      makeTab({ id: "t2", path: "/repo/beta", group: "work", isActive: true }),
    ];
    const layout = computeTabLayout(tabs, ["work"], undefined, [], { enabled: false }, { repoAlerts: snapshot.byRepo });
    expect(layout.groups[0]?.alertCount).toBe(1);
    expect(layout.groups[0]?.alertSeverity).toBe("danger");

    // 2. TerminalPill via terminalPillView
    const pill = terminalPillView([], {
      open: false,
      repoPath: "/repo/beta",
      identity: paths,
      alerts: {
        total: snapshot.total,
        failed: snapshot.failedCount,
        waiting: snapshot.waitingCount,
        highestSeverity: snapshot.highestSeverity,
      },
    });
    expect(pill.alertCount).toBe(1);
    expect(pill.alertTone).toBe("danger");
    expect(pill.alertSummary).toBe("1 failed");
    expect(pill.summary).toBe("1 failed");

    // 3. DockHeader
    const dockHtml = render(DockHeader, {
      props: {
        section: "shell",
        onSection: () => {},
        os: "linux",
        repoName: "beta",
        repoPath: "/repo/beta",
        sessionCountLabel: "1 open / 32 limit",
        onToggleSessionList: () => {},
        agentAttention: snapshot.total,
        agentFailed: snapshot.failedCount,
        agentWaiting: snapshot.waitingCount,
        agentsRunning: 2,
      },
    }).body;
    expect(dockHtml).toContain('data-testid="dock-agents-failed"');
    expect(dockHtml).toContain('data-tone="danger"');
    expect(dockHtml).toContain("1 failed");
    expect(dockHtml).toContain('data-testid="dock-agents-running"');
    expect(dockHtml).toContain('data-testid="dock-agents-running-count">2<');
  });

  it("pickNextAlert skips the currently active visible shell tab and returns alerts in other tabs or Mavi threads", () => {
    const snapshot = deriveAgentAlerts({
      sessions: [
        {
          key: "term-active",
          repoPath: "/repo/alpha",
          label: "Claude",
          launcher: "claude",
          status: "error",
          sessionId: "pty-active",
          isActive: true,
          reveal: () => {},
        },
        {
          key: "term-other",
          repoPath: "/repo/beta",
          label: "Codex",
          launcher: "codex",
          status: "running",
          sessionId: "pty-other",
          attention: "Needs input",
          reveal: () => {},
        },
      ],
      paths,
    });

    const next = pickNextAlert(snapshot.alerts, {
      currentRepoPath: "/repo/alpha",
      activeSessionId: "pty-active",
      viewingShell: true,
      paths,
    });
    expect(next?.terminalKey).toBe("term-other");

    // When the only alert is the active visible shell tab, returns null
    const onlyActive = pickNextAlert([snapshot.alerts[0]!], {
      currentRepoPath: "/repo/alpha",
      activeSessionId: "pty-active",
      viewingShell: true,
      paths,
    });
    expect(onlyActive).toBeNull();
  });
});
