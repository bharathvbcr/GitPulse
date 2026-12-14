import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { PreviewStoreState } from "./previewStore";
import type { PreviewCommitSummary } from "./previewSummary";

const previewMock = vi.hoisted(() => {
  type Listener<T> = (value: T) => void;
  function miniStore<T>(initial: T) {
    let current = initial;
    const listeners = new Set<Listener<T>>();
    return {
      subscribe(fn: Listener<T>) {
        listeners.add(fn);
        fn(current);
        return () => {
          listeners.delete(fn);
        };
      },
      set(next: T) {
        current = next;
        for (const fn of listeners) fn(current);
      },
    };
  }
  const innerState = miniStore<PreviewStoreState>({
    repoPath: null,
    pathsKey: "",
    loading: false,
    outcome: null,
    files: [],
    error: null,
  });
  const innerSummary = miniStore<PreviewCommitSummary | null>(null);
  const refresh = vi.fn(async (repoPath: string | null, paths: string[]) => {
    innerState.set({
      repoPath,
      pathsKey: paths.join("\0"),
      loading: false,
      outcome: null,
      files: [],
      error: null,
    });
  });
  const reset = vi.fn(() => {
    innerState.set({
      repoPath: null,
      pathsKey: "",
      loading: false,
      outcome: null,
      files: [],
      error: null,
    });
    innerSummary.set(null);
  });
  return { innerState, innerSummary, refresh, reset };
});

vi.mock("./previewStore", () => ({
  previewStore: {
    subscribe: previewMock.innerState.subscribe,
    refresh: previewMock.refresh,
    reset: previewMock.reset,
  },
  previewSummary: {
    subscribe: previewMock.innerSummary.subscribe,
  },
}));

describe("codeintel previewFacade", () => {
  beforeEach(() => {
    vi.resetModules();
    previewMock.refresh.mockClear();
    previewMock.reset.mockClear();
  });

  it("stays idle before loading and wires subscriptions on first active refresh", async () => {
    const { previewStoreFacade, previewSummaryFacade } = await import("./previewFacade");

    expect(get(previewStoreFacade).repoPath).toBeNull();
    expect(get(previewSummaryFacade)).toBeNull();

    // Empty refresh and reset before wiring do not load the heavy store.
    await previewStoreFacade.refresh(null, []);
    previewStoreFacade.reset();
    expect(previewMock.refresh).not.toHaveBeenCalled();
    expect(previewMock.reset).not.toHaveBeenCalled();

    // Active refresh loads and wires previewStore + previewSummary.
    await previewStoreFacade.refresh("/repo", ["src/a.ts"]);
    expect(previewMock.refresh).toHaveBeenCalledWith("/repo", ["src/a.ts"]);
    expect(get(previewStoreFacade).repoPath).toBe("/repo");

    // Subsequent empty refresh and reset delegate once wired.
    await previewStoreFacade.refresh(null, []);
    expect(previewMock.refresh).toHaveBeenLastCalledWith(null, []);

    previewStoreFacade.reset();
    await Promise.resolve();
    expect(previewMock.reset).toHaveBeenCalledTimes(1);
  });
});
