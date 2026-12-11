import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
vi.mock("../diagnostics/report", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../diagnostics/report")>()),
  reportPanelError: vi.fn(),
}));

const { invoke } = await import("../ipc/invoke");
const { reportPanelError } = await import("../diagnostics/report");
const {
  applyRepoMetricsScope,
  coverageMetric,
  invalidateRepoMetrics,
  locMetric,
  repoMetrics,
  storageMetric,
  totalCodeLines,
} = await import("./repoMetrics");

const invokeMock = vi.mocked(invoke);
const reportMock = vi.mocked(reportPanelError);

const REPO = "/work/alpha";

beforeEach(() => {
  invokeMock.mockReset();
  reportMock.mockReset();
});

// `dispose()` is permanent for a metric, and these are module singletons, so a
// test cleans up by forgetting the repositories it touched instead.
afterEach(() => {
  for (const metric of [locMetric, coverageMetric, storageMetric]) {
    for (const repo of [...metric.trackedRepos]) metric.forget(repo);
  }
});

describe("what each metric measures", () => {
  it.each([
    ["loc", locMetric, "cmd_get_language_stats"],
    ["coverage", coverageMetric, "cmd_scan_coverage"],
    ["storage", storageMetric, "cmd_storage_scan"],
  ] as const)("%s runs its own backend command for the repository", async (_name, metric, command) => {
    invokeMock.mockResolvedValue({ stats: [], truncated: false, scan: { truncated: false } });
    await metric.refresh(REPO, { force: true });
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith(command, { repoPath: REPO });
    expect(metric.snapshot(REPO).state).toBe("ready");
    expect(metric.snapshot(REPO).stale).toBeNull();
  });

  it("registers exactly the three metrics the repo-changed listener revalidates", () => {
    expect(repoMetrics.metrics.map((metric) => metric.name)).toEqual(["loc", "coverage", "storage"]);
  });
});

describe("a bounded scan never reads as a total", () => {
  it("marks a truncated language report partial", async () => {
    invokeMock.mockResolvedValue({ stats: [], truncated: true });
    await locMetric.refresh(REPO, { force: true });
    expect(locMetric.snapshot(REPO).stale).toBe("partial");
  });

  it("marks a truncated coverage report partial", async () => {
    invokeMock.mockResolvedValue({ truncated: true });
    await coverageMetric.refresh(REPO, { force: true });
    expect(coverageMetric.snapshot(REPO).stale).toBe("partial");
  });

  it("reads truncation for storage from the nested scan, not the report", async () => {
    invokeMock.mockResolvedValue({ truncated: true, scan: { truncated: false } });
    await storageMetric.refresh(REPO, { force: true });
    expect(storageMetric.snapshot(REPO).stale).toBeNull();

    invokeMock.mockResolvedValue({ scan: { truncated: true } });
    await storageMetric.refresh(REPO, { force: true });
    expect(storageMetric.snapshot(REPO).stale).toBe("partial");
  });

  it("does not treat a missing storage scan as partial", async () => {
    invokeMock.mockResolvedValue({});
    await storageMetric.refresh(REPO, { force: true });
    expect(storageMetric.snapshot(REPO).stale).toBeNull();
  });
});

describe("failures are recorded under the panel that used to own the fetch", () => {
  it.each([
    [locMetric, "pulse"],
    [coverageMetric, "coverage"],
    [storageMetric, "storage"],
  ] as const)("%s reports to %s", async (metric, source) => {
    invokeMock.mockRejectedValue(new Error("scan exploded"));
    await metric.refresh(REPO, { force: true });
    expect(reportMock).toHaveBeenCalledTimes(1);
    expect(reportMock).toHaveBeenCalledWith(source, "scan exploded");
    const snapshot = metric.snapshot(REPO);
    expect(snapshot.state).toBe("failed");
    expect(snapshot.error).toBe("scan exploded");
  });

  it.each([
    [locMetric, "pulse"],
    [coverageMetric, "coverage"],
    [storageMetric, "storage"],
  ] as const)("%s shows plain copy for a runtime fault, recording the raw fault once under %s", async (metric, source) => {
    const { INTERNAL_ERROR_COPY } = await import("../ui/formatError");
    const { diagnostics } = await import("../diagnostics/diagnostics");
    const { get } = await import("svelte/store");
    diagnostics.clear();
    try {
      invokeMock.mockRejectedValue(new TypeError("Cannot read properties of undefined (reading 'invoke')"));
      await metric.refresh(REPO, { force: true });
      const snapshot = metric.snapshot(REPO);
      expect(snapshot.state).toBe("failed");
      expect(snapshot.error).toBe(INTERNAL_ERROR_COPY);
      // The plain sentence is not logged as a fault of its own…
      expect(reportMock).not.toHaveBeenCalled();
      // …and the raw fault is in Diagnostics, once, under the metric's source.
      const entries = get(diagnostics).filter((entry) => entry.message.includes("reading 'invoke'"));
      expect(entries).toHaveLength(1);
      expect(entries[0]?.source).toBe(source);
    } finally {
      diagnostics.clear();
    }
  });

  it("redacts credentials a failed git command carried before they reach the banner", async () => {
    invokeMock.mockRejectedValue(new Error("fatal: unable to access 'https://user:hunter2secret@example.com/r.git/'"));
    await locMetric.refresh(REPO, { force: true });
    const message = locMetric.snapshot(REPO).error ?? "";
    expect(message).not.toContain("hunter2secret");
    expect(reportMock.mock.calls[0]?.[1]).not.toContain("hunter2secret");
  });

  it("keeps the last good value, marked as predating the failed refresh", async () => {
    invokeMock.mockResolvedValueOnce({ stats: [{ code_lines: 7 }] });
    await locMetric.refresh(REPO, { force: true });
    invokeMock.mockRejectedValueOnce(new Error("later failure"));
    await locMetric.refresh(REPO, { force: true });
    const snapshot = locMetric.snapshot(REPO);
    expect(snapshot.value).toEqual({ stats: [{ code_lines: 7 }] });
    expect(snapshot.stale).toBe("refresh-failed");
  });
});

describe("a change only costs a refresh when the metric is derived from it", () => {
  const gitStateOnly = { kinds: ["git_state"] as const, paths: [], paths_truncated: false };
  const worktreeEdit = { kinds: ["worktree"] as const, paths: ["a.rs"], paths_truncated: false };

  it("leaves line counts and coverage current across a git-state-only change", async () => {
    invokeMock.mockResolvedValue({ stats: [], truncated: false });
    await locMetric.refresh(REPO, { force: true });
    await coverageMetric.refresh(REPO, { force: true });
    locMetric.invalidate(REPO, { ...gitStateOnly, kinds: [...gitStateOnly.kinds] });
    coverageMetric.invalidate(REPO, { ...gitStateOnly, kinds: [...gitStateOnly.kinds] });
    expect(locMetric.snapshot(REPO).stale).toBeNull();
    expect(coverageMetric.snapshot(REPO).stale).toBeNull();
  });

  it("marks them stale the instant a worktree file changes", async () => {
    invokeMock.mockResolvedValue({ stats: [], truncated: false });
    await locMetric.refresh(REPO, { force: true });
    locMetric.invalidate(REPO, { ...worktreeEdit, kinds: [...worktreeEdit.kinds] });
    expect(locMetric.snapshot(REPO).stale).toBe("repository-changed");
  });

  it("includes git state in what storage covers", async () => {
    invokeMock.mockResolvedValue({ scan: { truncated: false } });
    await storageMetric.refresh(REPO, { force: true });
    storageMetric.invalidate(REPO, { ...gitStateOnly, kinds: [...gitStateOnly.kinds] });
    expect(storageMetric.snapshot(REPO).stale).toBe("repository-changed");
  });
});

describe("only as many repositories are tracked as the panel cache holds", () => {
  it("drops the oldest once more than eight have been measured", async () => {
    invokeMock.mockResolvedValue({ stats: [], truncated: false });
    for (let index = 0; index < 12; index += 1) {
      await locMetric.refresh(`/work/repo-${index}`, { force: true });
    }
    expect(locMetric.trackedRepos.length).toBeLessThanOrEqual(8);
  });
});

describe("totalCodeLines", () => {
  it("is null when nothing was measured", () => {
    expect(totalCodeLines(null)).toBeNull();
    expect(totalCodeLines({} as never)).toBeNull();
    expect(totalCodeLines({ stats: "not-an-array" } as never)).toBeNull();
  });

  it("sums code lines and counts a missing figure as zero", () => {
    expect(totalCodeLines({ stats: [{ code_lines: 10 }, { code_lines: 5 }, {}] } as never)).toBe(15);
    expect(totalCodeLines({ stats: [] } as never)).toBe(0);
  });

  it("leaves documentation out of the count, whether known by category or by name", () => {
    const stat = (language: string, category: string, code_lines: number) => ({
      language,
      color_hex: "#000000",
      category,
      code_lines,
      file_count: 1,
      percentage: 0,
    });
    const report = {
      stats: [
        stat("Rust", "programming", 100),
        stat("Svelte", "markup", 40),
        stat("JSON", "data", 7),
        stat("Markdown", "prose", 900),
        stat("AsciiDoc", "prose", 50),
        // A note the backend did not tag as prose is still documentation.
        stat("Text", "data", 30),
      ],
      truncated: false,
      scanned_files: 6,
      candidate_files: 6,
    };
    expect(totalCodeLines(report)).toBe(147);
  });

  it("is zero, not null, for a repository that holds only documentation", () => {
    const report = {
      stats: [{ language: "Markdown", color_hex: "#000", category: "prose", code_lines: 12, file_count: 1, percentage: 100 }],
      truncated: false,
      scanned_files: 1,
      candidate_files: 1,
    };
    expect(totalCodeLines(report)).toBe(0);
  });
});

describe("feature-derived gating of repoMetrics scans", () => {
  it("suppresses individual Insights metrics when their view or section is disabled and resumes on re-enable", async () => {
    vi.useFakeTimers();
    try {
      invokeMock.mockResolvedValue({ stats: [], truncated: false, scan: { truncated: false } });
      const activeScope = { activeKey: REPO, retainedKeys: [REPO], visible: true };

      // Turn off view:insights: none of loc, coverage, or storage should run automatically.
      applyRepoMetricsScope(activeScope, ["view:insights"]);
      const unsubLoc = locMetric.subscribe(REPO, () => {});
      const unsubCov = coverageMetric.subscribe(REPO, () => {});
      const unsubSto = storageMetric.subscribe(REPO, () => {});
      try {
        invalidateRepoMetrics(REPO, null, ["view:insights"]);
        await vi.advanceTimersByTimeAsync(10_000);
        expect(invokeMock).not.toHaveBeenCalled();

        // Turn view:insights back on, but keep storage disabled: loc & coverage run, storage stays quiet.
        applyRepoMetricsScope(activeScope, ["section:insights:storage"]);
        await vi.advanceTimersByTimeAsync(10_000);
        const calledCommands = invokeMock.mock.calls.map(([cmd]) => cmd);
        expect(calledCommands).toContain("cmd_get_language_stats");
        expect(calledCommands).toContain("cmd_scan_coverage");
        expect(calledCommands).not.toContain("cmd_storage_scan");

        // Re-enable storage: storage scan resumes immediately.
        applyRepoMetricsScope(activeScope, []);
        await vi.advanceTimersByTimeAsync(10_000);
        expect(invokeMock.mock.calls.map(([cmd]) => cmd)).toContain("cmd_storage_scan");
      } finally {
        unsubLoc();
        unsubCov();
        unsubSto();
      }
    } finally {
      vi.useRealTimers();
    }
  });
});
