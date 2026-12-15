import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  buildViewedStateMap,
  createDebouncedViewedSync,
  formatViewedSyncError,
  normalizeViewedState,
  type ViewedSyncSnapshot,
} from "./prViewedSync";

describe("prViewedSync", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("normalizes viewed states and builds path-indexed maps", () => {
    expect(normalizeViewedState("VIEWED")).toBe("VIEWED");
    expect(normalizeViewedState("DISMISSED")).toBe("DISMISSED");
    expect(normalizeViewedState("UNVIEWED")).toBe("UNVIEWED");
    expect(normalizeViewedState("UNKNOWN")).toBe("UNVIEWED");

    expect(
      buildViewedStateMap([
        { path: "src/a.ts", state: "VIEWED" },
        { path: "src/b.ts", state: "DISMISSED" },
        { path: "", state: "VIEWED" },
      ]),
    ).toEqual({
      "src/a.ts": "VIEWED",
      "src/b.ts": "DISMISSED",
    });
  });

  it("debounces rapid toggles and skips no-op round trips back to server state", async () => {
    const mutate = vi.fn().mockResolvedValue({ path: "src/a.ts", state: "VIEWED" });
    const snapshots: ViewedSyncSnapshot[] = [];
    const latest = () => snapshots[snapshots.length - 1];

    const sync = createDebouncedViewedSync({
      debounceMs: 200,
      mutate,
      onChange: (snap) => {
        snapshots.push(snap);
      },
    });

    sync.hydrate([{ path: "src/a.ts", state: "UNVIEWED" }]);
    // Rapidly check then uncheck before debounce window elapses.
    sync.toggle("src/a.ts", true);
    expect(latest()?.states["src/a.ts"]).toBe("VIEWED");
    sync.toggle("src/a.ts", false);
    expect(latest()?.states["src/a.ts"]).toBe("UNVIEWED");

    await vi.advanceTimersByTimeAsync(250);
    expect(mutate).not.toHaveBeenCalled();
    expect(latest()?.status).toBe("synced");
    expect(latest()?.pendingPaths.size).toBe(0);

    // Check again and let debounce fire once.
    sync.toggle("src/a.ts", true);
    await vi.advanceTimersByTimeAsync(250);
    expect(mutate).toHaveBeenCalledTimes(1);
    expect(mutate).toHaveBeenCalledWith({ path: "src/a.ts", viewed: true });
    expect(latest()?.states["src/a.ts"]).toBe("VIEWED");
    expect(latest()?.status).toBe("synced");
  });

  it("reverts optimistic state and reports actionable error on GraphQL failure", async () => {
    const mutate = vi.fn().mockRejectedValue(new Error("RATE_LIMITED: API rate limit exceeded"));
    const snapshots: ViewedSyncSnapshot[] = [];
    const latest = () => snapshots[snapshots.length - 1];

    const sync = createDebouncedViewedSync({
      debounceMs: 100,
      mutate,
      onChange: (snap) => {
        snapshots.push(snap);
      },
    });

    sync.hydrate([{ path: "src/a.ts", state: "DISMISSED" }]);
    sync.toggle("src/a.ts", true);
    expect(latest()?.states["src/a.ts"]).toBe("VIEWED");
    expect(latest()?.status).toBe("syncing");

    await vi.advanceTimersByTimeAsync(150);
    expect(mutate).toHaveBeenCalledTimes(1);
    expect(latest()?.states["src/a.ts"]).toBe("DISMISSED");
    expect(latest()?.status).toBe("error");
    expect(latest()?.error).toContain("rate limit");
    expect(latest()?.pendingPaths.size).toBe(0);
  });

  it("classifies permission, auth, and offline errors clearly", () => {
    expect(formatViewedSyncError(new Error("FORBIDDEN: Resource not accessible"), "update")).toContain(
      "denied",
    );
    expect(formatViewedSyncError(new Error("HTTP 401 bad credentials"), "load")).toContain(
      "gh auth login",
    );
    expect(formatViewedSyncError(new Error("dial tcp: could not resolve host"), "load")).toContain(
      "Offline",
    );
  });
});
