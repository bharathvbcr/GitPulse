import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const docsRefreshMock = vi.fn(async () => ({
  noteCount: 0,
  truncated: false,
  skippedOversized: 0,
  skippedUnreadable: 0,
  notScanned: 0,
}));

vi.mock("./client", () => ({
  docsRefresh: docsRefreshMock,
}));

const invokeMock = vi.fn(async (_cmd: string, args?: Record<string, unknown>) => ({
  disabled: (args?.disabled as string[] | undefined) ?? [],
  unreadable: false,
  error: null,
  knownBackground: [
    "bg:ci-watch",
    "bg:devmap-live-refresh",
    "bg:docs-live-refresh",
    "bg:metrics-refresh",
  ],
}));

vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

const { featureStore } = await import("../features/featureStore");
const { onDocsRepoChanged, resetDocsVaultRefresh, setDocsVaultRefreshScope } = await import(
  "./liveVault"
);

describe("liveVault feature gating and cancellation", () => {
  beforeEach(async () => {
    vi.useFakeTimers();
    docsRefreshMock.mockClear();
    invokeMock.mockClear();
    resetDocsVaultRefresh();
    setDocsVaultRefreshScope(null);
    await featureStore.load();
    await featureStore.save([]);
  });

  afterEach(() => {
    resetDocsVaultRefresh();
    vi.useRealTimers();
  });

  it("cancels queued docs refreshes immediately when section:code:map is disabled", async () => {
    onDocsRepoChanged("/repo/a");
    // Disable before debounce elapses.
    await featureStore.save(["section:code:map"]);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(docsRefreshMock).not.toHaveBeenCalled();
  });

  it("ignores new repo changes while bg:docs-live-refresh or view:code is disabled", async () => {
    await featureStore.save(["bg:docs-live-refresh"]);
    onDocsRepoChanged("/repo/b");
    await vi.advanceTimersByTimeAsync(2_000);
    expect(docsRefreshMock).not.toHaveBeenCalled();

    await featureStore.save(["view:code"]);
    onDocsRepoChanged("/repo/c");
    await vi.advanceTimersByTimeAsync(2_000);
    expect(docsRefreshMock).not.toHaveBeenCalled();
  });

  it("runs queued docs refresh when enabled", async () => {
    onDocsRepoChanged("/repo/d");
    await vi.advanceTimersByTimeAsync(2_000);
    expect(docsRefreshMock).toHaveBeenCalledWith("/repo/d", { background: true });
  });
});
