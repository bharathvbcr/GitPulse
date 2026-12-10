import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { get } from "svelte/store";
import { toastStore } from "../stores/toastStore";
import {
  executeGuardedCheckpointRestore,
  type Omissions,
  type TurnCheckpointRestore,
  type TurnCheckpointSummary,
} from "../diff/turnCheckpoints";
import TurnCheckpointsPanel from "./TurnCheckpointsPanel.svelte";

const source = readFileSync(new URL("./TurnCheckpointsPanel.svelte", import.meta.url), "utf8");
const diffViewerSource = readFileSync(new URL("./DiffViewer.svelte", import.meta.url), "utf8");

function sampleOmissions(overrides: Partial<Omissions> = {}): Omissions {
  return {
    untracked_found: 0,
    untracked_admitted: 0,
    env_files: 0,
    secret_flagged: 0,
    unreadable_or_special: 0,
    too_large: 0,
    nested_repos: 0,
    tool_state: 0,
    wholesale: null,
    wholesale_detail: null,
    cap_files: 200,
    cap_bytes: 5_000_000,
    found_bytes: 0,
    ...overrides,
  };
}

function sampleTurn(overrides: Partial<TurnCheckpointSummary> = {}): TurnCheckpointSummary {
  return {
    id: "turn-007",
    ref_name: "refs/gitpulse/turns/repo/turn-007",
    commit: "a3f91c2deadbeef",
    tree: "7d4e8b1cafebabe",
    parent: "000000111111",
    created_at: 1_700_000_000,
    label: "Refactor auth middleware",
    event: "turn_end",
    session_id: "sess-7",
    branch: "main",
    files: 2,
    additions: 42,
    deletions: 11,
    stats_complete: true,
    omissions: sampleOmissions(),
    ...overrides,
  };
}

function sampleRestore(overrides: Partial<TurnCheckpointRestore> = {}): TurnCheckpointRestore {
  return {
    checkpoint_ref: "refs/gitpulse/turns/repo/turn-007",
    commit: "a3f91c2deadbeef",
    tree: "7d4e8b1cafebabe",
    branch: "refs/heads/main",
    head_before: "1111111",
    head_after: "1111111",
    op_snapshot_ref: "refs/gitpulse/ops/4",
    op_snapshot_seq: 4,
    forced: false,
    ...overrides,
  };
}

describe("TurnCheckpointsPanel", () => {
  it("compiles cleanly with zero Svelte warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "TurnCheckpointsPanel.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("renders the no-repository placeholder when repoPath is null", () => {
    const { body } = render(TurnCheckpointsPanel, { props: { repoPath: null } });
    expect(body).toContain("Open a repository to inspect agent turn checkpoints.");
  });

  it("wires Restore checkpoint, disabled-while-restoring guard, Escape modal guard, and empty-state Enable action", () => {
    expect(source).toContain('data-testid="restore-turn-checkpoint-btn"');
    expect(source).toContain("disabled={restoring}");
    expect(source).toContain("if (isPromptOpen()) return;");
    expect(source).toContain('data-testid="enable-turn-checkpoints-btn"');
    expect(source).toContain("Enable turn checkpoints");
    expect(source).toContain("executeGuardedCheckpointRestore");
    expect(source).toContain("saveTurnCheckpointSettings({ enabled: true })");
    expect(diffViewerSource).toContain("onRestored:");
    expect(diffViewerSource).toContain("repoStore.refresh(path)");
  });

  it("emits a 12-second Undo toast backed by op_snapshot_ref on clean restore", async () => {
    toastStore.clear();
    const restore = vi.fn().mockResolvedValue(sampleRestore());
    const undo = vi.fn().mockResolvedValue({ policy: {}, output: { seq: 4 } });
    const onRestored = vi.fn();
    const onUndone = vi.fn();
    const confirm = vi.fn().mockResolvedValue(true);

    const result = await executeGuardedCheckpointRestore("/tmp/repo", sampleTurn({
      omissions: sampleOmissions({ env_files: 1 }),
    }), {
      confirm,
      restore,
      undo,
      onRestored,
      onUndone,
      notifySuccess: (msg, action) => toastStore.success(msg, action),
      notifyInfo: (msg) => toastStore.info(msg),
      notifyError: (msg) => toastStore.error(msg),
      describeFailure: (err) => String(err),
      shortCommit: (sha) => sha.slice(0, 7),
    });

    expect(result?.op_snapshot_ref).toBe("refs/gitpulse/ops/4");
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(confirm.mock.calls[0][0].message).toContain("Refactor auth middleware");
    expect(confirm.mock.calls[0][0].message).toContain("a3f91c2");
    expect(confirm.mock.calls[0][0].message).toContain("1 .env file excluded");
    expect(restore).toHaveBeenCalledWith("/tmp/repo", "refs/gitpulse/turns/repo/turn-007", {
      force: false,
    });
    expect(onRestored).toHaveBeenCalledTimes(1);

    const toasts = get(toastStore);
    expect(toasts).toHaveLength(1);
    expect(toasts[0].message).toBe("Restored checkpoint a3f91c2");
    expect(toasts[0].duration).toBe(12_000);
    expect(toasts[0].action?.label).toBe("Undo");

    await toasts[0].action?.onClick();
    expect(undo).toHaveBeenCalledWith("/tmp/repo", "refs/gitpulse/ops/4", 4);
    expect(onUndone).toHaveBeenCalledTimes(1);
    toastStore.clear();
  });

  it("refuses silent overwrite on dirty worktree and retries with force: true only after destructive confirmation", async () => {
    toastStore.clear();
    const restore = vi
      .fn()
      .mockRejectedValueOnce(
        new Error("working tree has uncommitted changes; pass force=true to overwrite them"),
      )
      .mockResolvedValueOnce(sampleRestore({ forced: true }));
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(true);
    const onRestored = vi.fn();

    const result = await executeGuardedCheckpointRestore("/tmp/repo", sampleTurn(), {
      confirm,
      restore,
      undo: vi.fn(),
      onRestored,
      notifySuccess: (msg, action) => toastStore.success(msg, action),
      notifyInfo: (msg) => toastStore.info(msg),
      notifyError: (msg) => toastStore.error(msg),
      describeFailure: (err) => String(err),
      shortCommit: (sha) => sha.slice(0, 7),
    });

    expect(result?.forced).toBe(true);
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(confirm.mock.calls[1][0].destructive).toBe(true);
    expect(restore.mock.calls).toEqual([
      ["/tmp/repo", "refs/gitpulse/turns/repo/turn-007", { force: false }],
      ["/tmp/repo", "refs/gitpulse/turns/repo/turn-007", { force: true }],
    ]);
    expect(onRestored).toHaveBeenCalledTimes(1);
    toastStore.clear();
  });

  it("stops without calling force: true when the user cancels the dirty-worktree confirmation", async () => {
    const restore = vi
      .fn()
      .mockRejectedValueOnce(
        new Error("working tree has uncommitted changes; pass force=true to overwrite them"),
      );
    const confirm = vi.fn().mockResolvedValueOnce(true).mockResolvedValueOnce(false);
    const onRestored = vi.fn();
    const notifySuccess = vi.fn();

    const result = await executeGuardedCheckpointRestore("/tmp/repo", sampleTurn(), {
      confirm,
      restore,
      undo: vi.fn(),
      onRestored,
      notifySuccess,
      notifyInfo: vi.fn(),
      notifyError: vi.fn(),
      describeFailure: (err) => String(err),
      shortCommit: (sha) => sha.slice(0, 7),
    });

    expect(result).toBeNull();
    expect(restore).toHaveBeenCalledTimes(1);
    expect(onRestored).not.toHaveBeenCalled();
    expect(notifySuccess).not.toHaveBeenCalled();
  });
});
