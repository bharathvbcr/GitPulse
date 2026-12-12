import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import MaviApproval from "./MaviApproval.svelte";
import MaviTimeline from "./MaviTimeline.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ToolItem } from "../../mavi/types";
import type { PolicyStatus, PolicyVerdict } from "../../workbench/types";

function makeVerdict(status: PolicyStatus, overrides: Partial<PolicyVerdict> = {}): PolicyVerdict {
  return {
    status,
    checked: status !== "unchecked",
    target: "git push origin main",
    rule: status === "unchecked" ? "" : `command.${status}`,
    severity: status === "blocked" ? "hard" : status === "warned" ? "warn" : "",
    reason: `Verdict reason for ${status}`,
    demoted: "",
    grant_id: "",
    granted_by: "",
    widened: "",
    degraded: status === "degraded" ? ["policy engine timeout"] : [],
    task_id: "",
    detail: status === "unchecked" ? "manvi binary not found" : "",
    detail_code: status === "unchecked" ? "not_installed" : "",
    ...overrides,
  };
}

function makeTool(policy: PolicyVerdict): ToolItem {
  return {
    kind: "tool",
    id: `t-${policy.status}`,
    turn: 1,
    name: "Bash",
    input: { command: "git push origin main" },
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: `req-${policy.status}`,
      state: "open",
      reason: "Push to protected branch",
      policy,
    },
    background: false,
    startedAt: null,
  };
}

describe("MaviApproval Manvi policy verdicts", () => {
  const allStatuses: PolicyStatus[] = [
    "allowed",
    "demoted",
    "granted",
    "widened",
    "degraded",
    "warned",
    "blocked",
    "unchecked",
  ];

  it("renders a distinct policy badge for every one of the 8 PolicyStatus variants", () => {
    for (const status of allStatuses) {
      const { body } = render(MaviApproval, {
        props: {
          tool: makeTool(makeVerdict(status)),
          root: "/repo",
          onAnswer: () => {},
        },
      });
      expect(body).toContain(`data-policy-status="${status}"`);
      expect(body).toContain("data-policy-summary");
      if (status !== "unchecked") {
        expect(body).toContain(`command.${status}`);
      }
    }
  });

  it("disables Allow for blocked and gate_failed verdicts while keeping it enabled for unchecked not_installed and warned", () => {
    const blocked = render(MaviApproval, {
      props: { tool: makeTool(makeVerdict("blocked")), root: "/repo", onAnswer: () => {} },
    }).body;
    expect(blocked).toContain("Blocked by Manvi policy");

    const gateFailed = render(MaviApproval, {
      props: {
        tool: makeTool(makeVerdict("unchecked", { detail_code: "timeout", detail: "sidecar timed out" })),
        root: "/repo",
        onAnswer: () => {},
      },
    }).body;
    expect(gateFailed).toContain("Blocked by Manvi policy");

    const notInstalled = render(MaviApproval, {
      props: {
        tool: makeTool(makeVerdict("unchecked", { detail_code: "not_installed" })),
        root: "/repo",
        onAnswer: () => {},
      },
    }).body;
    expect(notInstalled).toContain("Unchecked");
    expect(notInstalled).not.toContain("Blocked by Manvi policy");

    const warned = render(MaviApproval, {
      props: {
        tool: makeTool(makeVerdict("warned", { rule: "command.protected_branch_push" })),
        root: "/repo",
        onAnswer: () => {},
      },
    }).body;
    expect(warned).toContain("Warned");
    expect(warned).toContain("command.protected_branch_push");
    expect(warned).not.toContain("Blocked by Manvi policy");
  });
});

describe("MaviTimeline turn verification footer", () => {
  it("renders Verify turn button on task-bound completed turns and shows verification status chips", () => {
    const thread = emptyThread();
    thread.turn = 2;
    thread.items = [
      { kind: "user", id: "u1", turn: 1, text: "Implement policy gate", at: 1000, attachments: [] },
      { kind: "assistant", id: "a1", turn: 1, messageId: "m1", text: "Done.", streaming: false, final: true },
      { kind: "turn_end", id: "e1", turn: 1, ok: true, interrupted: false, subtype: "success", durationMs: 2200, costUsd: 0.04 },
    ];
    thread.turnFiles[1] = {
      available: true,
      partial: false,
      moved: [{ path: "src-tauri/src/mavi/session.rs", code: "M" }],
      reason: null,
      boundTaskId: "task-123",
    };
    thread.turnVerifications[1] = {
      turn: 1,
      taskId: "task-123",
      requestId: "req-v1",
      state: "passed",
      outcome: "passed",
      summary: "All checks passed",
      degraded: [],
      error: null,
      atMs: 2500,
    };

    const { body } = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: false,
        onAnswer: () => {},
        onVerifyTurn: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-verify-turn-btn"');
    expect(body).toContain("Verify turn");
    expect(body).toContain('data-turn-verification="passed"');
    expect(body).toContain("Passed");
  });
});
