import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

import {
  dismissCiPlaybookProposal,
  listCiPlaybookProposals,
  listCiPlaybooks,
  saveCiPlaybooks,
} from "./ciPlaybooks";

describe("ciPlaybooks IPC client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("lists and saves playbooks via cmd_ci_playbooks_list and cmd_ci_playbooks_save", async () => {
    invokeMock.mockResolvedValueOnce([]);
    expect(await listCiPlaybooks()).toEqual([]);
    expect(invokeMock).toHaveBeenCalledWith("cmd_ci_playbooks_list");

    const playbooks = [
      {
        id: "pb-1",
        name: "Fix lint",
        enabled: true,
        workflow_pattern: "CI*",
        check_pattern: "lint",
        branch_prefix: "feat/",
        launcher: "claude",
        instruction_template: "Fix the failing check.",
        max_retries: 2,
        cooldown_secs: 300,
        labels: ["ci"],
      },
    ];
    invokeMock.mockResolvedValueOnce(playbooks);
    const saved = await saveCiPlaybooks(playbooks);
    expect(saved).toHaveLength(1);
    expect(invokeMock).toHaveBeenCalledWith("cmd_ci_playbooks_save", { playbooks });
  });

  it("lists and dismisses proposals via cmd_ci_playbook_proposals and cmd_ci_playbook_dismiss", async () => {
    invokeMock.mockResolvedValueOnce([]);
    expect(await listCiPlaybookProposals()).toEqual([]);
    expect(invokeMock).toHaveBeenCalledWith("cmd_ci_playbook_proposals");

    invokeMock.mockResolvedValueOnce(true);
    expect(await dismissCiPlaybookProposal("ci-task-1")).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith("cmd_ci_playbook_dismiss", {
      taskId: "ci-task-1",
    });
  });
});
