import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { PERMISSION_MODES } from "../terminal/agentDefaults";
import { createTerminalLaunchRequests } from "../terminal/launchRequests";
import { initialState, openRunnerTab, openTab, tabLabel, MAX_STRIP_TABS, type TabState } from "../terminal/tabs";
import {
  detachNotice,
  isRunnerLauncher,
  isRunnerMode,
  markRunnerPty,
  runnerLabelOfPty,
  runnerLabelOfTab,
  RUNNER_LAUNCHERS,
  RUNNER_MODES,
  UNGATED_WORD,
  ungatedNotice,
  type RunnerTabSpec,
} from "./tab";

const here = dirname(fileURLToPath(import.meta.url));
const read = (...parts: string[]) => readFileSync(join(here, ...parts), "utf8");

const start: RunnerTabSpec = { kind: "start", runnerId: "r-1", label: "Mini", launcher: "claude", mode: "ask", prompt: null };

describe("what a runner runs", () => {
  it("is exactly inspect, ask and edit in Claude or Codex", () => {
    expect([...RUNNER_MODES]).toEqual(["inspect", "ask", "edit"]);
    expect([...RUNNER_LAUNCHERS]).toEqual(["claude", "codex"]);
    for (const refused of ["bypass", "preapproved", "auto_review", "", "Ask", undefined, null]) {
      expect(isRunnerMode(refused), String(refused)).toBe(false);
    }
    for (const local of ["shell", "manvi", "grok", "agy"]) expect(isRunnerLauncher(local), local).toBe(false);
  });

  it("matches the lists Rust holds, read from its source: the agents it runs and the three modes it refuses", () => {
    const rust = read("..", "..", "..", "src-tauri", "src", "runner", "launch.rs");
    const launchers = /pub const LAUNCHERS: \[&str; \d+\] = \[([^\]]*)\];/.exec(rust)?.[1] ?? "";
    const refused = /pub const REFUSED_MODES: \[&str; \d+\] = \[([^\]]*)\];/.exec(rust)?.[1] ?? "";
    const names = (list: string) => [...list.matchAll(/"([a-z_]+)"/g)].map((match) => match[1]);
    expect(names(launchers)).toEqual([...RUNNER_LAUNCHERS]);
    expect(PERMISSION_MODES.filter((mode) => !names(refused).includes(mode))).toEqual([...RUNNER_MODES]);
    expect(names(refused).sort()).toEqual(["auto_review", "bypass", "preapproved"]);
  });

  it("says remote · ungated with the runner named, and what closing does", () => {
    expect(UNGATED_WORD).toBe("remote · ungated");
    expect(ungatedNotice("Mini")).toBe(
      "Waylode's command gate, collision guard and notifications do not run on Mini; only the agent's own permission mode applies.",
    );
    expect(detachNotice("Mini")).toContain("only detaches");
    expect(detachNotice("Mini")).toContain("keeps running");
    expect(detachNotice("Mini")).toContain("Fleet → Machines");
  });
});

describe("the tab a runner request opens", () => {
  it("is an agent tab of that kind carrying its spec, named for where it runs", () => {
    const state = openRunnerTab(initialState(), start);
    const tab = state.tabs.at(-1);
    expect(tab).toMatchObject({ launcher: "claude", runner: start, name: "Claude on Mini" });
    expect(state.activeId).toBe(tab?.id);
    expect(tabLabel(tab!)).toBe("Claude on Mini");
    expect(initialState().tabs[0].runner).toBeUndefined();
    expect(openTab(initialState(), "claude").tabs.at(-1)?.runner).toBeUndefined();
  });

  it("opens a reconnect the same way and is refused, unchanged, at the strip's ceiling", () => {
    const reconnect: RunnerTabSpec = { kind: "reconnect", sessionId: "s1", label: "Mini", launcher: "codex" };
    expect(openRunnerTab(initialState(), reconnect).tabs.at(-1)).toMatchObject({ launcher: "codex", runner: reconnect });
    const full: TabState = {
      tabs: Array.from({ length: MAX_STRIP_TABS }, (_, i) => ({ id: `t${i}`, launcher: "shell" as const, title: null })),
      activeId: "t0",
    };
    expect(openRunnerTab(full, start)).toBe(full);
  });
});

describe("requesting a runner tab", () => {
  it("hands the dock the spec, once, and refuses a mode or an agent a runner does not run", async () => {
    const requests = createTerminalLaunchRequests();
    const done = requests.requestRunner("/repo", { ...start, signinAccount: "work" });
    const claimed = requests.take("/repo");
    expect(claimed?.runner).toEqual({ ...start, signinAccount: "work" });
    expect(claimed?.launcher).toBe("claude");
    claimed?.complete();
    await done;

    const bad = [
      { ...start, mode: "bypass" },
      { ...start, mode: "preapproved" },
      { ...start, mode: "auto_review" },
      { ...start, launcher: "shell" },
      { ...start, launcher: "agy" },
    ];
    for (const spec of bad) {
      // @ts-expect-error testing runtime guard
      await expect(requests.requestRunner("/repo", spec), JSON.stringify(spec)).rejects.toThrow(/Inspect, Ask or Edit/);
    }
    await expect(
      requests.requestRunner("/repo", { ...start, attemptId: "run-1", signinAccount: "work" }),
    ).rejects.toThrow(/sign-in account/);
    expect(get(requests)).toBeNull();
  });

  it("bounds the first message the way every agent prompt is bounded", async () => {
    const requests = createTerminalLaunchRequests();
    await expect(requests.requestRunner("/repo", { ...start, prompt: "x".repeat(16_001) })).rejects.toThrow(/16000 bytes/);
    await expect(requests.requestRunner("/repo", { ...start, prompt: "a\0b" })).rejects.toThrow();
    await expect(requests.requestRunner("", start)).rejects.toThrow(/Open a repository/);
  });
});

describe("the mark on a runner's PTY", () => {
  it("is kept for the PTY it names and for no other", () => {
    expect(runnerLabelOfPty("term-9-0")).toBeNull();
    markRunnerPty("term-9-0", "Mini");
    expect(runnerLabelOfPty("term-9-0")).toBe("Mini");
    expect(runnerLabelOfPty("term-9-1")).toBeNull();
    expect(runnerLabelOfPty(null)).toBeNull();
    expect(runnerLabelOfPty("")).toBeNull();
  });

  it("makes a tab that took a marked PTY over a runner tab, with no spec of its own", () => {
    markRunnerPty("term-9-7", "Mini");
    expect(runnerLabelOfTab({ attachSessionId: "term-9-7" })).toBe("Mini");
    expect(runnerLabelOfTab({ attachSessionId: "term-9-8" })).toBeNull();
    expect(runnerLabelOfTab({})).toBeNull();
    expect(runnerLabelOfTab({ runner: start, attachSessionId: "term-9-8" })).toBe("Mini");
  });

  it("is bounded: a long run of runner tabs forgets the oldest, not the newest", () => {
    for (let i = 0; i < 80; i += 1) markRunnerPty(`term-bound-${i}`, "Mini");
    expect(runnerLabelOfPty("term-bound-79")).toBe("Mini");
    expect(runnerLabelOfPty("term-bound-0")).toBeNull();
  });
});

describe("the view in runner mode, read from its source", () => {
  const session = read("..", "components", "TerminalSession.svelte");

  it("turns the OSC 7, 133, 7501 and frame-probe handlers off before they read a payload", () => {
    for (const osc of ["FRAME_PROBE_OSC", "7", "133", "7501"]) {
      const at = session.indexOf(`registerOscHandler(${osc}, (payload) => {`);
      expect(at, osc).toBeGreaterThan(-1);
      const body = session.slice(at, at + 400);
      expect(body, osc).toMatch(/if \(isRunner\) return true;[\s\S]*?(parse|handleFrameProbeCommand)/);
    }
  });

  it("starts no local process for a taken-over runner window, and the dock keys its guards on the helper", () => {
    expect(session).toContain("if (isRunner && attachPending === null) throw new Error(");
    expect(session).toContain("disabled={!!taskRunId || (isRunner && !runner)}");
    const panel = read("..", "components", "TerminalPanel.svelte");
    expect(panel).toContain("runner={tab.runner}");
    expect(panel).toContain('data-testid="terminal-tab-runner-badge"');
    expect(panel).toContain(">{UNGATED_WORD}</span>");
    expect(panel.replace("runner={tab.runner}", "")).not.toMatch(/\btab\.runner\b|candidate\.runner|activeTab\.runner/);
    expect(panel.match(/runnerLabelOfTab\(/g)?.length ?? 0).toBeGreaterThanOrEqual(8);
  });

  it("never sends an acknowledgement and never reads the saved permission default for a runner", () => {
    expect(session).toContain("if (taskRunId) return null;\n    if (isRunner) return null;");
    expect(session).toContain("if (runner) return spawnRunner(runner, rows, cols);");
    const spawnRunner = session.slice(session.indexOf("async function spawnRunner"), session.indexOf("function createLifecycle"));
    expect(spawnRunner).not.toMatch(/acknowledg/i);
    expect(spawnRunner).toContain("if (runnerSessionId) return runnerApi.reconnect");
  });

  it("keeps a runner out of local agent tracking, vault secrets, and program title reach", () => {
    expect(session).toContain('(launcher === "claude" || launcher === "agy") && !taskRunId && !isRunner');
    // A runner tab spreads runner fields and never the local `launcher`.
    expect(session).toContain("...(isRunner ? { runner: true, ...(runnerLabel ? { runnerLabel } : {}) } : { launcher })");
    expect(session).toContain("vault not available on remote runners");
    expect(session).toContain("remote · ungated");
    expect(session).not.toMatch(/runner-tab-banner[\s\S]{0,400}\{title\}/);
  });
});
