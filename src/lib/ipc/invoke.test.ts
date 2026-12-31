// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { globSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { DEFERRED_UNDER_LOAD_MARKER, MAX_DEFERRED_RETRIES } from "../async/deferral";
import { COMMAND_DEADLINES_MS, withDeferralRetry } from "./invoke";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");

const DEFERRAL_MESSAGE = `git status${DEFERRED_UNDER_LOAD_MARKER}2.013s: the git spawn rate limit admitted nothing sooner`;
/** What the backend rejects with: `IpcError` in src-tauri/src/ipc_error.rs. */
const DEFERRAL = { kind: "deferred_under_load", message: DEFERRAL_MESSAGE };

function harness(
  answers: Array<unknown | Error | string>,
  extra: { random?: () => number; whenShown?: () => Promise<void> } = {},
) {
  const calls: Array<[string, unknown]> = [];
  const delays: number[] = [];
  let release: (() => void)[] = [];
  const raw = vi.fn(async (cmd: string, args?: unknown) => {
    calls.push([cmd, args]);
    const next = answers.length > 1 ? answers.shift() : answers[0];
    // Tauri rejects with the Rust error payload itself, not an Error.
    if (next === DEFERRAL) throw next;
    if (next instanceof Error) throw next;
    return next;
  });
  const sleep = (ms: number) => {
    delays.push(ms);
    return new Promise<void>((resolve) => release.push(resolve));
  };
  // No jitter unless a test asks for it, so the schedule assertions below
  // pin the backoff itself.
  const invoke = withDeferralRetry(raw as never, {
    sleep,
    random: extra.random ?? (() => 0),
    whenShown: extra.whenShown ?? (() => Promise.resolve()),
  });
  const settle = async () => {
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
  };
  /** Let pending awaits settle, then wake every sleeper once. */
  const tick = async () => {
    await settle();
    const wake = release;
    release = [];
    wake.forEach((resolve) => resolve());
    await settle();
  };
  return { invoke, raw, calls, delays, tick, settle, sleeping: () => release.length };
}

describe("withDeferralRetry reads the kind, never the message", () => {
  const instant = { sleep: () => Promise.resolve(), random: () => 0, whenShown: () => Promise.resolve() };

  /** A command that rejects with `payload` once, then answers. */
  function rejectsOnce(payload: unknown) {
    let answers = 0;
    const raw = vi.fn(async (): Promise<string> => {
      if ((answers += 1) === 1) throw payload;
      return "answer";
    });
    return { raw, invoke: withDeferralRetry(raw as never, instant) };
  }

  it("retries a `deferred_under_load` error", async () => {
    const { raw, invoke } = rejectsOnce(DEFERRAL);
    await expect(invoke("cmd_list_branches", { repoPath: "/r" })).resolves.toBe("answer");
    expect(raw).toHaveBeenCalledTimes(2);
  });

  it.each([
    ["a string that says it is a deferral", DEFERRAL_MESSAGE],
    ["an `unclassified` error whose message says it is a deferral", { kind: "unclassified", message: DEFERRAL_MESSAGE }],
    ["a `{code, message}` payload whose message says it is a deferral", { code: "refused", message: DEFERRAL_MESSAGE }],
    ["an Error whose message says it is a deferral", new Error(DEFERRAL_MESSAGE)],
    ["a kind this build does not know", { kind: "deferred_for_a_while", message: DEFERRAL_MESSAGE }],
    ["another kind", { kind: "stale_stash", message: DEFERRAL_MESSAGE }],
  ])("throws %s as it came, once", async (_name, payload) => {
    const { raw, invoke } = rejectsOnce(payload);
    await expect(invoke("cmd_list_branches", { repoPath: "/r" })).rejects.toBe(payload);
    expect(raw).toHaveBeenCalledTimes(1);
  });

  it("throws a typed command's own error payload as it came", async () => {
    const typed = { code: "conflict", message: "Merging a into main conflicted", paths: ["f.txt"] };
    const { raw, invoke } = rejectsOnce(typed);
    await expect(invoke("cmd_worktree_merge_teardown", { repoPath: "/r" })).rejects.toBe(typed);
    expect(raw).toHaveBeenCalledTimes(1);
  });
});

describe("withDeferralRetry", () => {
  it("asks again after the backoff, never straight back into the limit", async () => {
    const h = harness([DEFERRAL, "answer"]);
    const result = h.invoke<string>("cmd_list_branches", { repoPath: "/r" });
    await h.tick();
    await expect(result).resolves.toBe("answer");
    expect(h.raw).toHaveBeenCalledTimes(2);
    expect(h.delays).toEqual([3_000]);
  });

  it("does not retry a failure that is not a deferral", async () => {
    const h = harness([new Error("fatal: not a git repository")]);
    await expect(h.invoke("cmd_get_status", { repoPath: "/r" })).rejects.toThrow("not a git repository");
    expect(h.raw).toHaveBeenCalledTimes(1);
    expect(h.delays).toEqual([]);
  });

  it("gives the deferral back once the whole backoff is spent", async () => {
    const h = harness([DEFERRAL]);
    const result = h.invoke("cmd_get_status", { repoPath: "/r" });
    const settled = result.then(
      () => "resolved",
      (error: unknown) => error,
    );
    for (let i = 0; i <= MAX_DEFERRED_RETRIES; i += 1) await h.tick();
    expect(await settled).toBe(DEFERRAL);
    expect(h.raw).toHaveBeenCalledTimes(1 + MAX_DEFERRED_RETRIES);
    expect(h.delays).toEqual([3_000, 6_000, 12_000, 24_000, 30_000]);
  });

  // The backend types a read that was declined once and then failed on
  // something permanent as a deferral too (src-tauri/src/ipc_error.rs). The
  // retry is what bounds that: it asks at most MAX_DEFERRED_RETRIES more times
  // and then shows the error as it came, permanent message and all.
  it("gives a permanent failure typed as a deferral back after the bounded retries, message intact", async () => {
    const permanent = { kind: "deferred_under_load", message: "fatal: bad object HEAD" };
    const raw = vi.fn(async () => { throw permanent; });
    const delays: number[] = [];
    const invoke = withDeferralRetry(raw as never, {
      sleep: (ms) => { delays.push(ms); return Promise.resolve(); },
      random: () => 0,
      whenShown: () => Promise.resolve(),
    });
    await expect(invoke("cmd_get_status", { repoPath: "/r" })).rejects.toBe(permanent);
    expect(raw).toHaveBeenCalledTimes(1 + MAX_DEFERRED_RETRIES);
    expect(delays).toEqual([3_000, 6_000, 12_000, 24_000, 30_000]);
  });

  it("joins an identical call to the retry already waiting", async () => {
    const h = harness([DEFERRAL, "answer"]);
    const first = h.invoke("cmd_stash_list", { repoPath: "/r" });
    await h.settle();
    expect(h.sleeping(), "first was declined and is waiting to retry").toBe(1);
    const second = h.invoke("cmd_stash_list", { repoPath: "/r" });
    const third = h.invoke("cmd_stash_list", { repoPath: "/r" });
    await h.tick();
    await expect(Promise.all([first, second, third])).resolves.toEqual(["answer", "answer", "answer"]);
    // One declined call plus one retry, however many callers asked meanwhile.
    expect(h.raw).toHaveBeenCalledTimes(2);
  });

  it("keeps calls with different arguments apart", async () => {
    const h = harness([DEFERRAL, DEFERRAL, "a", "b"]);
    const a = h.invoke("cmd_get_status", { repoPath: "/a" });
    const b = h.invoke("cmd_get_status", { repoPath: "/b" });
    await h.tick();
    await h.tick();
    await Promise.all([a, b]);
    expect(h.calls.filter(([, args]) => (args as { repoPath: string }).repoPath === "/a")).toHaveLength(2);
    expect(h.calls.filter(([, args]) => (args as { repoPath: string }).repoPath === "/b")).toHaveLength(2);
  });

  it("does not retry a call whose arguments are not plain data", async () => {
    class Channel {
      id = 7;
    }
    for (const args of [new Uint8Array([1, 2]), { onEvent: new Channel() }]) {
      const h = harness([DEFERRAL]);
      await expect(h.invoke("cmd_stream", args as never)).rejects.toBe(DEFERRAL);
      expect(h.raw).toHaveBeenCalledTimes(1);
    }
  });

  // Regression: every call one storm declined retried on the same schedule,
  // so they all met the same empty budget again, together, at 3 s, 6 s, ...
  it("spreads the retries of calls declined together, never earlier than the backoff", async () => {
    const draws = [0, 0.25, 0.5, 0.75, 0.999];
    const h = harness([DEFERRAL, DEFERRAL, DEFERRAL, DEFERRAL, DEFERRAL, "ok"], {
      random: () => draws.shift() ?? 0,
    });
    const calls = ["/a", "/b", "/c", "/d", "/e"].map((repoPath) =>
      h.invoke("cmd_get_status", { repoPath }),
    );
    await h.settle();
    expect(h.delays).toHaveLength(5);
    expect(new Set(h.delays).size, "five distinct arrival times").toBe(5);
    for (const delay of h.delays) {
      expect(delay).toBeGreaterThanOrEqual(3_000);
      expect(delay).toBeLessThanOrEqual(4_500);
    }
    await h.tick();
    await Promise.all(calls);
  });

  it("holds a retry while the window is hidden and runs it once shown", async () => {
    let show!: () => void;
    const shown = new Promise<void>((resolve) => {
      show = resolve;
    });
    const h = harness([DEFERRAL, "answer"], { whenShown: () => shown });
    const result = h.invoke<string>("cmd_get_status", { repoPath: "/r" });
    await h.tick();
    expect(h.raw, "the backoff elapsed, but nobody can see the answer").toHaveBeenCalledTimes(1);
    show();
    await h.settle();
    await expect(result).resolves.toBe("answer");
    expect(h.raw).toHaveBeenCalledTimes(2);
  });

  // A save or terminal write used to serialize its whole payload into a key
  // on every call, though the key only matters while a retry is waiting.
  it("does not serialize the arguments of a call nobody could join", async () => {
    const h = harness(["ok"]);
    let reads = 0;
    const args = {
      repoPath: "/r",
      get content() {
        reads += 1;
        return "x".repeat(1_000);
      },
    };
    await expect(h.invoke("cmd_write_file_content", args)).resolves.toBe("ok");
    expect(reads, "no retry was pending, so no key was computed").toBe(0);
  });

  it("computes the key when a call is deferred, so a later identical call still joins it", async () => {
    const h = harness([DEFERRAL, "answer"]);
    let reads = 0;
    const args = () => ({
      get repoPath() {
        reads += 1;
        return "/r";
      },
    });
    const first = h.invoke("cmd_stash_apply", args());
    await h.settle();
    expect(h.sleeping(), "first was declined and is waiting to retry").toBe(1);
    expect(reads, "keyed once, at the deferral").toBe(1);
    const second = h.invoke("cmd_stash_apply", args());
    await h.tick();
    await expect(Promise.all([first, second])).resolves.toEqual(["answer", "answer"]);
    expect(h.raw, "the identical call joined the waiting retry").toHaveBeenCalledTimes(2);
  });

  it("joins two identical calls that are both deferred before either is keyed", async () => {
    const h = harness([DEFERRAL, DEFERRAL, "answer"]);
    const first = h.invoke("cmd_stash_apply", { repoPath: "/r" });
    const second = h.invoke("cmd_stash_apply", { repoPath: "/r" });
    await h.settle();
    expect(h.sleeping(), "one retry chain for both").toBe(1);
    await h.tick();
    await expect(Promise.all([first, second])).resolves.toEqual(["answer", "answer"]);
    expect(h.raw).toHaveBeenCalledTimes(3);
  });

  it("gives back the deferral, not a serializer error, for arguments that cannot be keyed", async () => {
    const h = harness([DEFERRAL]);
    const cyclic: Record<string, unknown> = { repoPath: "/r" };
    cyclic.self = cyclic;
    await expect(h.invoke("cmd_stream", cyclic as never)).rejects.toBe(DEFERRAL);
    expect(h.raw).toHaveBeenCalledTimes(1);
  });

  it("starts a fresh chain once the previous one has settled", async () => {
    const h = harness([DEFERRAL, "one", DEFERRAL, "two"]);
    const first = h.invoke("cmd_last_fetch_at", { repoPath: "/r" });
    await h.tick();
    await expect(first).resolves.toBe("one");
    const second = h.invoke("cmd_last_fetch_at", { repoPath: "/r" });
    await h.tick();
    await expect(second).resolves.toBe("two");
    expect(h.raw).toHaveBeenCalledTimes(4);
  });
});

describe("the frontend has one IPC entry point", () => {
  it("no module outside src/lib/ipc imports invoke from Tauri directly", () => {
    const files = globSync("src/**/*.{ts,svelte}", { cwd: repoRoot }).map((file) =>
      file.split("\\").join("/"),
    );
    expect(files.length, "the walk found the source tree").toBeGreaterThan(100);
    const direct = files.filter((file) => {
      if (file.startsWith("src/lib/ipc/")) return false;
      if (/\.test\.ts$/.test(file) || file.includes("__tests__")) return false;
      return /import\s*\{[^}]*\binvoke\b[^}]*\}\s*from\s*["']@tauri-apps\/api\/core["']/.test(
        readFileSync(join(repoRoot, file), "utf8"),
      );
    });
    expect(direct, "route these through src/lib/ipc/invoke.ts").toEqual([]);
  });

  it("relies on a backend guarantee that is still in the Rust source", () => {
    const source = readFileSync(
      join(repoRoot, "src-tauri", "src", "engine", "process", "gate.rs"),
      "utf8",
    );
    // The retry above is safe only because a command that reached the
    // mutation guard never carries the deferral marker out.
    expect(/pub\(crate\) fn run_command_scope</.test(source), "run_command_scope exists").toBe(true);
    expect(/fn not_retryable\(/.test(source), "not_retryable exists").toBe(true);
  });
});

describe("invoke wait bound (ft-3b404cb4)", () => {
  const hang = () => new Promise<never>(() => undefined);

  it("a call that never answers rejects with a DeadlineError at its deadline", async () => {
    vi.useFakeTimers();
    try {
      const invoke = withDeferralRetry(hang as never);
      const outcome = invoke("cmd_x", { a: 1 }, { deadlineMs: 5_000 }).catch((e: unknown) => e);
      await vi.advanceTimersByTimeAsync(5_001);
      expect(await outcome).toMatchObject({ name: "DeadlineError", ms: 5_000 });
    } finally {
      vi.useRealTimers();
    }
  });

  it("forwards neither deadlineMs nor signal to the backend, and keeps real options", async () => {
    const raw = vi.fn(async () => "ok");
    const invoke = withDeferralRetry(raw as never);
    await invoke("cmd_x", { a: 1 }, { deadlineMs: 1_000, signal: new AbortController().signal });
    await invoke("cmd_x", undefined, { deadlineMs: 1_000 });
    await invoke("cmd_y", { b: 2 }, { deadlineMs: 1_000, headers: { h: "v" } });
    expect(raw.mock.calls).toEqual([
      ["cmd_x", { a: 1 }],
      ["cmd_x"],
      ["cmd_y", { b: 2 }, { headers: { h: "v" } }],
    ]);
  });

  it("an aborted signal ends the wait at once and an already-aborted one never sends", async () => {
    const raw = vi.fn(hang);
    const invoke = withDeferralRetry(raw as never);
    const controller = new AbortController();
    const outcome = invoke("cmd_x", undefined, { signal: controller.signal }).catch((e: unknown) => e);
    controller.abort();
    expect(await outcome).toMatchObject({ name: "AbortError" });
    const gone = new AbortController();
    gone.abort();
    await expect(invoke("cmd_z", undefined, { signal: gone.signal })).rejects.toMatchObject({ name: "AbortError" });
    expect(raw).toHaveBeenCalledTimes(1);
  });

  it("the deadline covers the deferral backoff, not just one attempt", async () => {
    vi.useFakeTimers();
    try {
      const raw = vi.fn(async () => { throw DEFERRAL; });
      const invoke = withDeferralRetry(raw as never, { random: () => 0, whenShown: () => Promise.resolve() });
      const outcome = invoke("cmd_x", { a: 1 }, { deadlineMs: 4_000 }).catch((e: unknown) => e);
      await vi.advanceTimersByTimeAsync(4_001);
      expect(await outcome).toMatchObject({ name: "DeadlineError" });
    } finally {
      vi.useRealTimers();
    }
  });

  it("bounds the GitHub commands by default so a panel gets a message, not a spinner", async () => {
    vi.useFakeTimers();
    try {
      const invoke = withDeferralRetry(hang as never);
      const context = invoke("cmd_github_context", { repoPath: "/r" }).catch((e: unknown) => e);
      const runs = invoke("cmd_github_runs", { repoPath: "/r" }).catch((e: unknown) => e);
      await vi.advanceTimersByTimeAsync(10 * 60_000);
      expect(await context).toMatchObject({ name: "DeadlineError" });
      expect(await runs).toMatchObject({ name: "DeadlineError" });
    } finally {
      vi.useRealTimers();
    }
  });

  it("waits for an AI pull request draft longer than the host lets a model run", () => {
    const seconds = (file: string, name: string) => {
      const source = readFileSync(join(repoRoot, "src-tauri", "src", ...file.split("/")), "utf8");
      return Number(new RegExp(`const ${name}: Duration = Duration::from_secs\\((\\d+)\\);`).exec(source)?.[1]);
    };
    // A local model gets up to two sidecar calls before its reply and one after it.
    const local = seconds("ai/mod.rs", "COMPLETION_TIMEOUT") + 3 * seconds("harness/sidecar.rs", "DEFAULT_CALL_TIMEOUT");
    const manvi = seconds("harness/sidecar.rs", "ASSIST_TIMEOUT");
    expect(COMMAND_DEADLINES_MS.cmd_github_generate_pr_draft).toBeGreaterThan(Math.max(local, manvi) * 1000);
  });

  it("leaves other commands unbounded, and Infinity opts a bounded one out", async () => {
    vi.useFakeTimers();
    try {
      const answers: Array<(v: string) => void> = [];
      const raw = vi.fn(() => new Promise<string>((resolve) => { answers.push(resolve); }));
      const invoke = withDeferralRetry(raw as never);
      const long = invoke<string>("cmd_long_job", { a: 1 });
      const optedOut = invoke<string>("cmd_github_context", { repoPath: "/r" }, { deadlineMs: Infinity });
      await vi.advanceTimersByTimeAsync(60 * 60_000);
      answers.forEach((answer) => answer("done"));
      await expect(long).resolves.toBe("done");
      await expect(optedOut).resolves.toBe("done");
    } finally {
      vi.useRealTimers();
    }
  });
});
