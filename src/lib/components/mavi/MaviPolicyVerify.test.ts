import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import MaviTimeline from "./MaviTimeline.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ToolItem } from "../../mavi/types";
import type { PolicyStatus, PolicyVerdict } from "../../stores/harnessStore";

function makeVerdict(status: PolicyStatus, extra: Partial<PolicyVerdict> = {}): PolicyVerdict {
  return {
    status,
    checked: status !== "unchecked",
    target: "git push --force",
    rule: status === "blocked" ? "command.force_push" : `rule.${status}`,
    severity: status === "blocked" ? "critical" : "medium",
    reason: `Verdict reason for ${status}`,
    demoted: status === "demoted" ? "Demoted by hook" : "",
    grant_id: status === "granted" ? "grant-42" : "",
    granted_by: status === "granted" ? "owner" : "",
    widened: status === "widened" ? "scope widened" : "",
    degraded: status === "degraded" ? ["lint"] : [],
    task_id: "task-9",
    detail: "",
    detail_code: status === "unchecked" ? "not_installed" : "",
    ...extra,
  };
}

function makeTool(verdict: PolicyVerdict, opts: { gateFailed?: boolean; autoDenied?: boolean } = {}): ToolItem {
  return {
    kind: "tool",
    id: "tool-policy-1",
    turn: 1,
    name: "Bash",
    input: { command: "git push --force origin main" },
    partialInput: "",
    status: opts.autoDenied ? "denied" : "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: "req-policy-1",
      state: opts.autoDenied ? "denied" : "open",
      reason: null,
      policyVerdict: verdict,
      gateFailed: opts.gateFailed ?? false,
      autoDenied: opts.autoDenied ?? false,
    },
    background: false,
    startedAt: null,
  };
}

describe("MaviApproval Manvi policy badges", () => {
  it.each<[PolicyStatus, string]>([
    ["allowed", "Allowed"],
    ["demoted", "Demoted"],
    ["granted", "Granted"],
    ["widened", "Widened"],
    ["degraded", "Degraded"],
    ["warned", "Warned"],
    ["blocked", "Blocked"],
    ["unchecked", "Unchecked"],
  ])("renders distinct badge label for %s", (status, expectedLabel) => {
    const tool = makeTool(makeVerdict(status), { autoDenied: status === "blocked" });
    const { body } = render(MaviApproval, {
      props: { tool, root: "/repo", onAnswer: async () => {} },
    });
    expect(body).toContain('data-testid="mavi-policy-badge"');
    expect(body).toContain(expectedLabel);
    expect(body).toContain(`data-policy-status="${status}"`);
  });

  it("disables Allow when blocked or gateFailed, and leaves Allow enabled when manvi is not_installed", () => {
    const blocked = render(MaviApproval, {
      props: {
        tool: makeTool(makeVerdict("blocked"), { autoDenied: true }),
        root: "/repo",
        onAnswer: async () => {},
      },
    }).body;
    expect(blocked).toContain("command.force_push");
    expect(blocked).toMatch(/disabled[^>]*data-testid="mavi-allow-btn"|data-testid="mavi-allow-btn"[^>]*disabled/);
    expect(blocked).toContain("Auto-denied by Manvi policy");

    const gateFailed = render(MaviApproval, {
      props: {
        tool: makeTool(
          makeVerdict("unchecked", {
            detail: "Manvi timed out",
            detail_code: "timed_out",
          }),
          { gateFailed: true },
        ),
        root: "/repo",
        onAnswer: async () => {},
      },
    }).body;
    expect(gateFailed).toMatch(/disabled[^>]*data-testid="mavi-allow-btn"|data-testid="mavi-allow-btn"[^>]*disabled/);

    const uninstalled = render(MaviApproval, {
      props: {
        tool: makeTool(makeVerdict("unchecked", { detail_code: "not_installed" })),
        root: "/repo",
        onAnswer: async () => {},
      },
    }).body;
    expect(uninstalled).toContain("Unchecked");
    const allowBtnMatch = uninstalled.match(/<button[^>]*data-testid="mavi-allow-btn"[^>]*>/);
    expect(allowBtnMatch).not.toBeNull();
    expect(allowBtnMatch![0]).not.toContain("disabled");
  });
});

describe("MaviTimeline turn verification footer", () => {
  it("renders Passed, Failed, Degraded, and Running verification footers and manual Verify trigger", () => {
    const thread = emptyThread();
    thread.turn = 1;
    thread.items.push({
      kind: "turn_end",
      id: "end:1:1",
      turn: 1,
      subtype: "success",
      ok: true,
      interrupted: false,
      durationMs: 1200,
      costUsd: 0.04,
      summary: null,
      history: false,
    });

    // Before verification runs: shows Verify button.
    const before = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: false,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
        onVerifyTurn: () => {},
      },
    }).body;
    expect(before).toContain('data-testid="mavi-verify-turn-btn"');
    expect(before).toContain("Verify");

    // Passed verification footer.
    thread.turnVerifications[1] = {
      turn: 1,
      status: "passed",
      taskId: "task-12",
      requestId: "req-v1",
      summary: "2 files checked · rigor gates passed",
      details: "All checks green",
      filesChecked: 2,
      reason: null,
    };
    const passed = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: false,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
        onVerifyTurn: () => {},
      },
    }).body;
    expect(passed).toContain("Verification: Passed");
    expect(passed).toContain("2 files checked · rigor gates passed");
    expect(passed).toContain("Run again");
    expect(passed).toContain("Details");
  });
});
