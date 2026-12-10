import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { WorkbenchError } from "./client";
import type { IssueSyncLink, OutboxEntry, OutboxPreview } from "./githubSync";
import {
  activeOutboxEntries,
  attentionOutboxEntries,
  createGitHubSyncStore,
  startupSweptOutboxCount,
  syncAttentionCount,
} from "./githubSyncStore";

function sampleLink(overrides: Partial<IssueSyncLink> = {}): IssueSyncLink {
  return {
    id: "sync-1",
    revision: 1,
    task_id: "task-1",
    repo_slug: "acme/widgets",
    issue_number: 42,
    issue_url: "https://github.com/acme/widgets/issues/42",
    outbound_opt_in: false,
    last_seen: {
      title: "Original",
      body: "Original body",
      state: "open",
      labels: ["bug"],
      updated_at: "2026-11-14T09:00:00Z",
    },
    pending_proposal: null,
    last_dismissed_digest: null,
    created_at: 1700000000,
    updated_at: 1700000000,
    ...overrides,
  };
}

function sampleOutbox(overrides: Partial<OutboxEntry> = {}): OutboxEntry {
  return {
    id: "ob-1",
    revision: 1,
    sync_id: null,
    task_id: "task-1",
    op: "create_issue",
    repo_slug: "acme/widgets",
    issue_number: null,
    state: "pending",
    confirmed: true,
    outbound_opt_in: true,
    idempotency_key: "task-task-1-r1-create",
    payload_digest: "sha256digest1234",
    payload: {
      op: "create_issue",
      task_id: "task-1",
      repo_slug: "acme/widgets",
      issue_number: null,
      fields: ["title", "body", "state", "labels"],
      title: "Fix watcher",
      body: "Details",
      state: "open",
      labels: ["bug"],
    },
    attempts: 0,
    max_attempts: 5,
    next_attempt_at: 1700000000,
    last_preflight_at: null,
    delivered_at: null,
    last_error: null,
    conflict: null,
    created_at: 1700000000,
    updated_at: 1700000000,
    ...overrides,
  };
}

describe("githubSyncStore", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("surfaces startup-swept outcome_unknown entries immediately on start", async () => {
    const swept = sampleOutbox({
      id: "ob-swept",
      state: "outcome_unknown",
      last_error: "process restarted during delivery",
    });
    const delivered = sampleOutbox({ id: "ob-done", state: "delivered", issue_number: 77 });
    const pendingLink = sampleLink({
      pending_proposal: {
        observed_at: 1700000100,
        remote: { title: "Remote title", body: "Remote body", state: "open", labels: ["bug"] },
        remote_digest: "abc123",
        changed_fields: ["title"],
        locked_skipped: [],
        applicable_fields: ["title"],
        conflicting_fields: [],
        conflicts: {},
      },
    });

    const listLinks = vi.fn(async (filter?: { only_pending?: boolean }) => ({
      items: filter?.only_pending ? [pendingLink] : [pendingLink],
      total: 1,
      has_more: false,
      next_cursor: null,
    }));
    const listOutbox = vi.fn(async () => ({
      items: [swept, delivered],
      total: 2,
      has_more: false,
      next_cursor: null,
    }));

    const store = createGitHubSyncStore({
      listLinks,
      listOutbox,
      isTauriEnv: () => false,
      isOnScreen: () => true,
    });

    const stop = store.start({ resolveRepoPath: () => "/repos/widgets", pollIntervalMs: 60_000 });
    await vi.advanceTimersByTimeAsync(0);

    const state = get(store);
    expect(state.pendingLinks).toHaveLength(1);
    expect(activeOutboxEntries(state.outbox)).toHaveLength(1);
    expect(attentionOutboxEntries(state.outbox)).toHaveLength(1);
    expect(startupSweptOutboxCount(state.outbox)).toBe(1);
    expect(syncAttentionCount(state)).toBe(2);
    expect(listLinks).toHaveBeenCalledWith(expect.objectContaining({ only_pending: true }));

    stop();
  });

  it("pauses periodic polling when window is hidden and resumes when visible", async () => {
    let onScreen = true;
    const link = sampleLink();
    const pollIssue = vi.fn(async () => ({ ...link, revision: 2 }));
    const listLinks = vi.fn(async (filter?: { only_pending?: boolean }) => ({
      items: filter?.only_pending ? [] : [link],
      total: filter?.only_pending ? 0 : 1,
      has_more: false,
      next_cursor: null,
    }));
    const listOutbox = vi.fn(async () => ({
      items: [],
      total: 0,
      has_more: false,
      next_cursor: null,
    }));

    let foregroundHandler: (() => void) | null = null;
    const bindForeground = vi.fn((_doc: Document, _win: Window | null, cb: () => void) => {
      foregroundHandler = cb;
      return () => { foregroundHandler = null; };
    });

    // Provide minimal document stub so bindForeground is wired in Node vitest env
    const hadDoc = typeof globalThis.document !== "undefined";
    if (!hadDoc) {
      (globalThis as unknown as { document: Document }).document = {} as Document;
    }

    try {
      const store = createGitHubSyncStore({
        listLinks,
        listOutbox,
        pollIssue,
        isTauriEnv: () => false,
        isOnScreen: () => onScreen,
        bindForeground,
      });

      const stop = store.start({
        resolveRepoPath: () => "/repos/widgets",
        pollIntervalMs: 10_000,
      });

      // Flush initial refresh
      await vi.advanceTimersByTimeAsync(0);
      expect(pollIssue).toHaveBeenCalledTimes(0);

      // Advance 10s while visible -> 1 poll
      await vi.advanceTimersByTimeAsync(10_000);
      expect(pollIssue).toHaveBeenCalledTimes(1);

      // Hide window -> polling pauses
      onScreen = false;
      foregroundHandler?.();
      await vi.advanceTimersByTimeAsync(30_000);
      expect(pollIssue).toHaveBeenCalledTimes(1);

      // Return to foreground -> polling resumes
      onScreen = true;
      foregroundHandler?.();
      await vi.advanceTimersByTimeAsync(10_000);
      expect(pollIssue).toHaveBeenCalledTimes(2);

      stop();
    } finally {
      if (!hadDoc) {
        delete (globalThis as unknown as { document?: Document }).document;
      }
    }
  });

  it("caps concurrent poll calls and supports accept, dismiss, opt-in toggle, deliver, and cancel", async () => {
    const links = Array.from({ length: 6 }, (_, i) =>
      sampleLink({ id: `sync-${i + 1}`, task_id: `task-${i + 1}`, issue_number: i + 1 }),
    );
    let inFlight = 0;
    let maxInFlight = 0;

    const pollIssue = vi.fn(async (input: { id?: string }) => {
      inFlight += 1;
      maxInFlight = Math.max(maxInFlight, inFlight);
      await new Promise((resolve) => setTimeout(resolve, 20));
      inFlight -= 1;
      return links.find((l) => l.id === input.id)!;
    });

    const acceptProposal = vi.fn(async (input: { id: string }) =>
      sampleLink({ id: input.id, revision: 2, pending_proposal: null }),
    );
    const dismissProposal = vi.fn(async (input: { id: string }) =>
      sampleLink({ id: input.id, revision: 3, pending_proposal: null, last_dismissed_digest: "d1" }),
    );
    const linkIssue = vi.fn(async (input: { id?: string; outbound_opt_in?: boolean }) =>
      sampleLink({ id: input.id ?? "sync-1", revision: 4, outbound_opt_in: Boolean(input.outbound_opt_in) }),
    );
    const deliverOutbox = vi.fn(async (input: { id: string }) =>
      sampleOutbox({ id: input.id, revision: 2, state: "delivered", issue_number: 99 }),
    );
    const cancelOutbox = vi.fn(async (input: { id: string }) =>
      sampleOutbox({ id: input.id, revision: 2, state: "cancelled" }),
    );
    const enqueueOutbox = vi.fn(async () => sampleOutbox({ id: "ob-new", state: "pending" }));
    const previewOutbox = vi.fn(async (): Promise<OutboxPreview> => ({
      sync_id: "sync-1",
      op: "update_issue",
      repo_slug: "acme/widgets",
      issue_number: 1,
      outbound_opt_in: true,
      can_enqueue: true,
      payload: sampleOutbox().payload,
      payload_digest: "digest-xyz",
      conflicts: {},
    }));

    const store = createGitHubSyncStore({
      listLinks: vi.fn(async (filter?: { only_pending?: boolean }) => ({
        items: filter?.only_pending ? [] : links,
        total: filter?.only_pending ? 0 : links.length,
        has_more: false,
        next_cursor: null,
      })),
      listOutbox: vi.fn(async () => ({
        items: [sampleOutbox({ id: "ob-1", state: "outcome_unknown" })],
        total: 1,
        has_more: false,
        next_cursor: null,
      })),
      pollIssue,
      acceptProposal,
      dismissProposal,
      linkIssue,
      previewOutbox,
      enqueueOutbox,
      deliverOutbox,
      cancelOutbox,
      isTauriEnv: () => false,
      isOnScreen: () => true,
    });

    const stop = store.start({
      resolveRepoPath: () => "/repos/widgets",
      pollIntervalMs: 60_000,
      maxPollConcurrency: 2,
    });
    await vi.advanceTimersByTimeAsync(0);

    const pollPromise = store.pollAll();
    await vi.advanceTimersByTimeAsync(100);
    await pollPromise;
    expect(pollIssue).toHaveBeenCalledTimes(6);
    expect(maxInFlight).toBeLessThanOrEqual(2);

    const toggled = await store.setOutboundOptIn(links[0], true);
    expect(toggled.outbound_opt_in).toBe(true);

    await store.acceptProposal(links[0]);
    expect(acceptProposal).toHaveBeenCalledWith(expect.objectContaining({ id: "sync-1" }));

    await store.dismissProposal(links[0]);
    expect(dismissProposal).toHaveBeenCalledWith(expect.objectContaining({ id: "sync-1" }));

    const delivered = await store.deliverEntry("ob-1", "/repos/widgets");
    expect(delivered.state).toBe("delivered");

    const cancelled = await store.cancelEntry(sampleOutbox({ id: "ob-2" }), "user cancelled");
    expect(cancelled.state).toBe("cancelled");

    // Enforces opt-in and confirmation before enqueueing
    await expect(
      store.enqueueAndDeliver({
        task_id: "task-1",
        op: "create_issue",
        repo_slug: "acme/widgets",
        repo_path: "/repos/widgets",
        outbound_opt_in: false,
        confirmed: true,
        confirm_payload_digest: "digest-xyz",
        idempotency_key: "key-12345678",
      }),
    ).rejects.toThrow(WorkbenchError);

    stop();
  });
});
