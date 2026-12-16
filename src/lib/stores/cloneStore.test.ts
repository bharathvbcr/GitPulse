import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import {
  createCloneStore,
  isCloneCancelledError,
  repoNameFromUrl,
  resolveCloneDestinationKey,
  type CloneProgressEvent,
} from "./cloneStore";

function flushMicrotasks(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("cloneStore helpers", () => {
  it("extracts repo names matching git_cli::repo_name_from_url", () => {
    expect(repoNameFromUrl("https://github.com/acme/gitpulse.git")).toBe("gitpulse");
    expect(repoNameFromUrl("https://github.com/acme/gitpulse/")).toBe("gitpulse");
    expect(repoNameFromUrl("git@github.com:acme/waylode.git")).toBe("waylode");
    expect(repoNameFromUrl("C:\\src\\my-repo\\")).toBe("my-repo");
    expect(repoNameFromUrl("")).toBe("repo");
  });

  it("normalizes parent vs explicit destination paths to the same key", () => {
    const parentKey = resolveCloneDestinationKey(
      "https://github.com/acme/gitpulse.git",
      "/workspace/repos/",
      false,
    );
    const explicitKey = resolveCloneDestinationKey(
      "https://github.com/acme/gitpulse.git",
      "/workspace/repos/gitpulse",
      false,
    );
    expect(parentKey).toBe("/workspace/repos/gitpulse");
    expect(explicitKey).toBe("/workspace/repos/gitpulse");

    const differentRepo = resolveCloneDestinationKey(
      "https://github.com/acme/other.git",
      "/workspace/repos",
      false,
    );
    expect(differentRepo).toBe("/workspace/repos/other");
    expect(differentRepo).not.toBe(parentKey);
  });

  it("detects cancellation error messages", () => {
    expect(isCloneCancelledError("Clone cancelled")).toBe(true);
    expect(isCloneCancelledError(new Error("Clone cancelled"))).toBe(true);
    expect(isCloneCancelledError("fatal: repository not found")).toBe(false);
  });
});

describe("createCloneStore", () => {
  it("tracks live progress, emits toast with Open action, and avoids auto-opening when a repo is open", async () => {
    const cloneDeferred = deferred<string>();
    let emitProgress: ((event: { payload: CloneProgressEvent }) => void) | null = null;
    const unlisten = vi.fn();
    const openRepo = vi.fn().mockResolvedValue(undefined);
    const toast = {
      success: vi.fn(),
      info: vi.fn(),
      error: vi.fn(),
    };

    const store = createCloneStore({
      cloneRepo: vi.fn(() => cloneDeferred.promise),
      cancelClone: vi.fn().mockResolvedValue(true),
      listenProgress: vi.fn(async (handler) => {
        emitProgress = handler;
        return unlisten;
      }),
      openRepo,
      hasOpenRepo: () => true,
      toast,
      makeId: () => "clone-1",
      now: () => 1000,
    });

    const result = store.startClone({
      url: "https://github.com/acme/gitpulse.git",
      targetDir: "/tmp/repos",
      options: { branch: null, depth: null, recurse_submodules: false },
    });
    expect(result.ok).toBe(true);
    expect(get(store).jobs).toHaveLength(1);
    expect(get(store).jobs[0]).toMatchObject({
      id: "clone-1",
      repoName: "gitpulse",
      status: "running",
      phase: "Starting clone…",
      percent: null,
    });

    // Wait for listener registration microtask
    await Promise.resolve();
    expect(emitProgress).not.toBeNull();
    emitProgress!({
      payload: { id: "clone-1", phase: "Receiving objects", percent: 42 },
    });
    expect(get(store).jobs[0]).toMatchObject({
      phase: "Receiving objects",
      percent: 42,
    });

    cloneDeferred.resolve("/tmp/repos/gitpulse");
    await flushMicrotasks();

    expect(get(store).jobs[0]).toMatchObject({
      status: "completed",
      phase: "Completed",
      percent: 100,
      clonedPath: "/tmp/repos/gitpulse",
    });
    // Another repository was open, so it must NOT auto-open.
    expect(openRepo).not.toHaveBeenCalled();
    expect(toast.success).toHaveBeenCalledTimes(1);
    const [message, action] = toast.success.mock.calls[0];
    expect(message).toContain("gitpulse");
    expect(action?.label).toBe("Open");
    await action.onClick();
    expect(openRepo).toHaveBeenCalledWith("/tmp/repos/gitpulse");
    expect(unlisten).toHaveBeenCalledTimes(1);
  });

  it("auto-opens the cloned repository when no repository is currently open", async () => {
    const cloneDeferred = deferred<string>();
    const openRepo = vi.fn().mockResolvedValue(undefined);
    const toast = { success: vi.fn(), info: vi.fn(), error: vi.fn() };

    const store = createCloneStore({
      cloneRepo: vi.fn(() => cloneDeferred.promise),
      cancelClone: vi.fn().mockResolvedValue(true),
      listenProgress: vi.fn(async () => () => {}),
      openRepo,
      hasOpenRepo: () => false,
      toast,
      makeId: () => "clone-auto",
    });

    store.startClone({
      url: "https://github.com/acme/fresh.git",
      targetDir: "/tmp/repos",
      options: { branch: "main", depth: 1, recurse_submodules: false },
    });

    cloneDeferred.resolve("/tmp/repos/fresh");
    await flushMicrotasks();

    expect(openRepo).toHaveBeenCalledWith("/tmp/repos/fresh");
    expect(toast.success).toHaveBeenCalledTimes(1);
  });

  it("prevents duplicate concurrent clones targeting the same resolved destination path", async () => {
    const cloneDeferred = deferred<string>();
    const cloneRepo = vi.fn(() => cloneDeferred.promise);
    const store = createCloneStore({
      cloneRepo,
      cancelClone: vi.fn().mockResolvedValue(true),
      listenProgress: vi.fn(async () => () => {}),
      openRepo: vi.fn().mockResolvedValue(undefined),
      hasOpenRepo: () => true,
      toast: { success: vi.fn(), info: vi.fn(), error: vi.fn() },
      caseInsensitive: false,
    });

    const first = store.startClone({
      url: "https://github.com/acme/gitpulse.git",
      targetDir: "/tmp/repos",
      options: { branch: null, depth: null, recurse_submodules: false },
    });
    expect(first.ok).toBe(true);

    // Same destination specified explicitly with repo leaf
    const duplicate = store.startClone({
      url: "https://github.com/other/gitpulse.git",
      targetDir: "/tmp/repos/gitpulse",
      options: { branch: null, depth: null, recurse_submodules: false },
    });
    expect(duplicate.ok).toBe(false);
    if (!duplicate.ok) {
      expect(duplicate.error).toMatch(/already running/i);
    }
    expect(get(store).jobs).toHaveLength(1);

    // Different repo in same parent dir is allowed
    const secondDeferred = deferred<string>();
    cloneRepo.mockImplementationOnce(() => secondDeferred.promise);
    const different = store.startClone({
      url: "https://github.com/acme/other-repo.git",
      targetDir: "/tmp/repos",
      options: { branch: null, depth: null, recurse_submodules: false },
    });
    expect(different.ok).toBe(true);
    expect(get(store).jobs).toHaveLength(2);
  });

  it("cancels an active clone, invokes cmd_cancel_clone, and transitions to cancelled", async () => {
    const cloneDeferred = deferred<string>();
    const cancelClone = vi.fn().mockResolvedValue(true);
    const toast = { success: vi.fn(), info: vi.fn(), error: vi.fn() };

    const store = createCloneStore({
      cloneRepo: vi.fn(() => cloneDeferred.promise),
      cancelClone,
      listenProgress: vi.fn(async () => () => {}),
      openRepo: vi.fn().mockResolvedValue(undefined),
      hasOpenRepo: () => true,
      toast,
      makeId: () => "clone-cancel-1",
    });

    store.startClone({
      url: "https://github.com/acme/stalled.git",
      targetDir: "/tmp/repos",
      options: { branch: null, depth: null, recurse_submodules: false },
    });

    await store.cancel("clone-cancel-1");
    expect(cancelClone).toHaveBeenCalledWith("clone-cancel-1");
    expect(get(store).jobs[0].status).toBe("cancelling");

    cloneDeferred.reject(new Error("Clone cancelled"));
    await flushMicrotasks();

    expect(get(store).jobs[0]).toMatchObject({
      status: "cancelled",
      phase: "Cancelled",
      error: null,
    });
    expect(toast.info).toHaveBeenCalledWith("Cancelled clone of stalled");
    expect(toast.error).not.toHaveBeenCalled();
  });

  it("records failed clones, allows dismissing finished jobs, and cancels all active jobs on cancelAll", async () => {
    const d1 = deferred<string>();
    const d2 = deferred<string>();
    const cloneRepo = vi
      .fn()
      .mockImplementationOnce(() => d1.promise)
      .mockImplementationOnce(() => d2.promise);
    const cancelClone = vi.fn().mockResolvedValue(true);
    const toast = { success: vi.fn(), info: vi.fn(), error: vi.fn() };
    let seq = 0;

    const store = createCloneStore({
      cloneRepo,
      cancelClone,
      listenProgress: vi.fn(async () => () => {}),
      openRepo: vi.fn().mockResolvedValue(undefined),
      hasOpenRepo: () => true,
      reportError: () => "Permission denied",
      toast,
      makeId: () => `clone-${++seq}`,
    });

    store.startClone({
      url: "https://github.com/acme/fail-me.git",
      targetDir: "/tmp/a",
      options: { branch: null, depth: null, recurse_submodules: false },
    });
    store.startClone({
      url: "https://github.com/acme/keep-running.git",
      targetDir: "/tmp/b",
      options: { branch: null, depth: null, recurse_submodules: false },
    });

    d1.reject(new Error("Permission denied"));
    await flushMicrotasks();

    expect(get(store).jobs[0]).toMatchObject({
      id: "clone-1",
      status: "failed",
      error: "Permission denied",
    });
    expect(toast.error).toHaveBeenCalledWith("Clone failed for fail-me: Permission denied");

    // Dismissing active job is a no-op; dismissing finished job removes it.
    store.dismiss("clone-2");
    expect(get(store).jobs).toHaveLength(2);
    store.dismiss("clone-1");
    expect(get(store).jobs).toHaveLength(1);

    await store.cancelAll();
    expect(cancelClone).toHaveBeenCalledWith("clone-2");
    expect(get(store).jobs[0].status).toBe("cancelling");
  });
});
