import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
}));

vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

import {
  MAX_CONTEXT_EXPAND_LINES,
  createRemotePrDiffProvider,
  createTurnCheckpointDiffProvider,
  readDiffContextLines,
} from "./sourceProvider";
import type { PullRequestDetail, PullRequestDiff } from "../github/types";
import type { TurnCheckpointDiff } from "./turnCheckpoints";

describe("DiffSourceProvider", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("caps readDiffContextLines to MAX_CONTEXT_EXPAND_LINES (500) per IPC call", async () => {
    invokeMock.mockResolvedValueOnce({
      filePath: "src/app.ts",
      startLine: 10,
      endLine: 509,
      totalLines: 2000,
      lines: [{ lineNumber: 10, text: "const x = 1;" }],
      truncated: true,
    });

    await readDiffContextLines({
      repoPath: "/repo",
      filePath: "src/app.ts",
      commitId: "deadbeef",
      isStaged: false,
      allowRemoteFallback: true,
      startLine: 10,
      endLine: 5000,
      maxLines: 9999,
    });

    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("cmd_diff_read_context_lines", {
      repoPath: "/repo",
      filePath: "src/app.ts",
      commitId: "deadbeef",
      isStaged: false,
      allowRemoteFallback: true,
      startLine: 10,
      endLine: 10 + MAX_CONTEXT_EXPAND_LINES - 1,
      maxLines: MAX_CONTEXT_EXPAND_LINES,
    });
  });

  it("clamps invalid startLine and endLine bounds safely", async () => {
    invokeMock.mockResolvedValueOnce({
      filePath: "src/app.ts",
      startLine: 1,
      endLine: 1,
      totalLines: 5,
      lines: [],
      truncated: false,
    });

    await readDiffContextLines({
      repoPath: "/repo",
      filePath: "src/app.ts",
      startLine: -5,
      endLine: 0,
      maxLines: 0,
    });

    expect(invokeMock).toHaveBeenCalledWith("cmd_diff_read_context_lines", {
      repoPath: "/repo",
      filePath: "src/app.ts",
      commitId: null,
      isStaged: false,
      allowRemoteFallback: false,
      startLine: 1,
      endLine: 1,
      maxLines: 1,
    });
  });

  it("creates a remote PR provider with read-only, remote fallback, and comment callbacks", async () => {
    const detail = {
      number: 42,
      title: "Unify PR diffs",
      body: "",
      body_truncated: false,
      author: "dev",
      state: "OPEN",
      is_draft: false,
      head_ref: "feat/diff",
      base_ref: "main",
      head_oid: "abc1234567890",
      additions: 12,
      deletions: 4,
      changed_files: 2,
      ci_status: "SUCCESS",
      mergeable: "MERGEABLE",
      merge_state: "CLEAN",
      review_decision: "APPROVED",
      url: "https://github.com/org/repo/pull/42",
    } as PullRequestDetail;

    const diff: PullRequestDiff = {
      number: 42,
      patch: "diff --git a/src/a.ts b/src/a.ts\n",
      truncated: true,
      total_bytes: 2048,
    };

    const onAddComment = vi.fn();
    const onRemoveComment = vi.fn();
    const provider = createRemotePrDiffProvider({
      repoPath: "/repo",
      number: 42,
      detail,
      diff,
      comments: [],
      onAddComment,
      onRemoveComment,
    });

    expect(provider.isReadOnly).toBe(true);
    expect(provider.isStaged).toBe(false);
    expect(provider.isRemote).toBe(true);
    expect(provider.headOid).toBe("abc1234567890");
    expect(provider.baseOid).toBe("main");
    expect(provider.truncated).toBe(true);
    expect(provider.truncationReason).toContain("2 KB");
    expect(provider.onAddComment).toBe(onAddComment);
    expect(provider.onRemoveComment).toBe(onRemoveComment);

    invokeMock.mockResolvedValueOnce({
      filePath: "src/a.ts",
      startLine: 1,
      endLine: 20,
      totalLines: 100,
      lines: [],
      truncated: false,
    });

    await provider.readContextLines({ filePath: "src/a.ts", startLine: 1, endLine: 20 });
    expect(invokeMock).toHaveBeenCalledWith("cmd_diff_read_context_lines", {
      repoPath: "/repo",
      filePath: "src/a.ts",
      commitId: "abc1234567890",
      isStaged: false,
      allowRemoteFallback: true,
      startLine: 1,
      endLine: 20,
      maxLines: MAX_CONTEXT_EXPAND_LINES,
    });
  });

  it("creates a local turn checkpoint provider without remote fallback", async () => {
    const diffData: TurnCheckpointDiff = {
      id: "turn-7",
      against: "turn-6",
      commit: "11112222",
      base_commit: "00001111",
      patch: "diff --git a/src/b.ts b/src/b.ts\n",
      truncated: false,
      redacted: true,
    };

    const provider = createTurnCheckpointDiffProvider({
      repoPath: "/repo",
      diffData,
      title: "Refactor parser",
    });

    expect(provider.title).toBe("Refactor parser");
    expect(provider.isReadOnly).toBe(true);
    expect(provider.isRemote).toBe(false);
    expect(provider.redacted).toBe(true);
    expect(provider.headOid).toBe("11112222");
    expect(provider.baseOid).toBe("00001111");

    invokeMock.mockResolvedValueOnce({
      filePath: "src/b.ts",
      startLine: 5,
      endLine: 25,
      totalLines: 80,
      lines: [],
      truncated: false,
    });

    await provider.readContextLines({ filePath: "src/b.ts", startLine: 5, endLine: 25, maxLines: 20 });
    expect(invokeMock).toHaveBeenCalledWith("cmd_diff_read_context_lines", {
      repoPath: "/repo",
      filePath: "src/b.ts",
      commitId: "11112222",
      isStaged: false,
      allowRemoteFallback: false,
      startLine: 5,
      endLine: 24,
      maxLines: 20,
    });
  });
});
