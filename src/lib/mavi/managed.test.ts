import { describe, expect, it } from "vitest";
import { applyLine, emptyThread } from "./reduce";
import type { MaviPolicyStatus, ToolItem, TurnEndItem } from "./types";

describe("managed Mavi timeline reducer extensions", () => {
  const allStatuses: readonly MaviPolicyStatus[] = [
    "allowed",
    "demoted",
    "granted",
    "widened",
    "degraded",
    "warned",
    "blocked",
    "unchecked",
  ];

  it.each(allStatuses)("parses 8-status policy_verdict=%s and decision_id on control_request", (status) => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "control_request",
        request_id: `req-${status}`,
        request: {
          subtype: "can_use_tool",
          tool_name: "Bash",
          input: { command: "git push --force" },
          decision_id: `dec-${status}`,
          policy_verdict: {
            status,
            reason: `Policy evaluated as ${status}`,
            rule: "host.command.guard",
            risk: "high",
          },
        },
      }),
      1,
    );

    const tool = state.items.find((i): i is ToolItem => i.kind === "tool");
    expect(tool).toBeDefined();
    expect(tool?.approval?.decisionId).toBe(`dec-${status}`);
    expect(tool?.approval?.policyVerdict?.status).toBe(status);
    expect(tool?.approval?.policyVerdict?.rule).toBe("host.command.guard");
  });

  it("attaches mavi_turn_verification to the matching TurnEndItem", () => {
    const state = emptyThread();
    applyLine(state, JSON.stringify({ type: "mavi_user", text: "Fix failing test" }), 1);
    applyLine(
      state,
      JSON.stringify({
        type: "result",
        subtype: "success",
        is_error: false,
        total_cost_usd: 0.04,
      }),
      2,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_turn_verification",
        turn: 1,
        status: "degraded",
        summary: "1 check skipped (offline environment)",
        checks_total: 4,
        checks_skipped: 1,
        evidence_id: "ev-dc-42",
        details: "cargo test: passed\nintegration: skipped (offline)",
      }),
      3,
    );

    const end = state.items.find((i): i is TurnEndItem => i.kind === "turn_end");
    expect(end).toBeDefined();
    expect(end?.verification?.status).toBe("degraded");
    expect(end?.verification?.summary).toBe("1 check skipped (offline environment)");
    expect(end?.verification?.evidenceId).toBe("ev-dc-42");
    expect(end?.verification?.checksTotal).toBe(4);
    expect(end?.verification?.checksSkipped).toBe(1);
  });
});
