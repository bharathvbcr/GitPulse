// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The collaboration commands the inbox view sends. */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { answerInboxAsk, handoffWork, respondToThread, transferPeerClaims } from "./collaboration";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

beforeEach(() => { vi.mocked(invoke).mockReset().mockResolvedValue({ ok: true }); });

const sent = () => vi.mocked(invoke).mock.calls.map((call) => call.slice(0, 2));

describe("inbox answers, handoffs and claim transfers", () => {
  it("answers as the developer unless an agent is named", async () => {
    await answerInboxAsk({ repoPath: "/repo", threadKey: "t:1", body: "yes", fromAgent: "   " });
    await answerInboxAsk({ repoPath: "/repo", threadKey: "t:1", body: "no", fromAgent: " reviewer " });
    expect(sent()).toEqual([
      ["cmd_inbox_answer", { repoPath: "/repo", fromAgent: "developer", threadKey: "t:1", body: "yes" }],
      ["cmd_inbox_answer", { repoPath: "/repo", fromAgent: "reviewer", threadKey: "t:1", body: "no" }],
    ]);
  });

  it("answers a structured ask only from its form, and sends free text as a reply", async () => {
    const thread = { thread_key: "t:1", from_agent: "claude:w", ask_type: "answer", status: "open" };
    const respond = (over: Partial<typeof thread>, answersAsk: boolean) =>
      respondToThread({ repoPath: "/repo", thread: { ...thread, ...over }, body: "yes", answersAsk });
    await respond({}, true);
    await respond({}, false);
    await respond({ status: "answered" }, true);
    expect(sent().map(([command]) => command)).toEqual([
      "cmd_inbox_answer", "cmd_worktree_send_message", "cmd_worktree_send_message",
    ]);
    expect(sent()[1][1]).toEqual({
      repoPath: "/repo", fromAgent: "developer", toAgent: "claude:w", threadKey: "t:1", kind: "reply", body: "yes",
    });
  });

  it("sends every unset handoff field as null, never dropping the key", async () => {
    await handoffWork({ repoPath: "/repo", action: "accept", handoffId: "h1", transferClaims: false });
    const [command, args] = sent()[0] as [string, Record<string, unknown>];
    expect(command).toBe("cmd_agent_handoff");
    expect(args).toMatchObject({ repoPath: "/repo", action: "accept", handoffId: "h1", transferClaims: false });
    for (const key of ["actorPeer", "toPeer", "title", "summary", "files", "symbols", "worktreePath", "branch", "baseCommit", "headCommit", "acceptanceCriteria", "verificationCommands", "taskId", "resultSummary", "status"]) {
      expect(args).toHaveProperty(key, null);
    }
  });

  it("moves claims between two peers and surfaces a refusal", async () => {
    await transferPeerClaims({ repoPath: "/repo", fromPeer: "a", toPeer: "b", files: ["x.ts"] });
    expect(sent()[0]).toEqual(["cmd_claim_transfer", { repoPath: "/repo", fromPeer: "a", toPeer: "b", files: ["x.ts"], symbols: null, worktreePath: null }]);
    vi.mocked(invoke).mockRejectedValueOnce("not your claim");
    await expect(transferPeerClaims({ repoPath: "/repo", fromPeer: "a", toPeer: "b" })).rejects.toThrow("not your claim");
  });
});
