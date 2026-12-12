import { describe, expect, it, vi } from "vitest";
import { AGENT_MESSAGE_MAX_BYTES, messageProblem } from "../workbench/sendToAgent";
import {
  checkStatusLabel,
  dispatchCiFailureToAgent,
  failedStepsOfJob,
  formatCiFailureForAgent,
  isCheckFailed,
  isCheckPassed,
  isCheckPending,
  stripAnsiAndControls,
} from "./ciAgentPrompt";

describe("stripAnsiAndControls", () => {
  it("strips ANSI CSI/OSC sequences, bidi overrides, and unsafe controls while keeping newlines and tabs", () => {
    const raw = "\u001b[31mFAILED\u001b[0m\u0007 at src/lib.rs:12\u202e\r\n\t\u001b]0;window\u0007left: 1\nright: 2";
    expect(stripAnsiAndControls(raw)).toBe("FAILED at src/lib.rs:12\n\tleft: 1\nright: 2");
  });
});

describe("check status helpers", () => {
  it("classifies failed, pending, and passed checks", () => {
    expect(isCheckFailed({ status: "COMPLETED", conclusion: "FAILURE" })).toBe(true);
    expect(isCheckPassed({ status: "COMPLETED", conclusion: "SUCCESS" })).toBe(true);
    expect(isCheckPending({ status: "IN_PROGRESS", conclusion: "" })).toBe(true);
    expect(checkStatusLabel({ status: "COMPLETED", conclusion: "TIMED_OUT" })).toBe("Timed out");
  });

  it("extracts failed steps from a job", () => {
    const failed = failedStepsOfJob({
      steps: [
        { name: "Checkout", status: "completed", conclusion: "success", number: 1 },
        { name: "Run cargo test", status: "completed", conclusion: "failure", number: 2 },
      ],
    });
    expect(failed.map((s) => s.name)).toEqual(["Run cargo test"]);
  });
});

describe("formatCiFailureForAgent", () => {
  it("formats sanitized PR failure prompt with workflow, branch, failing step, and log tail", () => {
    const prompt = formatCiFailureForAgent({
      prNumber: 418,
      prTitle: "Add worktree\u202e hook preview",
      workflowName: "CI",
      checkName: "rust-tests (ubuntu-latest)",
      branch: "feat/ci-log-viewer",
      headSha: "a4c91f2",
      failedSteps: ["Run cargo test --workspace"],
      url: "https://github.com/acme/gitpulse/actions/runs/987654321",
      logTail: "\u001b[31mtest actions_test ... FAILED\u001b[0m\nassertion failed",
    });

    expect(prompt).toContain("PR #418");
    expect(prompt).toContain("Workflow: CI");
    expect(prompt).toContain("Check: rust-tests (ubuntu-latest)");
    expect(prompt).toContain("Branch: feat/ci-log-viewer");
    expect(prompt).toContain("Failed step: Run cargo test --workspace");
    expect(prompt).toContain("test actions_test ... FAILED");
    expect(prompt).not.toContain("\u001b[");
    expect(prompt).not.toContain("\u202e");
    expect(messageProblem(prompt)).toBeNull();
  });

  it("caps oversized logs to AGENT_MESSAGE_MAX_BYTES while preserving the error tail", () => {
    const hugeLog = `${"ok line\n".repeat(3000)}panicked at actions_test.rs:142:9\nexit code 101`;
    const prompt = formatCiFailureForAgent({
      workflowName: "CI",
      jobName: "rust-tests",
      branch: "feat/ci-log-viewer",
      failedSteps: ["Run cargo test --workspace"],
      logTail: hugeLog,
    });

    const bytes = new TextEncoder().encode(prompt).byteLength;
    expect(bytes).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(prompt).toContain("[...earlier log lines omitted...]");
    expect(prompt).toContain("panicked at actions_test.rs:142:9");
    expect(prompt).toContain("exit code 101");
    expect(messageProblem(prompt)).toBeNull();
  });
});

describe("dispatchCiFailureToAgent", () => {
  it("dispatches to terminal or Mavi through the injected bridges", async () => {
    const sendToTerminal = vi.fn().mockResolvedValue(true);
    const sendToMavi = vi.fn();

    const termRes = await dispatchCiFailureToAgent(
      { workflowName: "CI", branch: "main", failedSteps: ["Test"], logTail: "boom" },
      { target: "terminal", checkout: "/repo" },
      { sendToTerminal, sendToMavi },
    );
    expect(termRes.sent).toBe(true);
    expect(sendToTerminal).toHaveBeenCalledWith(termRes.prompt, "/repo");

    const maviRes = await dispatchCiFailureToAgent(
      { workflowName: "CI", branch: "main", failedSteps: ["Test"], logTail: "boom" },
      { target: "mavi", checkout: "/repo" },
      { sendToTerminal, sendToMavi },
    );
    expect(maviRes.sent).toBe(true);
    expect(sendToMavi).toHaveBeenCalledWith(maviRes.prompt);
  });
});
