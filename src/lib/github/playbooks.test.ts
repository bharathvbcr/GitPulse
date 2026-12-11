import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock, listenMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  listenMock: vi.fn(),
}));

vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: listenMock,
}));

import {
  approveCiPlaybookLaunch,
  CI_PLAYBOOK_EVALUATION_EVENT,
  listenCiPlaybookEvaluations,
  previewCiPlaybook,
} from "./playbooks";
import type { CiFailureEvent, CiPlaybookEvaluationEvent, PlaybookEvaluation } from "./types";

describe("CI playbook IPC client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    listenMock.mockReset();
  });

  it("invokes cmd_ci_playbook_preview with the failure event", async () => {
    const event: CiFailureEvent = {
      repo_path: "/repo",
      run_id: 101,
      workflow_name: "CI",
      check_name: "cargo test",
      branch: "pr/42-fix",
      head_sha: "b".repeat(40),
      conclusion: "failure",
      outcome: "failed",
      run_url: "https://github.com/acme/app/actions/runs/101",
      raw_log: "test foo ... FAILED",
      observed_at_secs: 1000,
    };
    const expected: PlaybookEvaluation = {
      decision: "skip",
      kind: "no_matching_playbook",
    };
    invokeMock.mockResolvedValueOnce(expected);

    const result = await previewCiPlaybook(event);
    expect(invokeMock).toHaveBeenCalledWith("cmd_ci_playbook_preview", { event });
    expect(result).toEqual(expected);
  });

  it("invokes cmd_ci_playbook_approve_launch with camelCase taskId", async () => {
    const launchResult = {
      task_id: "ci-fix-rust-101-a1",
      playbook_id: "rust",
      branch: "agent/claude-1",
      launcher: "claude",
      session_id: "sess-1",
      attempt_number: 1,
    };
    invokeMock.mockResolvedValueOnce(launchResult);

    const result = await approveCiPlaybookLaunch("ci-fix-rust-101-a1");
    expect(invokeMock).toHaveBeenCalledWith("cmd_ci_playbook_approve_launch", {
      taskId: "ci-fix-rust-101-a1",
    });
    expect(result).toEqual(launchResult);
  });

  it("subscribes to ci-playbook-evaluation events and forwards payloads", async () => {
    const unlisten = vi.fn();
    let captured: ((e: { payload: CiPlaybookEvaluationEvent }) => void) | undefined;
    listenMock.mockImplementationOnce(async (_name, cb) => {
      captured = cb;
      return unlisten;
    });

    const received: CiPlaybookEvaluationEvent[] = [];
    const stop = await listenCiPlaybookEvaluations((payload) => received.push(payload));
    expect(listenMock).toHaveBeenCalledWith(CI_PLAYBOOK_EVALUATION_EVENT, expect.any(Function));

    const payload: CiPlaybookEvaluationEvent = {
      repo_path: "/repo",
      run_id: 202,
      branch: "waylode-lane/1",
      dry_run: true,
      auto_launched: false,
      evaluation: {
        decision: "skip",
        kind: "cooldown_active",
        retry_after_secs: 120,
      },
    };
    captured?.({ payload });
    expect(received).toEqual([payload]);
    stop();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });
});
