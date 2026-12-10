import { describe, expect, it, vi } from "vitest";
import type { AdaptiveHost } from "../runtime/adaptiveTimer";
import type { IssueSyncLink } from "./githubSync";
import {
  createGitHubSyncPoller,
  isRateLimitError,
  parseGitHubRepoSlug,
} from "./githubSyncPoller";

function sampleLink(overrides: Partial<IssueSyncLink> = {}): IssueSyncLink {
  return {
    id: "sync-1",
    revision: 1,
    task_id: "task-1",
    repo_slug: "acme/waylode",
    issue_number: 142,
    issue_url: "https://github.com/acme/waylode/issues/142",
    outbound_opt_in: false,
    last_seen: { title: "Fix OAuth", body: "Body", state: "open", labels: [] },
    pending_proposal: null,
    last_dismissed_digest: null,
    created_at: 1700000000,
    updated_at: 1700000000,
    ...overrides,
  };
}

function fakeHost(initialHidden = false) {
  let hidden = initialHidden;
  let nextHandle = 1;
  const timers = new Map<number, () => void>();
  const listeners = new Map<string, Set<() => void>>();

  const host: AdaptiveHost = {
    setTimeout(handler) {
      const id = nextHandle++;
      timers.set(id, handler);
      return id;
    },
    clearTimeout(handle) {
      timers.delete(handle as number);
    },
    addEventListener(type, listener) {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type)!.add(listener);
    },
    removeEventListener(type, listener) {
      listeners.get(type)?.delete(listener);
    },
    isHidden: () => hidden,
  };

  return {
    host,
    setHidden(next: boolean) {
      hidden = next;
      for (const fn of listeners.get("visibilitychange") ?? []) fn();
    },
    fireNextTimer() {
      const first = timers.entries().next();
      if (first.done) return false;
      const [id, fn] = first.value;
      timers.delete(id);
      fn();
      return true;
    },
    pendingTimers: () => timers.size,
  };
}

describe("parseGitHubRepoSlug", () => {
  it("parses owner/repo from HTTPS, SSH, issue URLs, identity keys, and bare slugs", () => {
    expect(parseGitHubRepoSlug("acme/waylode")).toBe("acme/waylode");
    expect(parseGitHubRepoSlug("https://github.com/acme/waylode.git")).toBe("acme/waylode");
    expect(parseGitHubRepoSlug("https://github.com/acme/waylode/issues/42")).toBe("acme/waylode");
    expect(parseGitHubRepoSlug("git@github.com:acme/waylode.git")).toBe("acme/waylode");
    expect(parseGitHubRepoSlug("remote:github.com/acme/waylode")).toBe("acme/waylode");
    expect(parseGitHubRepoSlug("https://gitlab.com/acme/waylode")).toBeNull();
    expect(parseGitHubRepoSlug("")).toBeNull();
    expect(parseGitHubRepoSlug(null)).toBeNull();
  });
});

describe("isRateLimitError", () => {
  it("recognizes GitHub primary and secondary rate-limit errors", () => {
    expect(isRateLimitError(new Error("API rate limit exceeded for user"))).toBe(true);
    expect(isRateLimitError("HTTP 429 Too Many Requests")).toBe(true);
    expect(isRateLimitError({ code: "rate_limit", message: "wait" })).toBe(true);
    expect(isRateLimitError(new Error("network timeout"))).toBe(false);
  });
});

describe("createGitHubSyncPoller", () => {
  it("pauses polling while hidden and resumes when visible", async () => {
    let visible = false;
    const fake = fakeHost(true);
    const pollLink = vi.fn(async (link: IssueSyncLink) => ({ ...link, revision: link.revision + 1 }));

    const poller = createGitHubSyncPoller({
      getLinksForRepo: () => [sampleLink()],
      pollLink,
      isVisible: () => visible,
      host: fake.host,
      intervalMs: 1000,
    });

    poller.setTarget({ repoPath: "/repos/waylode", repoSlug: "acme/waylode" });
    poller.start();

    // Hidden: no timer armed and non-forced poll skips
    expect(fake.pendingTimers()).toBe(0);
    const skipped = await poller.pollRepository("/repos/waylode", "acme/waylode");
    expect(skipped.skipped).toBe("hidden");
    expect(pollLink).not.toHaveBeenCalled();

    // Becoming visible triggers a foreground tick and arms the adaptive timer
    visible = true;
    fake.setHidden(false);
    await vi.waitFor(() => expect(pollLink).toHaveBeenCalledTimes(1));
    expect(fake.pendingTimers()).toBe(1);

    // Hiding again cancels the armed timer
    visible = false;
    fake.setHidden(true);
    expect(fake.pendingTimers()).toBe(0);

    poller.dispose();
  });

  it("caps concurrent polls to one active poll per repository", async () => {
    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((resolve) => {
      releaseFirst = resolve;
    });
    const pollLink = vi.fn(async (link: IssueSyncLink) => {
      await firstGate;
      return { ...link, revision: link.revision + 1 };
    });

    const poller = createGitHubSyncPoller({
      getLinksForRepo: () => [sampleLink()],
      pollLink,
      isVisible: () => true,
      host: null,
    });

    const first = poller.pollRepository("/repos/waylode", "acme/waylode");
    const second = await poller.pollRepository("/repos/waylode", "acme/waylode");

    expect(second.skipped).toBe("in_flight");
    expect(pollLink).toHaveBeenCalledTimes(1);

    releaseFirst();
    const firstResult = await first;
    expect(firstResult.skipped).toBeNull();
    expect(firstResult.polled).toBe(1);
    poller.dispose();
  });

  it("applies exponential backoff on rate-limit errors and clears it after recovery", async () => {
    let clock = 1_000_000;
    const rateChanges: Array<number | null> = [];
    const pollLink = vi
      .fn<((link: IssueSyncLink, repoPath: string) => Promise<IssueSyncLink>)>()
      .mockRejectedValueOnce(new Error("HTTP 403 API rate limit exceeded"))
      .mockResolvedValueOnce(sampleLink({ revision: 2 }));

    const poller = createGitHubSyncPoller({
      getLinksForRepo: () => [sampleLink()],
      pollLink,
      onRateLimitChange: (_repo, retryAt) => rateChanges.push(retryAt),
      isVisible: () => true,
      now: () => clock,
      rateLimitBaseMs: 60_000,
      host: null,
    });

    const first = await poller.pollRepository("/repos/waylode", "acme/waylode");
    expect(first.rateLimited).toBe(true);
    expect(first.retryAt).toBe(1_060_000);
    expect(rateChanges).toEqual([1_060_000]);

    // Still inside backoff window -> skipped
    clock = 1_030_000;
    const duringBackoff = await poller.pollRepository("/repos/waylode", "acme/waylode");
    expect(duringBackoff.skipped).toBe("rate_limited");
    expect(pollLink).toHaveBeenCalledTimes(1);

    // After backoff window -> succeeds and clears backoff
    clock = 1_060_001;
    const recovered = await poller.pollRepository("/repos/waylode", "acme/waylode");
    expect(recovered.skipped).toBeNull();
    expect(recovered.polled).toBe(1);
    expect(rateChanges).toEqual([1_060_000, null]);

    poller.dispose();
  });
});
