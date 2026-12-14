import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";

const calls: string[] = [];
let answer: () => unknown = () => ({ available: true, owner: "o", repo: "r", workflow_runs: [], releases: [] });

vi.mock("./invoke", () => ({
  invoke: async (command: string) => {
    calls.push(command);
    if (command === "cmd_github_context") return answer();
    throw new Error(`no ${command} in this test`);
  },
}));

import { loadWork } from "../work/load";
import { createWorkRefresh } from "../work/refresh";
import {
  GITHUB_CONTEXT_FRESH_MS,
  GITHUB_CONTEXT_RETURN_BLUR_MS,
  githubContextDegraded,
  invalidateGitHubContext,
  invalidateOnReturn,
  readGitHubContext,
  sharedGitHubContext,
} from "./githubContext";

const clean = { available: true, owner: "o", repo: "r", workflow_runs: [], releases: [] };

beforeEach(() => {
  calls.length = 0;
  invalidateGitHubContext();
  answer = () => clean;
});

describe("shared GitHub context read", () => {
  it("three consumers asking together reach the backend once and get the same payload", async () => {
    let reads = 0;
    const read = async () => (reads += 1, clean);
    const [a, b, c] = await Promise.all([
      sharedGitHubContext("/r", read),
      sharedGitHubContext("/r", read),
      sharedGitHubContext("/r", read),
    ]);
    expect(reads).toBe(1);
    expect(a).toBe(b);
    expect(b).toBe(c);
  });

  it("serves a clean answer inside the freshness window and reads again after it", async () => {
    let clock = 1_000;
    let reads = 0;
    const read = async () => (reads += 1, clean);
    await sharedGitHubContext("/r", read, { now: () => clock });
    clock += GITHUB_CONTEXT_FRESH_MS - 1;
    await sharedGitHubContext("/r", read, { now: () => clock });
    expect(reads).toBe(1);
    clock += 2;
    await sharedGitHubContext("/r", read, { now: () => clock });
    expect(reads).toBe(2);
  });

  it("keeps repositories apart, and force or invalidate reads again", async () => {
    let reads = 0;
    const read = async () => (reads += 1, clean);
    await sharedGitHubContext("/a", read);
    await sharedGitHubContext("/b", read);
    expect(reads).toBe(2);
    await sharedGitHubContext("/a", read, { force: true });
    expect(reads).toBe(3);
    invalidateGitHubContext("/a");
    await sharedGitHubContext("/a", read);
    expect(reads).toBe(4);
  });

  it("a failed read rejects every joiner and is not kept", async () => {
    let reads = 0;
    const read = async () => {
      reads += 1;
      throw new Error("gh not authenticated");
    };
    const results = await Promise.allSettled([sharedGitHubContext("/r", read), sharedGitHubContext("/r", read)]);
    expect(results.map((r) => r.status)).toEqual(["rejected", "rejected"]);
    await expect(sharedGitHubContext("/r", read)).rejects.toThrow("gh not authenticated");
    expect(reads).toBe(2);
  });

  it("a partial payload reaches every joiner with its degradation intact and is not kept", async () => {
    const partial = { ...clean, releases_error: "rate limited", warnings: ["PR listing failed to parse"] };
    let reads = 0;
    const read = async () => (reads += 1, partial);
    const [a, b] = await Promise.all([sharedGitHubContext("/r", read), sharedGitHubContext("/r", read)]);
    expect(a).toBe(partial);
    expect(b.releases_error).toBe("rate limited");
    await sharedGitHubContext("/r", read);
    expect(reads).toBe(2);
  });

  it("names what counts as degraded", () => {
    expect(githubContextDegraded(clean)).toBe(false);
    expect(githubContextDegraded({ ...clean, error: "boom" })).toBe(true);
    expect(githubContextDegraded({ ...clean, runs_error: "x" })).toBe(true);
    expect(githubContextDegraded({ ...clean, warnings: ["w"] })).toBe(true);
    expect(githubContextDegraded({ ...clean, releases_error: null, warnings: [] })).toBe(false);
    expect(githubContextDegraded(null)).toBe(true);
  });
});

describe("Work and GitHubPanel share one read", () => {
  // The panels cannot be mounted here (no DOM in vitest), so each consumer is
  // exercised the way it calls the owner: Work through `loadWork`, GitHubPanel
  // through `readGitHubContext` with the `force` its read sites pass (mount and
  // the once-a-minute background read: false; Refresh and post-action reloads:
  // true). GitHubPanel also carries the issue monitor ManviOpsPanel used to be.
  const githubCalls = () => calls.filter((c) => c === "cmd_github_context").length;

  it("all three asking inside the window invoke the command once", async () => {
    await Promise.all([
      loadWork("/repo"),
      readGitHubContext("/repo", { force: false }),
      readGitHubContext("/repo", { force: false }),
    ]);
    expect(githubCalls()).toBe(1);
    await loadWork("/repo");
    await readGitHubContext("/repo", { force: false });
    expect(githubCalls()).toBe(1);
  });

  it("an explicit refresh in a panel forces a new read, and the next reuse sees it", async () => {
    await readGitHubContext("/repo", { force: false });
    await readGitHubContext("/repo", { force: true });
    expect(githubCalls()).toBe(2);
    await loadWork("/repo");
    expect(githubCalls()).toBe(2);
  });

  it("a failed read fails for each of the three (Work, the mount read, the background read), and none of them gets an empty success", async () => {
    answer = () => {
      throw new Error("gh not authenticated");
    };
    const [work, panel, background] = await Promise.allSettled([
      loadWork("/repo"),
      readGitHubContext("/repo", { force: false }),
      readGitHubContext("/repo", { force: false }),
    ]);
    expect(work.status).toBe("fulfilled");
    if (work.status === "fulfilled") {
      expect(work.value.sources.github.ok).toBe(false);
      expect(work.value.sources.github.detail).toContain("gh not authenticated");
    }
    expect(panel.status).toBe("rejected");
    expect(background.status).toBe("rejected");
    expect(githubCalls()).toBe(1);
  });

  it("a partial read reaches each consumer with its degradation intact, and the next ask reads again", async () => {
    const partial = { ...clean, releases_error: "rate limited", warnings: ["PR listing failed to parse"] };
    answer = () => partial;
    const [work, panel, background] = await Promise.all([
      loadWork("/repo"),
      readGitHubContext<typeof partial>("/repo", { force: false }),
      readGitHubContext<typeof partial>("/repo", { force: false }),
    ]);
    expect(panel).toBe(partial);
    expect(background.releases_error).toBe("rate limited");
    expect(background.warnings).toEqual(["PR listing failed to parse"]);
    expect(work.sources.github.detail).not.toBe("");
    expect(githubCalls()).toBe(1);
    await readGitHubContext("/repo", { force: false });
    expect(githubCalls()).toBe(2);
  });
});

describe("Work's Refresh button", () => {
  const githubCalls = () => calls.filter((c) => c === "cmd_github_context").length;

  function refresher() {
    const refresh = createWorkRefresh({
      load: loadWork,
      collisions: async () => {
        throw new Error("collision check not part of this test");
      },
    });
    return (options?: { force?: boolean }) =>
      new Promise<void>((resolve) => {
        refresh.request("/repo", { projection() {}, collisions() {}, finished: () => resolve() }, options);
      });
  }

  it("a refresh the person asked for reads GitHub again inside the freshness window", async () => {
    const request = refresher();
    await request();
    expect(githubCalls()).toBe(1);
    await request(); // a mount, a return to the view, a status-driven reload
    expect(githubCalls()).toBe(1);
    await request({ force: true }); // the Refresh button
    expect(githubCalls()).toBe(2);
  });

  it("WorkView's button asks for a forced refresh and nothing else does", () => {
    const view = readFileSync(new URL("../components/WorkView.svelte", import.meta.url), "utf8");
    expect(view.match(/refresh\(\s*\$repoStore\.currentPath\s*,\s*true\s*\)/g)).toHaveLength(1);
    expect(view).toMatch(/function refresh\(\s*repo: string,\s*force = false\s*\)/);
  });

  it("a forced request replaced by an ordinary one for the same repository stays forced", async () => {
    const request = refresher();
    await request();
    const first = request({ force: true });
    const second = request();
    await Promise.all([first, second]);
    expect(githubCalls()).toBe(2);
  });
});

describe("the panels read through the owner", () => {
  const panel = readFileSync(new URL("../components/GitHubPanel.svelte", import.meta.url), "utf8");
  const issues = readFileSync(new URL("../components/IssueTaskActions.svelte", import.meta.url), "utf8");

  it("neither asks the backend for the context itself", () => {
    expect(panel).not.toContain('"cmd_github_context"');
    // The issue block's task wiring takes the pane's list; it never reads GitHub.
    expect(issues).not.toContain('"cmd_github_context"');
    expect(issues).not.toContain("readGitHubContext");
    expect(panel).toMatch(/readGitHubContext<GitHubContext>\(\s*repo\s*,\s*\{\s*force\s*\}\s*\)/);
  });

  it("only the mount read and the once-a-minute background read may reuse; every refresh forces", () => {
    expect(panel).toMatch(/async function loadFor\(\s*repo: string,\s*force = true\s*\)/);
    expect(panel.match(/loadFor\(\s*repo\s*,\s*false\s*\)/g)).toHaveLength(1);
    // The background read is the issue monitor ManviOpsPanel used to run, folded into this one path.
    expect(panel.match(/readGitHubContext<GitHubContext>\(\s*repo\s*,\s*\{\s*force:\s*false\s*\}\s*\)/g)).toHaveLength(1);
  });
});

describe("Work's GitHub read goes through the shared owner", () => {
  it("returning to Work within the window reaches the backend zero more times", async () => {
    await loadWork("/repo");
    await loadWork("/repo");
    expect(calls.filter((c) => c === "cmd_github_context")).toHaveLength(1);
  });

  it("two Work loads at once reach the backend once", async () => {
    await Promise.all([loadWork("/repo"), loadWork("/repo")]);
    expect(calls.filter((c) => c === "cmd_github_context")).toHaveLength(1);
  });

  it("a failed GitHub read still shows as a failed source, never an empty one", async () => {
    answer = () => {
      throw new Error("gh exploded");
    };
    const first = await loadWork("/repo");
    const second = await loadWork("/repo");
    for (const projection of [first, second]) {
      expect(projection.sources.github.ok).toBe(false);
      expect(projection.sources.github.detail).toContain("gh exploded");
    }
    expect(calls.filter((c) => c === "cmd_github_context")).toHaveLength(2);
  });
});

describe("stale-while-revalidate on window focus return", () => {
  it("serves the cached clean payload on return after an extended blur and triggers one deduplicated background refresh", async () => {
    let clock = 1_000;
    const target = new EventTarget();
    const stop = invalidateOnReturn(target, { now: () => clock });
    try {
      const firstPayload = { ...clean, owner: "first" };
      const refreshedPayload = { ...clean, owner: "refreshed" };
      let reads = 0;
      let resolveRefresh!: (value: typeof clean) => void;

      const initial = await sharedGitHubContext(
        "/swr",
        async () => {
          reads += 1;
          return firstPayload;
        },
        { now: () => clock },
      );
      expect(initial).toBe(firstPayload);
      expect(reads).toBe(1);

      // Extended blur past GITHUB_CONTEXT_FRESH_MS marks the clean entry stale without wiping it.
      target.dispatchEvent(new Event("blur"));
      clock += Math.max(GITHUB_CONTEXT_RETURN_BLUR_MS, GITHUB_CONTEXT_FRESH_MS) + 500;
      target.dispatchEvent(new Event("focus"));

      const slowRefresh = () => {
        reads += 1;
        return new Promise<typeof clean>((resolve) => {
          resolveRefresh = resolve;
        });
      };

      // Two concurrent callers on return both get the cached clean payload immediately,
      // and only ONE deduplicated background refresh is started.
      const [a, b] = await Promise.all([
        sharedGitHubContext("/swr", slowRefresh, { now: () => clock }),
        sharedGitHubContext("/swr", slowRefresh, { now: () => clock }),
      ]);
      expect(a).toBe(firstPayload);
      expect(b).toBe(firstPayload);
      expect(reads).toBe(2);

      // Once the background refresh completes cleanly, subsequent reads see the refreshed payload.
      resolveRefresh(refreshedPayload);
      await Promise.resolve();
      await Promise.resolve();
      const after = await sharedGitHubContext("/swr", slowRefresh, { now: () => clock });
      expect(after).toBe(refreshedPayload);
      expect(reads).toBe(2);
    } finally {
      stop();
    }
  });

  it("keeps { force: true } synchronous even when a stale entry is cached", async () => {
    let clock = 1_000;
    const target = new EventTarget();
    const stop = invalidateOnReturn(target, { now: () => clock });
    try {
      const firstPayload = { ...clean, owner: "first" };
      const forcedPayload = { ...clean, owner: "forced" };
      await sharedGitHubContext("/swr-force", async () => firstPayload, { now: () => clock });

      target.dispatchEvent(new Event("blur"));
      clock += GITHUB_CONTEXT_FRESH_MS + 1_000;
      target.dispatchEvent(new Event("focus"));

      const forced = await sharedGitHubContext("/swr-force", async () => forcedPayload, {
        force: true,
        now: () => clock,
      });
      expect(forced).toBe(forcedPayload);
    } finally {
      stop();
    }
  });

  it("never caches or serves degraded or rejected payloads from stale-while-revalidate", async () => {
    let clock = 1_000;
    const target = new EventTarget();
    const stop = invalidateOnReturn(target, { now: () => clock });
    try {
      const firstPayload = { ...clean, owner: "first" };
      const partial = { ...clean, releases_error: "rate limited" };
      await sharedGitHubContext("/swr-degraded", async () => firstPayload, { now: () => clock });

      // Mark stale on focus return.
      target.dispatchEvent(new Event("blur"));
      clock += GITHUB_CONTEXT_FRESH_MS + 1_000;
      target.dispatchEvent(new Event("focus"));

      // Background refresh returns a degraded payload -> cached entry is evicted.
      const immediate = await sharedGitHubContext("/swr-degraded", async () => partial, { now: () => clock });
      expect(immediate).toBe(firstPayload);
      await Promise.resolve();
      await Promise.resolve();

      // Next caller must read fresh (not serve degraded or stale data from cache).
      let reads = 0;
      const next = await sharedGitHubContext(
        "/swr-degraded",
        async () => {
          reads += 1;
          return { ...clean, owner: "recovered" };
        },
        { now: () => clock },
      );
      expect(reads).toBe(1);
      expect(next.owner).toBe("recovered");

      // Now test rejected background refresh -> entry is evicted and next caller observes rejection.
      target.dispatchEvent(new Event("blur"));
      clock += GITHUB_CONTEXT_FRESH_MS + 1_000;
      target.dispatchEvent(new Event("focus"));

      const cached = await sharedGitHubContext<typeof clean>(
        "/swr-degraded",
        async () => {
          throw new Error("gh auth expired");
        },
        { now: () => clock },
      );
      expect(cached.owner).toBe("recovered");
      await Promise.resolve();
      await Promise.resolve();

      await expect(
        sharedGitHubContext(
          "/swr-degraded",
          async () => {
            throw new Error("gh auth expired");
          },
          { now: () => clock },
        ),
      ).rejects.toThrow("gh auth expired");
    } finally {
      stop();
    }
  });

  it("ignores brief blurs shorter than GITHUB_CONTEXT_RETURN_BLUR_MS", async () => {
    let clock = 1_000;
    const target = new EventTarget();
    const stop = invalidateOnReturn(target, { now: () => clock });
    try {
      let reads = 0;
      const fetchClean = async () => {
        reads += 1;
        return { ...clean, owner: `read-${reads}` };
      };
      const first = await sharedGitHubContext("/swr-brief", fetchClean, { now: () => clock });
      expect(first.owner).toBe("read-1");
      expect(reads).toBe(1);

      target.dispatchEvent(new Event("blur"));
      clock += GITHUB_CONTEXT_RETURN_BLUR_MS - 1;
      target.dispatchEvent(new Event("focus"));

      const afterBriefBlur = await sharedGitHubContext("/swr-brief", fetchClean, { now: () => clock });
      expect(afterBriefBlur.owner).toBe("read-1");
      expect(reads).toBe(1);
    } finally {
      stop();
    }
  });
});
