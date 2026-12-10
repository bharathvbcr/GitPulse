import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import DockAgentsSection, { type DockAgentRow } from "./DockAgentsSection.svelte";

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "DockAgentsSection.svelte"), "utf8");

const launchers = [
  { kind: "claude" as const, label: "Claude", disabled: false, title: "Start Claude" },
  { kind: "codex" as const, label: "Codex", disabled: true, title: "Codex is not installed" },
];
const hereRow: DockAgentRow = {
  id: "tab-1",
  launcher: "claude",
  title: "Fix login",
  detail: "main",
  status: { label: "Working", cls: "text-accent" },
  attention: "Waiting",
  active: true,
  unread: true,
};
const elseRow: DockAgentRow = { id: "reg-9", launcher: "codex", title: "Docs pass", detail: "other/wt", attention: "Failed" };

function html(over: Record<string, unknown> = {}) {
  return render(DockAgentsSection, {
    props: {
      here: [hereRow],
      elsewhere: [elseRow],
      launchers,
      followAgent: false,
      canFollow: true,
      onSelect: vi.fn(),
      onGoTo: vi.fn(),
      onLaunch: vi.fn(),
      onToggleFollow: vi.fn(),
      ...over,
    },
  }).body;
}

describe("DockAgentsSection: what the lens is", () => {
  it("says it lists agent sessions and that picking one returns to it in Shell", () => {
    expect(html({})).toContain('data-testid="dock-agents-hint"');
    expect(html({})).toContain("Pick one to return to it in Shell.");
  });
});

describe("DockAgentsSection", () => {
  it("renders active PTY rows in flat repository sections without search, grouping toggle, or attention tray", () => {
    const body = html();
    expect(body).toContain('data-agent-id="tab-1"');
    expect(body).toContain('data-agent-id="reg-9"');
    expect(body).not.toContain('data-testid="dock-agents-attention-tray"');
    expect(body).not.toContain('data-testid="dock-agents-repo-group"');
    expect(body).not.toContain('data-testid="dock-agents-search"');
    expect(body).not.toContain('data-testid="dock-agents-group-toggle"');
    expect(body).toContain("In this repository");
    expect(body).toContain("Other repositories");
    expect(body).toContain("Working");
    expect(body).toContain("Unread output");
    expect(body).toContain("other/wt");
    expect(body).toContain('aria-current="true"');
  });

  it("wires here rows to onSelect and elsewhere rows to onGoTo", () => {
    expect(source).toContain("{@render rowList(sortedHere, onSelect, true)}");
    expect(source).toContain("{@render rowList(sortedElsewhere, onGoTo, false, true)}");
    expect(source).toContain("onclick={() => onPick(row.id)}");
  });

  it("wires launchers to onLaunch and renders disabled ones disabled", () => {
    const body = html();
    expect(body).toContain('data-testid="dock-agents-launch-claude"');
    expect(body).toMatch(/<button[^>]*data-testid="dock-agents-launch-codex"[^>]*disabled/);
    expect(body).not.toMatch(/<button[^>]*data-testid="dock-agents-launch-claude"[^>]*disabled/);
    expect(source).toContain("onclick={() => onLaunch(launcher.kind)}");
  });

  it("shows the empty state only when nothing runs anywhere", () => {
    const body = html({ here: [], elsewhere: [] });
    expect(body).toContain('data-testid="dock-agents-empty"');
    expect(body).toContain("No agents running");
    expect(html()).not.toContain("dock-agents-empty");
    const onlyElsewhere = html({ here: [], initialGroupMode: "flat" });
    expect(onlyElsewhere).toContain("None in this repository");
    expect(onlyElsewhere).not.toContain("dock-agents-empty");
  });

  it("draws Failed as danger and other attention as warn", () => {
    const body = html();
    expect(body).toMatch(/data-tone="danger"[^>]*>Failed/);
    expect(body).toMatch(/data-tone="warn"[^>]*>Waiting/);
  });

  it("reflects follow state in aria-pressed and disables it when it cannot follow", () => {
    expect(html({ followAgent: true })).toMatch(/data-testid="dock-agents-follow"[^>]*aria-pressed="true"|aria-pressed="true"[^>]*data-testid="dock-agents-follow"/);
    expect(html({ followAgent: false })).toMatch(/aria-pressed="false"/);
    expect(html({ canFollow: false })).toMatch(/<button[^>]*data-testid="dock-agents-follow"[^>]*disabled/);
  });

  it("always shows a status slot: Idle fallback only when status is absent", () => {
    expect(html()).toContain(">Idle<");
    const withStatus = html({ elsewhere: [] });
    expect(withStatus).toContain(">Working<");
    expect(withStatus).not.toContain(">Idle<");
  });

  it("gives rows an action title", () => {
    const body = html();
    expect(body).toContain("Show in Shell \u2014 Fix login");
    expect(body).toContain("Go to Docs pass in other/wt");
    expect(html({ elsewhere: [{ ...elseRow, detail: "" }] })).toContain('title="Go to Docs pass"');
  });

  it("adds accent classes to Follow only when pressed", () => {
    const on = html({ followAgent: true });
    const off = html({ followAgent: false });
    expect(on).toMatch(/<button[^>]*data-testid="dock-agents-follow"[^>]*/);
    expect(on.match(/<button[^>]*data-testid="dock-agents-follow"[^>]*>/)![0]).toContain("text-accent bg-accent/15");
    expect(off.match(/<button[^>]*data-testid="dock-agents-follow"[^>]*>/)![0]).not.toContain("bg-accent/15");
    expect(on).toContain("Follow edits");
  });

  it("draws a hover/focus arrow that is aria-hidden", () => {
    expect(source).toContain("group-hover:opacity-100 group-focus-visible:opacity-100");
    const body = html();
    expect(body).toMatch(/<svg[^>]*opacity-0[^>]*aria-hidden="true"|<svg[^>]*aria-hidden="true"[^>]*opacity-0/);
  });

  it("renders heading counts as count chips", () => {
    expect(html()).toContain('data-kind="count"');
  });

  it("says in view why no agent can start when every launcher is disabled", () => {
    const full = "All 32 terminal sessions are open — close one under ⋯ → All sessions, or raise the limit in Settings → Agents";
    const blocked = html({ launchers: launchers.map((launcher) => ({ ...launcher, disabled: true, title: full })) });
    expect(blocked).toContain('data-testid="dock-agents-blocked"');
    expect(blocked).toContain('role="status"');
    expect(blocked).toContain(full);
    // One launcher still able to start: no blocked notice, the tooltips carry the rest.
    expect(html()).not.toContain("dock-agents-blocked");
  });

  it("explains a disabled Follow edits", () => {
    expect(html({ canFollow: false })).toContain('title="Open a repository to follow agent edits"');
  });

  it("renders running indicators, repo logos, done checkmarks, attentionDetail, and Open All Agents link", () => {
    const runningHere: DockAgentRow = {
      id: "tab-run",
      launcher: "claude",
      title: "Build search",
      detail: "main",
      repoPath: "/work/gitpulse",
      repoName: "GitPulse",
      checkout: "main",
      status: { label: "Running", cls: "text-accent" },
      running: true,
    };
    const doneHere: DockAgentRow = {
      id: "tab-done",
      launcher: "claude",
      title: "Patch tests",
      detail: "main",
      repoPath: "/work/gitpulse",
      repoName: "GitPulse",
      status: { label: "Done", cls: "text-ok" },
      done: true,
    };
    const attElse: DockAgentRow = {
      id: "reg-att",
      launcher: "codex",
      title: "Migrate schema",
      detail: "Beta · db",
      repoPath: "/work/beta",
      repoName: "Beta",
      attention: "Needs input",
      attentionDetail: "Approve ALTER TABLE migration",
    };
    const body = html({
      here: [runningHere, doneHere],
      elsewhere: [attElse],
      currentRepoPath: "/work/gitpulse",
      currentRepoName: "GitPulse",
      onOpenGlobalAgents: () => {},
    });
    expect(body).not.toContain('data-testid="dock-agents-attention-tray"');
    expect(body).not.toContain('data-testid="dock-agents-repo-group"');
    expect(body).not.toContain('data-testid="dock-agents-search"');
    expect(body).not.toContain('data-testid="dock-agents-group-toggle"');
    expect(body).toContain('data-testid="dock-agents-open-global"');
    expect(body).toContain("Open All Agents");
    expect(body).toContain('data-testid="dock-agent-running"');
    expect(body).toContain('data-testid="dock-agent-live-dot"');
    expect(body).toContain('data-testid="dock-agent-done"');
    expect(body).toContain("Approve ALTER TABLE migration");
    expect(body).toContain("data-repo-logo");
    expect(body).toContain('data-testid="dock-agents-pinned-header"');
    expect(body).toContain('data-testid="dock-agents-list"');
  });

  it("renders active badge and recency timestamp", () => {
    const activeHere: DockAgentRow = {
      id: "tab-act",
      launcher: "claude",
      title: "Fix auth",
      detail: "GitPulse",
      repoPath: "/work/gitpulse",
      repoName: "GitPulse",
      checkout: null,
      active: true,
      running: true,
      status: { label: "Running", cls: "text-accent" },
      lastActivityAt: Date.now() - 120_000,
    };
    const elsePrimary: DockAgentRow = {
      id: "reg-prim",
      launcher: "codex",
      title: "Lint code",
      detail: "Alpha",
      repoPath: "/work/alpha",
      repoName: "Alpha",
      checkout: null,
      running: false,
      status: { label: "Idle", cls: "text-textMuted" },
    };
    const body = html({
      here: [activeHere],
      elsewhere: [elsePrimary],
      currentRepoPath: "/work/gitpulse",
      currentRepoName: "GitPulse",
    });
    expect(body).toContain('data-testid="dock-agent-active"');
    expect(body).toContain('data-testid="dock-agent-age"');
    expect(body).toContain("2m ago");
  });

  it("sorts attention and done rows ahead of running and idle rows", () => {
    const idleRow: DockAgentRow = { id: "t-idle", launcher: "claude", title: "Idle agent", status: { label: "Idle", cls: "text-textMuted" } };
    const runRow: DockAgentRow = { id: "t-run", launcher: "claude", title: "Run agent", status: { label: "Running", cls: "text-accent" }, running: true };
    const doneRow: DockAgentRow = { id: "t-done", launcher: "claude", title: "Done agent", status: { label: "Done", cls: "text-ok" }, done: true };
    const failRow: DockAgentRow = { id: "t-fail", launcher: "claude", title: "Fail agent", attention: "Failed" };
    const body = html({ here: [idleRow, runRow, doneRow, failRow], elsewhere: [] });
    const order = ["t-fail", "t-done", "t-run", "t-idle"].map((id) => body.indexOf(`data-agent-id="${id}"`));
    expect(order.every((i) => i > -1)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
  });

  it("shows No gate on a local Antigravity row, and nothing new on Claude (spec 004 T-05)", () => {
    const agyRow: DockAgentRow = { id: "tab-agy", launcher: "agy", title: "Refactor", detail: "main", attention: "Waiting" };
    const withAgy = html({ here: [agyRow], elsewhere: [] });
    expect(withAgy.match(/No gate/g)?.length).toBe(1);
    expect(withAgy).toContain('data-testid="dock-agent-no-gate"');
    const claudeOnly = html({ here: [hereRow], elsewhere: [] });
    expect(claudeOnly).not.toContain("No gate");
    expect(claudeOnly).not.toContain('data-testid="dock-agent-no-gate"');
  });

  it("badges a row whose session runs with less isolation than asked, here and elsewhere, with the backend's reason", () => {
    const reason = "Network allowlist not enforced: the provider sandbox has no egress proxy port.";
    const isolation = {
      owner: "provider_codex",
      posture: "contained",
      runtime: "auto",
      egress_mode: "open",
      limits: { memory_mib: 4096, cpus: 2, pids_limit: 512 },
      degraded_reason: reason,
    } as const;
    const body = html({
      here: [{ ...hereRow, isolation }],
      elsewhere: [{ ...elseRow, isolation }],
      initialGroupMode: "flat",
    });
    expect(body.match(/data-testid="dock-agent-isolation-reduced"/g)?.length).toBe(2);
    expect(body).toContain("Isolation reduced");
    expect(body).toContain(reason);
    const asked = html({ here: [{ ...hereRow, isolation: { ...isolation, degraded_reason: undefined } }], elsewhere: [elseRow] });
    expect(asked).not.toContain('data-testid="dock-agent-isolation-reduced"');
    expect(html()).not.toContain('data-testid="dock-agent-isolation-reduced"');
  });
});
