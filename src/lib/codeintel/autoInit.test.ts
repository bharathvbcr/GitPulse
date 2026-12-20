// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi, beforeEach, afterEach } from "vitest";
import { blockedOnMissingTool, createAutoInit, stoppedShortUnderLoad } from "./autoInit";
import type { InitReport } from "./types";

function report(overrides: Partial<InitReport> = {}): InitReport {
  return {
    repo: "/a",
    state_dir: "/a/.devmap",
    exclude: { status: "added", file: "/a/.git/info/exclude", pattern: "/.devmap/" },
    workspace_registry: "/a/.devmap/workspace.json",
    workspace_reason: null,
    skipped_untrusted: [], skipped_unavailable: [],
    devmap_available: true,
    ...overrides,
  };
}

function scope(activeKey: string | null, retainedKeys: string[], visible = true) {
  return { activeKey, retainedKeys, visible };
}

describe("autoInit", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("initializes the active repository with the whole open-tab set", async () => {
    const initialize = vi.fn(async () => report());
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope("/a", ["/a", "/b"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledWith("/a", ["/a", "/b"]);
    expect(index.get("/a").report?.workspace_registry).toBe("/a/.devmap/workspace.json");
    index.reset();
  });

  it("does not re-ask while the open-tab set is unchanged", async () => {
    const initialize = vi.fn(async () => report());
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope("/a", ["/a", "/b"]));
    await vi.advanceTimersByTimeAsync(0);
    // Scope objects churn on every visibility change and tab render; only a
    // real change to the set may cost a filesystem write and a registry lock.
    index.setScope(scope("/a", ["/b", "/a"]));
    index.setScope(scope("/a", ["/a", "/b"], false));
    await vi.advanceTimersByTimeAsync(10);
    expect(initialize).toHaveBeenCalledTimes(1);
    index.reset();
  });

  it("re-syncs when a repository is opened or closed", async () => {
    const initialize = vi.fn(async () => report());
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    index.setScope(scope("/a", ["/a", "/b"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenNthCalledWith(2, "/a", ["/a", "/b"]);
    index.reset();
  });

  it("coalesces a burst of scope changes into one call", async () => {
    const initialize = vi.fn(async () => report());
    const index = createAutoInit({ debounceMs: 50, initialize });
    index.setScope(scope("/a", ["/a"]));
    index.setScope(scope("/a", ["/a", "/b"]));
    index.setScope(scope("/a", ["/a", "/b", "/c"]));
    await vi.advanceTimersByTimeAsync(50);
    expect(initialize).toHaveBeenCalledTimes(1);
    expect(initialize).toHaveBeenCalledWith("/a", ["/a", "/b", "/c"]);
    index.reset();
  });

  it("retries after a failure instead of remembering it as done", async () => {
    const initialize = vi
      .fn<(repo: string, open: string[]) => Promise<InitReport>>()
      .mockRejectedValueOnce(new Error("locked"))
      .mockResolvedValue(report());
    const warn = vi.fn();
    const index = createAutoInit({ debounceMs: 0, initialize, warn });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(index.get("/a").error).toBe("locked");
    expect(warn).toHaveBeenCalledWith("devcouncil-init", "/a: locked");

    // The same scope again must retry, because nothing was applied.
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledTimes(2);
    expect(index.get("/a").error).toBeNull();
    index.reset();
  });

  it("reports a refusal instead of letting it pass silently", async () => {
    const warn = vi.fn();
    const index = createAutoInit({
      debounceMs: 0,
      warn,
      initialize: async () =>
        report({
          exclude: { status: "refused", reason: "a later rule re-includes it" },
          workspace_registry: null,
          workspace_reason: "the DevMap state directory is not ignored",
        }),
    });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(warn).toHaveBeenCalledWith(
      "devcouncil-init",
      expect.stringContaining("couldn't be hidden from git status"),
    );
    expect(warn).toHaveBeenCalledWith(
      "devcouncil-init",
      expect.stringContaining("cross-repository search has no registry"),
    );
    // A refusal is still a completed answer: it must not spin.
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(10);
    expect(warn).toHaveBeenCalledTimes(2);
    index.reset();
  });

  it("retries a deferred ignore check after the backoff instead of remembering it", async () => {
    const deferred = "git check-ignore deferred under load after 2.008s: the git spawn rate limit admitted nothing sooner";
    const initialize = vi
      .fn<(repo: string, open: string[]) => Promise<InitReport>>()
      .mockResolvedValueOnce(
        report({
          exclude: { status: "refused", reason: deferred },
          workspace_registry: null,
          workspace_reason: `the ignore check did not run (${deferred}); not creating untracked state until it does`,
        }),
      )
      .mockResolvedValue(report());
    const warn = vi.fn();
    // The base backoff, unspread: the spread has its own test below.
    const index = createAutoInit({ debounceMs: 0, initialize, warn, random: () => 0 });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledTimes(1);
    expect(warn).toHaveBeenCalledTimes(2);

    // The same scope inside the backoff must not start another child.
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(2_999);
    expect(initialize).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(initialize).toHaveBeenCalledTimes(2);
    expect(index.get("/a").report?.workspace_registry).toBe("/a/.devmap/workspace.json");
    index.reset();
  });

  it("spreads a deferred retry upward, through the shared jitter", async () => {
    const deferred = "git check-ignore deferred under load after 2.008s: the git spawn rate limit admitted nothing sooner";
    const shed = report({
      exclude: { status: "refused", reason: deferred },
      workspace_registry: null,
      workspace_reason: `the ignore check did not run (${deferred}); not creating untracked state until it does`,
    });
    const retryAt = async (draw: number) => {
      const initialize = vi
        .fn<(repo: string, open: string[]) => Promise<InitReport>>()
        .mockResolvedValueOnce(shed)
        .mockResolvedValue(report());
      const index = createAutoInit({ debounceMs: 0, initialize, warn: () => {}, random: () => draw });
      index.setScope(scope("/a", ["/a"]));
      await vi.advanceTimersByTimeAsync(0);
      let waited = 0;
      while (initialize.mock.calls.length < 2 && waited < 10_000) {
        await vi.advanceTimersByTimeAsync(250);
        waited += 250;
      }
      index.reset();
      return waited;
    };
    // The same deferral, three draws: three different waits, none shorter
    // than the 3 s base.
    expect([await retryAt(0), await retryAt(0.5), await retryAt(1)]).toEqual([3_000, 3_750, 4_500]);
  });

  it("keeps initializing a different repository while one deferral is backing off", async () => {
    const deferred = "git check-ignore deferred under load after 2.008s: the git spawn rate limit admitted nothing sooner";
    const initialize = vi.fn(async (repo: string) => {
      if (repo === "/a") {
        return report({
          repo: "/a",
          exclude: { status: "refused", reason: deferred },
          workspace_registry: null,
          workspace_reason: `the ignore check did not run (${deferred}); not creating untracked state until it does`,
        });
      }
      return report({ repo: "/b", workspace_registry: "/b/.devmap/workspace.json" });
    });
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope("/a", ["/a", "/b"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledTimes(1);

    index.setScope(scope("/b", ["/a", "/b"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledTimes(2);
    expect(initialize).toHaveBeenLastCalledWith("/b", ["/a", "/b"]);
    expect(index.get("/b").report?.workspace_registry).toBe("/b/.devmap/workspace.json");

    // Coming back inside the backoff must not start a third child.
    index.setScope(scope("/a", ["/a", "/b"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledTimes(2);
    index.reset();
  });

  it("stops retrying a deferral that never clears", async () => {
    const deferred = "git check-ignore deferred under load after 0.000s: background work is shed while the git spawn rate budget is low";
    const initialize = vi.fn(async () =>
      report({
        exclude: { status: "refused", reason: deferred },
        workspace_registry: null,
        workspace_reason: `the ignore check did not run (${deferred}); not creating untracked state until it does`,
      }),
    );
    const index = createAutoInit({ debounceMs: 0, initialize, random: () => 0 });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    // 3s + 6s + 12s + 24s + 30s of backoff, then one settled attempt.
    await vi.advanceTimersByTimeAsync(3_000 + 6_000 + 12_000 + 24_000 + 30_000);
    const settled = initialize.mock.calls.length;
    expect(settled).toBe(6);
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(60_000);
    expect(initialize).toHaveBeenCalledTimes(settled);
    index.reset();
  });

  it("warns when a written registry omitted untrusted repositories", async () => {
    const warn = vi.fn();
    const index = createAutoInit({
      debounceMs: 0,
      warn,
      initialize: async () => report({ skipped_untrusted: ["/untrusted"] }),
    });
    index.setScope(scope("/a", ["/a", "/untrusted"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(index.get("/a").report?.workspace_registry).toBe("/a/.devmap/workspace.json");
    expect(warn).toHaveBeenCalledWith(
      "devcouncil-init",
      "/a: cross-repository search omitted untrusted repositories — /untrusted",
    );
    index.reset();
  });

  it("names a tab the registry could not register instead of losing the registry", async () => {
    const warn = vi.fn();
    const index = createAutoInit({
      debounceMs: 0,
      warn,
      initialize: async () =>
        report({
          skipped_untrusted: ["/untrusted"],
          skipped_unavailable: ["/gone: Cannot access path '/gone'"],
        }),
    });
    index.setScope(scope("/a", ["/a", "/gone", "/untrusted"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(index.get("/a").report?.workspace_registry).toBe("/a/.devmap/workspace.json");
    expect(warn).toHaveBeenCalledWith(
      "devcouncil-init",
      "/a: cross-repository search omitted untrusted repositories — /untrusted",
    );
    expect(warn).toHaveBeenCalledWith(
      "devcouncil-init",
      "/a: cross-repository search omitted open tabs it couldn't register — /gone: Cannot access path '/gone'",
    );
    expect(warn).not.toHaveBeenCalledWith("devcouncil-init", expect.stringContaining("has no registry"));
    index.reset();
  });

  it("names an omitted tab once across activations, and again only if it recurs", async () => {
    // The registry is shared, so every activation's report lists the same
    // omission. Field case: one deleted worktree, 22 identical warnings.
    const warn = vi.fn();
    let skipped = ["/gone: Cannot access path '/gone'"];
    const index = createAutoInit({
      debounceMs: 0,
      warn,
      initialize: async (repo) => report({ repo, skipped_unavailable: skipped }),
    });
    const omitted = () =>
      warn.mock.calls.filter(([, message]) => String(message).includes("couldn't register"));

    for (const active of ["/a", "/b", "/c"]) {
      index.setScope(scope(active, ["/a", "/b", "/c", "/gone"]));
      await vi.advanceTimersByTimeAsync(0);
    }
    expect(omitted()).toHaveLength(1);
    expect(omitted()[0][1]).toBe(
      "/a: cross-repository search omitted open tabs it couldn't register — /gone: Cannot access path '/gone'",
    );

    // A second, different omission is its own fact and is named alone.
    skipped = ["/gone: Cannot access path '/gone'", "/also: Cannot access path '/also'"];
    index.setScope(scope("/a", ["/a", "/b", "/c", "/gone", "/also"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(omitted()).toHaveLength(2);
    expect(omitted()[1][1]).toBe(
      "/a: cross-repository search omitted open tabs it couldn't register — /also: Cannot access path '/also'",
    );

    // Registered cleanly, then lost again: that recurrence is reported.
    skipped = [];
    index.setScope(scope("/b", ["/a", "/b"]));
    await vi.advanceTimersByTimeAsync(0);
    skipped = ["/gone: Cannot access path '/gone'"];
    index.setScope(scope("/c", ["/a", "/b", "/c", "/gone"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(omitted()).toHaveLength(3);
    index.reset();
  });

  it("forgets a repository once its tab closes", async () => {
    const initialize = vi.fn(async () => report());
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    index.setScope(scope("/b", ["/b"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(index.get("/a").report).toBeNull();

    // Re-opening it is a fresh repository as far as this controller knows, so
    // a clone that was re-created on disk is initialized again.
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledTimes(3);
    index.reset();
  });

  it("does nothing without an active repository", async () => {
    const initialize = vi.fn(async () => report());
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope(null, []));
    await vi.advanceTimersByTimeAsync(10);
    expect(initialize).not.toHaveBeenCalled();
    index.reset();
  });

  it("never runs two initializations at once", async () => {
    let active = 0;
    let peak = 0;
    const initialize = vi.fn(async () => {
      active += 1;
      peak = Math.max(peak, active);
      await Promise.resolve();
      active -= 1;
      return report();
    });
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    index.setScope(scope("/a", ["/a", "/b"]));
    index.setScope(scope("/a", ["/a", "/b", "/c"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(peak).toBe(1);
    index.reset();
  });
  it("retries a repository that was initialized before devmap existed", async () => {
    // The gap this closes: with no devmap on PATH the registry step is skipped
    // and the run still succeeds, so the old guard remembered it as done.
    // Installing devmap then changed nothing for any repository already open —
    // cross-repository search kept answering "nothing" for the rest of the
    // session, for a reason that had just been fixed.
    const initialize = vi
      .fn<(repo: string, open: string[]) => Promise<InitReport>>()
      .mockResolvedValueOnce(
        report({
          devmap_available: false,
          workspace_registry: null,
          workspace_reason: "devmap is not installed and this repository has no DevMap state yet",
        }),
      )
      .mockResolvedValue(report());
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    expect(index.get("/a").report?.workspace_registry).toBeNull();

    index.onToolsChanged();
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledTimes(2);
    expect(index.get("/a").report?.workspace_registry).toBe("/a/.devmap/workspace.json");
    index.reset();
  });

  it("does not re-initialize a finished repository when the tools are probed", async () => {
    // Probes are frequent — three surfaces call the tool status on mount — so
    // a blanket invalidation would cost a filesystem write and a registry lock
    // every time a panel opened.
    const initialize = vi.fn(async () => report());
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    index.onToolsChanged();
    index.onToolsChanged();
    await vi.advanceTimersByTimeAsync(10);
    expect(initialize).toHaveBeenCalledTimes(1);
    index.reset();
  });

  it("stops redoing a repository that is short for a reason no install fixes", async () => {
    // A refused exclude is not repaired by installing anything, and a probe
    // that kept clearing it would re-run initialization — and re-emit its
    // warning — on every Settings open, forever.
    const initialize = vi.fn(async () =>
      report({
        exclude: { status: "refused", reason: "a later rule re-includes it" },
        workspace_registry: null,
        workspace_reason: "the DevMap state directory is not ignored",
      }),
    );
    const index = createAutoInit({ debounceMs: 0, initialize, warn: vi.fn() });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    index.onToolsChanged();
    await vi.advanceTimersByTimeAsync(10);
    expect(initialize).toHaveBeenCalledTimes(1);
    index.reset();
  });

  it("clears a blocked repository only once, then leaves it alone", async () => {
    // Self-limiting: the second run reports devmap present but fails for
    // another reason, so it is no longer blocked and further probes are free.
    const initialize = vi
      .fn<(repo: string, open: string[]) => Promise<InitReport>>()
      .mockResolvedValueOnce(report({ devmap_available: false, workspace_registry: null }))
      .mockResolvedValue(
        report({ workspace_registry: null, workspace_reason: "registry lock is held" }),
      );
    const index = createAutoInit({ debounceMs: 0, initialize, warn: vi.fn() });
    index.setScope(scope("/a", ["/a"]));
    await vi.advanceTimersByTimeAsync(0);
    index.onToolsChanged();
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenCalledTimes(2);
    index.onToolsChanged();
    index.onToolsChanged();
    await vi.advanceTimersByTimeAsync(10);
    expect(initialize).toHaveBeenCalledTimes(2);
    index.reset();
  });

  it("has nothing to redo before any repository is open", async () => {
    const initialize = vi.fn(async () => report());
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.onToolsChanged();
    await vi.advanceTimersByTimeAsync(10);
    expect(initialize).not.toHaveBeenCalled();
    index.reset();
  });

  it("re-runs the whole open-tab set, not just the repository that was blocked", async () => {
    const initialize = vi
      .fn<(repo: string, open: string[]) => Promise<InitReport>>()
      .mockResolvedValueOnce(report({ devmap_available: false, workspace_registry: null }))
      .mockResolvedValue(report());
    const index = createAutoInit({ debounceMs: 0, initialize });
    index.setScope(scope("/a", ["/a", "/b"]));
    await vi.advanceTimersByTimeAsync(0);
    index.onToolsChanged();
    await vi.advanceTimersByTimeAsync(0);
    expect(initialize).toHaveBeenNthCalledWith(2, "/a", ["/a", "/b"]);
    index.reset();
  });
});

describe("blockedOnMissingTool", () => {
  it("is the absence of devmap and nothing else", () => {
    expect(blockedOnMissingTool(report({ devmap_available: false }))).toBe(true);
    expect(blockedOnMissingTool(report())).toBe(false);
  });

  it("does not call a refused exclude a tool problem", () => {
    const refused = report({
      exclude: { status: "refused", reason: "a later rule re-includes it" },
      workspace_registry: null,
    });
    expect(blockedOnMissingTool(refused)).toBe(false);
  });

  it("does not call an unwritten registry a tool problem when devmap is there", () => {
    expect(blockedOnMissingTool(report({ workspace_registry: null }))).toBe(false);
  });
});

describe("stoppedShortUnderLoad", () => {
  it("is only a probe the spawn gate did not run", () => {
    const deferred = "git check-ignore deferred under load after 2.008s: the git spawn rate limit admitted nothing sooner";
    expect(
      stoppedShortUnderLoad(
        report({
          exclude: { status: "refused", reason: deferred },
          workspace_registry: null,
        }),
      ),
    ).toBe(true);
    expect(
      stoppedShortUnderLoad(
        report({
          exclude: { status: "refused", reason: "a later rule re-includes it" },
          workspace_registry: null,
          workspace_reason: "the DevMap state directory is not ignored",
        }),
      ),
    ).toBe(false);
    expect(stoppedShortUnderLoad(report())).toBe(false);
  });
});
