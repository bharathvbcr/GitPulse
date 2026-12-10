import { readFileSync } from "node:fs";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import { configureSharedReads, invalidateSharedReads, withDeferralRetry } from "./invoke";
import { SHARED_READ_COMMANDS } from "./sharedReads";
import { readCommandsSource } from "../../../scripts/commands-source";

/** A backend that answers each call when the test says so. */
function backend() {
  const pending: Array<{ cmd: string; args: unknown; answer: (value: unknown) => void; fail: (error: unknown) => void }> = [];
  const raw = vi.fn(
    (cmd: string, args?: unknown) =>
      new Promise<unknown>((answer, fail) => {
        pending.push({ cmd, args, answer, fail });
      }),
  );
  const invoke = withDeferralRetry(raw as never, { random: () => 0, whenShown: () => Promise.resolve() });
  return { raw, pending, invoke };
}

// The window's entry registers the list in production (src/main.ts); these
// tests register it themselves and put the empty default back afterwards.
beforeAll(() => configureSharedReads(SHARED_READ_COMMANDS));
afterAll(() => configureSharedReads(new Set()));

describe("a window that registers no list joins nothing", () => {
  it("sends every identical read to the backend, and invoke.ts does not import the list", () => {
    configureSharedReads(new Set());
    try {
      const b = backend();
      void b.invoke("cmd_get_status", { repoPath: "/r" });
      void b.invoke("cmd_get_status", { repoPath: "/r" });
      expect(b.raw).toHaveBeenCalledTimes(2);
    } finally {
      configureSharedReads(SHARED_READ_COMMANDS);
    }
    // The structure that keeps the status popover's ACL grant exact: the
    // literals live in sharedReads.ts, which only the main window's entry imports.
    const source = readFileSync(new URL("./invoke.ts", import.meta.url), "utf8");
    expect(source).not.toMatch(/from "\.\/sharedReads"/);
    expect(source).not.toMatch(/"cmd_[a-z_]+"/);
  });
});

describe("identical concurrent reads reach the backend once", () => {
  it("answers two identical in-flight reads with one call", async () => {
    const b = backend();
    const first = b.invoke<string>("cmd_get_status", { repoPath: "/r" });
    const second = b.invoke<string>("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(1);
    b.pending[0].answer("clean");
    await expect(Promise.all([first, second])).resolves.toEqual(["clean", "clean"]);
  });

  it("treats the same arguments in another key order as the same call", async () => {
    const b = backend();
    void b.invoke("cmd_get_commit_graph", { repoPath: "/r", maxCommits: 10 });
    void b.invoke("cmd_get_commit_graph", { maxCommits: 10, repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(1);
  });

  it("keeps different arguments, and different commands, apart", () => {
    const b = backend();
    void b.invoke("cmd_get_status", { repoPath: "/a" });
    void b.invoke("cmd_get_status", { repoPath: "/b" });
    void b.invoke("cmd_list_branches", { repoPath: "/a" });
    expect(b.raw).toHaveBeenCalledTimes(3);
  });

  it("starts a fresh call once the shared one has settled", async () => {
    const b = backend();
    const first = b.invoke("cmd_get_status", { repoPath: "/r" });
    b.pending[0].answer(1);
    await first;
    const second = b.invoke("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(2);
    b.pending[1].answer(2);
    await expect(second).resolves.toBe(2);
  });

  it("gives every joined caller the failure, and the next call starts afresh", async () => {
    const b = backend();
    const first = b.invoke("cmd_get_status", { repoPath: "/r" }).catch((e: unknown) => e);
    const second = b.invoke("cmd_get_status", { repoPath: "/r" }).catch((e: unknown) => e);
    b.pending[0].fail("not a git repository");
    await expect(Promise.all([first, second])).resolves.toEqual(["not a git repository", "not a git repository"]);
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(2);
  });

  it("one caller aborting leaves the shared call running for the other", async () => {
    const b = backend();
    const controller = new AbortController();
    const aborting = b.invoke("cmd_get_status", { repoPath: "/r" }, { signal: controller.signal }).catch((e: unknown) => e);
    const staying = b.invoke<string>("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(1);
    controller.abort(new Error("gave up"));
    await expect(aborting).resolves.toMatchObject({ message: "gave up" });
    b.pending[0].answer("clean");
    await expect(staying).resolves.toBe("clean");
    expect(b.raw).toHaveBeenCalledTimes(1);
  });

  it("one caller's deadline leaves the shared call running for the other", async () => {
    vi.useFakeTimers();
    try {
      const b = backend();
      const impatient = b.invoke("cmd_get_status", { repoPath: "/r" }, { deadlineMs: 1_000 }).catch((e: unknown) => e);
      const patient = b.invoke<string>("cmd_get_status", { repoPath: "/r" });
      await vi.advanceTimersByTimeAsync(1_001);
      await expect(impatient).resolves.toMatchObject({ name: "DeadlineError" });
      b.pending[0].answer("clean");
      await expect(patient).resolves.toBe("clean");
      expect(b.raw).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("a read is joined only within one generation", () => {
  it("a write between two identical reads sends the second to the backend", async () => {
    const b = backend();
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    const write = b.invoke("cmd_commit", { repoPath: "/r", message: "m" });
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    expect(b.raw.mock.calls.map((c) => c[0])).toEqual(["cmd_get_status", "cmd_commit", "cmd_get_status"]);
    b.pending[1].answer("done");
    await write;
  });

  it("a write that has settled by the time of the second read still separates them", async () => {
    const b = backend();
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    const write = b.invoke("cmd_stage_file", { repoPath: "/r", path: "a" });
    b.pending[1].answer(null);
    await write;
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(3);
  });

  it("an unknown command counts as a write", () => {
    const b = backend();
    void b.invoke("cmd_something_new", { repoPath: "/r" });
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    void b.invoke("cmd_something_new", { repoPath: "/r" });
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(4);
  });

  it("invalidateSharedReads() between two identical reads sends the second to the backend", async () => {
    const b = backend();
    const first = b.invoke<string>("cmd_get_status", { repoPath: "/r" });
    invalidateSharedReads();
    const second = b.invoke<string>("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(2);
    b.pending[0].answer("before the change");
    b.pending[1].answer("after the change");
    await expect(first).resolves.toBe("before the change");
    await expect(second).resolves.toBe("after the change");
  });

  it("with the second call joined to the newer read, a third caller joins that one", () => {
    const b = backend();
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    invalidateSharedReads();
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(2);
  });

  it("with no invalidation and only reads in between, still joined", () => {
    const b = backend();
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    void b.invoke("cmd_list_branches", { repoPath: "/r" });
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(2);
  });

  it("the older read finishing does not remove the newer one from the join table", async () => {
    const b = backend();
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    invalidateSharedReads();
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    b.pending[0].answer(1);
    await Promise.resolve();
    await Promise.resolve();
    void b.invoke("cmd_get_status", { repoPath: "/r" });
    expect(b.raw).toHaveBeenCalledTimes(2);
  });

  it("invalidateSharedReads(repoPath) invalidates only that repository while other repositories keep coalescing", async () => {
    const b = backend();
    const a1 = b.invoke<string>("cmd_get_status", { repoPath: "/repo/a" });
    const b1 = b.invoke<string>("cmd_get_status", { repoPath: "/repo/b" });
    expect(b.raw).toHaveBeenCalledTimes(2);

    invalidateSharedReads("/repo/a");

    // Repo A cannot join the pre-event read; Repo B still joins its in-flight read.
    const a2 = b.invoke<string>("cmd_get_status", { repoPath: "/repo/a" });
    const b2 = b.invoke<string>("cmd_get_status", { repoPath: "/repo/b" });
    expect(b.raw).toHaveBeenCalledTimes(3);

    b.pending[0].answer("a-before");
    b.pending[1].answer("b-shared");
    b.pending[2].answer("a-after");
    await expect(Promise.all([a1, a2, b1, b2])).resolves.toEqual([
      "a-before",
      "a-after",
      "b-shared",
      "b-shared",
    ]);
  });

  it("a non-shared command carrying repoPath invalidates only that repository on send and settlement", async () => {
    const b = backend();
    void b.invoke("cmd_get_status", { repoPath: "/repo/a" });
    void b.invoke("cmd_get_status", { repoPath: "/repo/b" });
    expect(b.raw).toHaveBeenCalledTimes(2);

    const write = b.invoke("cmd_commit", { repoPath: "/repo/a", message: "m" });
    // After send: Repo A starts a new read; Repo B still joins.
    void b.invoke("cmd_get_status", { repoPath: "/repo/a" });
    void b.invoke("cmd_get_status", { repoPath: "/repo/b" });
    expect(b.raw).toHaveBeenCalledTimes(4);

    // After settlement: Repo A's mid-write read is invalidated; Repo B still joins.
    b.pending[2].answer("done");
    await write;
    void b.invoke("cmd_get_status", { repoPath: "/repo/a" });
    void b.invoke("cmd_get_status", { repoPath: "/repo/b" });
    expect(b.raw).toHaveBeenCalledTimes(5);
  });

  it("a non-shared command without repoPath invalidates all repositories globally", async () => {
    const b = backend();
    void b.invoke("cmd_get_status", { repoPath: "/repo/a" });
    void b.invoke("cmd_get_status", { repoPath: "/repo/b" });
    expect(b.raw).toHaveBeenCalledTimes(2);

    const globalCmd = b.invoke("cmd_global_action", { flag: true });
    void b.invoke("cmd_get_status", { repoPath: "/repo/a" });
    void b.invoke("cmd_get_status", { repoPath: "/repo/b" });
    expect(b.raw).toHaveBeenCalledTimes(5);

    b.pending[2].answer("ok");
    await globalCmd;
  });

  it("normalizes repository paths across trailing slashes, dot segments, and platform case-sensitivity", () => {
    const b = backend();
    void b.invoke("cmd_get_status", { repoPath: "/repo/sub/../a/" });
    void b.invoke("cmd_get_status", { repoPath: "/repo/b" });
    expect(b.raw).toHaveBeenCalledTimes(2);

    invalidateSharedReads("/repo/a");
    void b.invoke("cmd_get_status", { repoPath: "/repo/sub/../a/" });
    void b.invoke("cmd_get_status", { repoPath: "/repo/b" });
    expect(b.raw).toHaveBeenCalledTimes(3);

    // Simulate a case-insensitive host (macOS/Windows) so mixed-case spellings match.
    const originalNavigator = globalThis.navigator;
    vi.stubGlobal("navigator", { platform: "MacIntel", userAgent: "Mac OS X" });
    try {
      const b2 = backend();
      void b2.invoke("cmd_get_status", { repoPath: "/Users/Dev/RepoA" });
      void b2.invoke("cmd_get_status", { repoPath: "/Users/Dev/RepoB" });
      expect(b2.raw).toHaveBeenCalledTimes(2);

      invalidateSharedReads("/users/dev/repoa/");
      void b2.invoke("cmd_get_status", { repoPath: "/Users/Dev/RepoA" });
      void b2.invoke("cmd_get_status", { repoPath: "/Users/Dev/RepoB" });
      expect(b2.raw).toHaveBeenCalledTimes(3);
    } finally {
      vi.stubGlobal("navigator", originalNavigator);
    }
  });
});

describe("the shared-read allowlist", () => {
  it("never joins a command that is not named in it", () => {
    const b = backend();
    for (const cmd of ["cmd_commit", "cmd_stage_file", "cmd_push", "cmd_stash_apply", "cmd_delete_branch", "cmd_write_file_content"]) {
      expect(SHARED_READ_COMMANDS.has(cmd), cmd).toBe(false);
      void b.invoke(cmd, { repoPath: "/r" });
      void b.invoke(cmd, { repoPath: "/r" });
    }
    // Two identical writes are two writes.
    expect(b.raw).toHaveBeenCalledTimes(12);
  });

  it("names only commands the backend registers, and only read-shaped ones", () => {
    const source = readCommandsSource();
    for (const cmd of SHARED_READ_COMMANDS) {
      expect(source, `${cmd} is not a command any more`).toMatch(new RegExp(`fn ${cmd}\\b`));
      expect(cmd, `${cmd} does not read as a read`).toMatch(
        /^cmd_(get_|list_|stash_list$|repo_operation$|last_fetch_at$|branch_stats$)/,
      );
    }
  });

  it("does not join calls whose arguments are not plain data", () => {
    const b = backend();
    const cyclic: Record<string, unknown> = { repoPath: "/r" };
    cyclic.self = cyclic;
    void b.invoke("cmd_get_status", cyclic as never);
    void b.invoke("cmd_get_status", cyclic as never);
    expect(b.raw).toHaveBeenCalledTimes(2);
  });
});
