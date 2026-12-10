import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createReporter } from "../diagnostics/report";
import { INTERNAL_ERROR_COPY } from "./formatError";
import {
  createRecoverableAction,
  DEFAULT_RETRY_DELAYS_MS,
  MAX_AUTO_RETRIES,
} from "./recoverableAction.svelte";

function makeSink() {
  const recorded: Array<{ severity: "error" | "warning"; source: string; message: string }> = [];
  return {
    recorded,
    warn: (source: string, detail: unknown) =>
      recorded.push({ severity: "warning" as const, source, message: String(detail) }),
    error: (source: string, detail: unknown) =>
      recorded.push({ severity: "error" as const, source, message: String(detail) }),
  };
}

describe("createRecoverableAction", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("recovers automatically from transient failures within two bounded retries", async () => {
    const sink = makeSink();
    const report = createReporter(sink);
    let calls = 0;

    const action = createRecoverableAction(
      async () => {
        calls += 1;
        if (calls < 3) throw new Error(`transient failure ${calls}`);
        return "connected";
      },
      {
        source: "mavi",
        retry: { maxRetries: 2, delaysMs: DEFAULT_RETRY_DELAYS_MS },
        report,
      },
    );

    const promise = action.run();
    await Promise.resolve();
    expect(calls).toBe(1);
    expect(action.status).toBe("retrying");
    expect(action.retrying).toBe(true);
    expect(action.retriesDone).toBe(1);

    // First backoff: 500ms
    await vi.advanceTimersByTimeAsync(499);
    expect(calls).toBe(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(calls).toBe(2);
    expect(action.status).toBe("retrying");
    expect(action.retriesDone).toBe(2);

    // Second backoff: 1500ms
    await vi.advanceTimersByTimeAsync(1499);
    expect(calls).toBe(2);
    await vi.advanceTimersByTimeAsync(1);

    const result = await promise;
    expect(result).toEqual({ ok: true, value: "connected" });
    expect(action.status).toBe("succeeded");
    expect(action.error).toBeNull();
    expect(action.retrying).toBe(false);
    expect(action.exhausted).toBe(false);
    // Transient recovery should not spam Diagnostics with error entries.
    expect(sink.recorded).toHaveLength(0);
  });

  it("reports persistent failure to Diagnostics after retries exhaust and supports retry/dismiss", async () => {
    const sink = makeSink();
    const report = createReporter(sink);
    let shouldFail = true;
    let calls = 0;

    const action = createRecoverableAction(
      async (path: string) => {
        calls += 1;
        if (shouldFail) throw new Error(`diff failed for ${path}`);
        return `patch:${path}`;
      },
      {
        source: "mavi",
        retry: { maxRetries: 2, delaysMs: [500, 1500] },
        report,
      },
    );

    const firstRun = action.run("src/lib/ui/formatError.ts");
    await vi.advanceTimersByTimeAsync(500);
    await vi.advanceTimersByTimeAsync(1500);
    const failed = await firstRun;

    expect(calls).toBe(3); // 1 initial + 2 retries
    expect(failed).toEqual({ ok: false, error: "diff failed for src/lib/ui/formatError.ts" });
    expect(action.status).toBe("error");
    expect(action.exhausted).toBe(true);
    expect(action.retriesDone).toBe(2);
    expect(action.visibleError).toBe("diff failed for src/lib/ui/formatError.ts");
    expect(sink.recorded).toEqual([
      { severity: "warning", source: "mavi", message: "diff failed for src/lib/ui/formatError.ts" },
    ]);

    // Dismiss hides banner without clearing Diagnostics
    action.dismiss();
    expect(action.dismissed).toBe(true);
    expect(action.visibleError).toBeNull();
    expect(action.error).toBe("diff failed for src/lib/ui/formatError.ts");

    // Manual retry replays last arguments and clears dismissed state
    shouldFail = false;
    const recovered = await action.retry();
    expect(recovered).toEqual({ ok: true, value: "patch:src/lib/ui/formatError.ts" });
    expect(action.status).toBe("succeeded");
    expect(action.dismissed).toBe(false);
    expect(action.error).toBeNull();
  });

  it("caps automatic retries at MAX_AUTO_RETRIES (2) even if a higher value is requested", async () => {
    const sink = makeSink();
    const report = createReporter(sink);
    let calls = 0;

    const action = createRecoverableAction(
      async () => {
        calls += 1;
        throw new Error("still down");
      },
      {
        source: "worktrees",
        retry: { maxRetries: 10, delaysMs: [100, 200, 300] },
        report,
      },
    );

    expect(action.maxRetries).toBe(MAX_AUTO_RETRIES);
    const run = action.run();
    await vi.advanceTimersByTimeAsync(1000);
    await run;
    expect(calls).toBe(3); // 1 initial + 2 capped retries
  });

  it("never auto-retries mutating operations when retry is omitted", async () => {
    const sink = makeSink();
    const report = createReporter(sink);
    let calls = 0;

    const action = createRecoverableAction(
      async () => {
        calls += 1;
        throw new Error("permission denied");
      },
      {
        source: "settings",
        report,
      },
    );

    expect(action.maxRetries).toBe(0);
    const result = await action.run();
    expect(calls).toBe(1);
    expect(result).toEqual({ ok: false, error: "permission denied" });
    expect(action.status).toBe("error");
    expect(action.exhausted).toBe(false);
    expect(sink.recorded).toEqual([
      { severity: "warning", source: "settings", message: "permission denied" },
    ]);
  });

  it("sanitizes JavaScript runtime faults via reportPanelError while logging raw text to Diagnostics", async () => {
    const sink = makeSink();
    const report = createReporter(sink);

    const action = createRecoverableAction(
      async () => {
        throw new TypeError("Cannot read properties of undefined (reading 'invoke')");
      },
      {
        source: "mavi",
        report,
      },
    );

    const result = await action.run();
    expect(result).toEqual({ ok: false, error: INTERNAL_ERROR_COPY });
    expect(action.visibleError).toBe(INTERNAL_ERROR_COPY);
    expect(sink.recorded[0]?.source).toBe("mavi");
    expect(sink.recorded[0]?.message).toContain("Cannot read properties of undefined");
  });

  it("cancels pending retry timers cleanly on dispose (unmount) without firing further attempts", async () => {
    const sink = makeSink();
    const report = createReporter(sink);
    let calls = 0;

    const action = createRecoverableAction(
      async () => {
        calls += 1;
        throw new Error("host warming up");
      },
      {
        source: "mavi",
        retry: { maxRetries: 2, delaysMs: [500, 1500] },
        report,
      },
    );

    const pending = action.run();
    await Promise.resolve();
    expect(calls).toBe(1);
    expect(action.retrying).toBe(true);

    // Component unmounts while waiting for the 500ms backoff timer
    action.dispose();
    const settled = await pending;
    expect(settled).toEqual({ ok: false, error: "", cancelled: true });

    await vi.advanceTimersByTimeAsync(5000);
    expect(calls).toBe(1);
    expect(sink.recorded).toHaveLength(0);
  });
});
