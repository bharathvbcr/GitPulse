import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import { createGitHubSyncStore } from "./githubSyncStore";
import type { IssueSyncLink, OutboxEntry, OutboxPreview } from "../workbench/githubSync";

function makeLink(id: string, issueNumber: number, withProposal = true): IssueSyncLink {
  return {
    id,
    revision: 2,
    task_id: `task-${issueNumber}`,
    repo_slug: "acme/waylode",
    issue_number: issueNumber,
    issue_url: `https://github.com/acme/waylode/issues/${issueNumber}`,
    outbound_opt_in: false,
    last_seen: { title: `Issue ${issueNumber}`, body: "Old body", state: "open", labels: [] },
    pending_proposal: withProposal
      ? {
          observed_at: 1700000100,
          remote: {
            title: `Issue ${issueNumber} updated`,
            body: "New body",
            state: "closed",
            labels: ["priority:high"],
          },
          remote_digest: `digest-${issueNumber}`,
          changed_fields: ["state", "labels"],
          locked_skipped: ["body"],
          applicable_fields: ["state", "labels"],
          conflicting_fields: [],
          conflicts: {},
        }
      : null,
    last_dismissed_digest: null,
    created_at: 1700000000,
    updated_at: 1700000100,
  };
}

function makeOutbox(id: string, state: OutboxEntry["state"], issueNumber: number | null = 129): OutboxEntry {
  return {
    id,
    revision: 1,
    sync_id: issueNumber ? `sync-${issueNumber}` : null,
    task_id: `task-${issueNumber ?? "new"}`,
    op: issueNumber ? "update_issue" : "create_issue",
    repo_slug: "acme/waylode",
    issue_number: issueNumber,
    state,
    confirmed: true,
    outbound_opt_in: true,
    idempotency_key: `idem-${id}`,
    payload_digest: `sha256-${id}`,
    payload: {
      op: issueNumber ? "update_issue" : "create_issue",
      task_id: `task-${issueNumber ?? "new"}`,
      repo_slug: "acme/waylode",
      issue_number: issueNumber,
      fields: ["title", "body"],
      title: `Outbox ${id}`,
      body: "Updated details",
      state: "open",
      labels: ["cli"],
    },
    attempts: state === "pending" ? 0 : 1,
    max_attempts: 5,
    next_attempt_at: 1700000000,
    last_preflight_at: null,
    delivered_at: null,
    last_error: state === "failed" ? "gh exited with 1" : null,
    conflict:
      state === "conflict"
        ? {
            detected_at: 1700000100,
            fields: ["title"],
            details: {},
            remote: { title: "Remote changed", body: "", state: "open", labels: [] },
          }
        : null,
    created_at: 1700000000,
    updated_at: 1700000100,
  };
}

describe("githubSyncStore", () => {
  it("caches links and outbox entries by id, task, and repository and reacts to workbench changes", async () => {
    let onWorkbenchChanged: (() => void) | null = null;
    const links = [makeLink("sync-142", 142, true), makeLink("sync-138", 138, false)];
    const outbox = [makeOutbox("ob-1", "pending", 142), makeOutbox("ob-2", "conflict", 129)];

    const listLinks = vi.fn(async () => ({ items: [...links], total: links.length, has_more: false, next_cursor: null }));
    const listOutbox = vi.fn(async () => ({ items: [...outbox], total: outbox.length, has_more: false, next_cursor: null }));

    const store = createGitHubSyncStore({
      listLinks,
      listOutbox,
      subscribeChanges: (sub) => {
        onWorkbenchChanged = sub.changed;
        return () => {
          onWorkbenchChanged = null;
        };
      },
      isVisible: () => true,
    });

    const release = store.retainWatch();
    await vi.waitFor(() => expect(get(store).lastRefreshedAt).not.toBeNull());

    const state = get(store);
    expect(state.linksByTaskId["task-142"]?.issue_number).toBe(142);
    expect(state.linksByRepo["acme/waylode"]).toHaveLength(2);
    expect(state.outboxByTaskId["task-129"]?.[0]?.state).toBe("conflict");
    expect(get(store.pendingProposals)).toHaveLength(1);
    expect(get(store.outboxConflicts)).toHaveLength(1);
    expect(get(store.attentionCount)).toBe(2);

    // Workbench change triggers coalesced refresh
    links.push(makeLink("sync-150", 150, true));
    onWorkbenchChanged?.();
    await vi.waitFor(() => expect(get(store).links).toHaveLength(3));

    release();
    expect(onWorkbenchChanged).toBeNull();
  });

  it("accepts and dismisses inbound proposals in batch", async () => {
    const link1 = makeLink("sync-142", 142, true);
    const link2 = makeLink("sync-138", 138, true);

    const acceptProposal = vi.fn(async ({ id }: { id: string }) => {
      const src = id === link1.id ? link1 : link2;
      return { ...src, revision: src.revision + 1, pending_proposal: null };
    });
    const dismissProposal = vi.fn(async ({ id }: { id: string }) => ({
      ...link2,
      id,
      revision: link2.revision + 1,
      pending_proposal: null,
      last_dismissed_digest: "digest-138",
    }));

    const store = createGitHubSyncStore({
      listLinks: async () => ({ items: [link1, link2], total: 2, has_more: false, next_cursor: null }),
      listOutbox: async () => ({ items: [], total: 0, has_more: false, next_cursor: null }),
      acceptProposal,
      dismissProposal,
      isVisible: () => true,
    });

    await store.refresh();
    const accepted = await store.acceptProposalsBatch([link1, link2]);
    expect(accepted).toEqual({ succeeded: 2, failed: [] });
    expect(acceptProposal).toHaveBeenCalledTimes(2);
    expect(get(store.pendingProposals)).toHaveLength(0);

    const dismissed = await store.dismissProposalsBatch([link2]);
    expect(dismissed.succeeded).toBe(1);
    expect(dismissProposal).toHaveBeenCalledTimes(1);
  });

  it("previews, confirms, delivers sequentially, and cancels outbound entries", async () => {
    const ob1 = makeOutbox("ob-1", "pending", 142);
    const ob2 = makeOutbox("ob-2", "pending", 138);
    const deliveredOrder: string[] = [];

    const preview: OutboxPreview = {
      sync_id: "sync-142",
      op: "update_issue",
      repo_slug: "acme/waylode",
      issue_number: 142,
      outbound_opt_in: true,
      can_enqueue: true,
      payload: ob1.payload,
      payload_digest: "sha256-preview",
      conflicts: {},
    };

    const store = createGitHubSyncStore({
      listLinks: async () => ({ items: [], total: 0, has_more: false, next_cursor: null }),
      listOutbox: async () => ({ items: [ob1, ob2], total: 2, has_more: false, next_cursor: null }),
      previewOutbox: vi.fn(async () => preview),
      enqueueOutbox: vi.fn(async () => ob1),
      deliverOutbox: vi.fn(async ({ id }: { id: string }) => {
        deliveredOrder.push(id);
        const src = id === "ob-1" ? ob1 : ob2;
        return { ...src, revision: src.revision + 1, state: "delivered" as const };
      }),
      cancelOutbox: vi.fn(async ({ id }: { id: string }) => ({
        ...ob2,
        id,
        revision: ob2.revision + 1,
        state: "cancelled" as const,
      })),
      isVisible: () => true,
    });

    const p = await store.previewWrite({ task_id: "task-142", op: "update_issue", repo_slug: "acme/waylode" });
    expect(p.payload_digest).toBe("sha256-preview");

    await store.confirmAndEnqueue({
      task_id: "task-142",
      op: "update_issue",
      repo_slug: "acme/waylode",
      outbound_opt_in: true,
      confirmed: true,
      confirm_payload_digest: p.payload_digest,
      idempotency_key: "idem-1",
    });

    await store.refresh();
    const result = await store.deliverEntriesSequential([ob1, ob2], () => "/repos/waylode");
    expect(result).toEqual({ succeeded: 2, failed: [] });
    expect(deliveredOrder).toEqual(["ob-1", "ob-2"]);
    expect(get(store).deliveryProgress).toBeNull();

    const cancelled = await store.cancelEntry(ob2, "no longer needed");
    expect(cancelled.state).toBe("cancelled");
  });
});
