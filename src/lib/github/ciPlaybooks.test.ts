import { describe, expect, it } from "vitest";
import {
  createDefaultPlaybook,
  describePlaybookSkipReason,
  formatCooldownSecs,
  formatTriggerBudget,
  isOverridableGuardrail,
} from "./ciPlaybooks";

describe("ciPlaybooks helpers", () => {
  it("defaults newly created playbooks to suggest mode (auto_launch: false)", () => {
    const pb = createDefaultPlaybook(1);
    expect(pb.auto_launch).toBe(false);
    expect(pb.enabled).toBe(true);
    expect(pb.max_retries).toBe(3);
    expect(pb.cooldown_secs).toBe(300);
  });

  it("formats guardrail skip reasons and marks overridable stops", () => {
    expect(
      describePlaybookSkipReason({ kind: "retry_budget_exhausted", attempts: 3, max_retries: 3 }),
    ).toBe("Retry limit reached (3/3)");
    expect(
      describePlaybookSkipReason({ kind: "cooldown_active", retry_after_secs: 125 }),
    ).toBe("Cooldown active (2m 5s remaining)");
    expect(
      describePlaybookSkipReason({ kind: "duplicate_head_sha", head_sha: "abcdef1234567890" }),
    ).toBe("Already evaluated for commit abcdef1");

    expect(isOverridableGuardrail({ kind: "retry_budget_exhausted", attempts: 2, max_retries: 2 })).toBe(true);
    expect(isOverridableGuardrail({ kind: "cooldown_active", retry_after_secs: 30 })).toBe(true);
    expect(isOverridableGuardrail({ kind: "duplicate_head_sha", head_sha: "abc" })).toBe(true);
    expect(isOverridableGuardrail({ kind: "no_matching_playbook" })).toBe(false);
    expect(formatCooldownSecs(45)).toBe("45s");
    expect(formatCooldownSecs(120)).toBe("2m");
  });

  it("formats trigger attempt budget cleanly", () => {
    expect(
      formatTriggerBudget({
        decision: "trigger",
        playbook_id: "pb-1",
        task_id: "ci-fix-1",
        task_title: "Fix",
        repo_path: "/r",
        branch: "main",
        base_sha: "abc",
        launcher: "claude",
        prompt: "p",
        attempt_number: 1,
        remaining_retries: 2,
        labels: [],
        acceptance_criteria: [],
        snippet: {
          framed_text: "",
          stripped_bidi_and_control: 0,
          redacted_secrets: 0,
          truncated: false,
          kept_lines: 0,
        },
      }),
    ).toBe("run 1/3 · 2 left");
  });
});
