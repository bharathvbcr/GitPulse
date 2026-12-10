import { beforeEach, describe, expect, it, vi } from "vitest";

const hostRequestMock = vi.fn();
vi.mock("./hostRequest", () => ({
  hostRequest: (...args: unknown[]) => hostRequestMock(...args),
}));

import {
  acceptGitHubProposal,
  cancelOutboxEntry,
  deliverOutboxEntry,
  dismissGitHubProposal,
  enqueueOutboxWrite,
  getGitHubIssueSync,
  getOutboxEntry,
  linkGitHubIssue,
  listGitHubIssueSync,
  listOutboxEntries,
  pollGitHubIssue,
  previewOutboxWrite,
} from "./githubSync";

describe("workbench/githubSync — all 12 multi-tracker sync & outbox IPC wrappers", () => {
  beforeEach(() => {
    hostRequestMock.mockReset();
  });

  it("links GitHub, Linear, and Jira issues with outbound_opt_in and outbox_seed", async () => {
    hostRequestMock.mockResolvedValueOnce({
      item: {
        id: "sync-linear-1",
        revision: 1,
        task_id: "task-linear-1",
        tracker_kind: "linear",
        external_key: "ENG-418",
        external_id: "uuid-418",
        repo_slug: "linear/ENG",
        issue_number: 418,
        outbound_opt_in: false,
      },
    });

    const linked = await linkGitHubIssue({
      id: "sync-linear-1",
      request_id: "req-1",
      task_id: "task-linear-1",
      tracker_kind: "linear",
      external_key: "ENG-418",
      external_id: "uuid-418",
      outbox_seed: { op: "update_issue", confirmed: false },
      outbound_opt_in: false,
    });

    expect(linked.tracker_kind).toBe("linear");
    expect(linked.external_key).toBe("ENG-418");
    expect(hostRequestMock).toHaveBeenLastCalledWith("github_sync.link", {
      id: "sync-linear-1",
      request_id: "req-1",
      expected_revision: 0,
      task_id: "task-linear-1",
      tracker_kind: "linear",
      external_key: "ENG-418",
      external_id: "uuid-418",
      outbox_seed: { op: "update_issue", confirmed: false },
      outbound_opt_in: false,
    });
  });

  it("supports get, list (with tracker_kind filter), poll, accept, and dismiss", async () => {
    hostRequestMock.mockResolvedValueOnce({ item: { id: "s1", task_id: "t1" } });
    const got = await getGitHubIssueSync({ task_id: "t1" });
    expect(got.id).toBe("s1");
    expect(hostRequestMock).toHaveBeenLastCalledWith("github_sync.get", { task_id: "t1" });

    hostRequestMock.mockResolvedValueOnce({ items: [{ id: "s1" }], total: 1, has_more: false, next_cursor: null });
    const page = await listGitHubIssueSync({ only_pending: true, tracker_kind: "jira", limit: 25 });
    expect(page.total).toBe(1);
    expect(hostRequestMock).toHaveBeenLastCalledWith("github_sync.list", {
      limit: 25,
      only_pending: true,
      tracker_kind: "jira",
    });

    hostRequestMock.mockResolvedValueOnce({ item: { id: "s1", pending_proposal: null } });
    await pollGitHubIssue({ id: "s1", request_id: "req-poll" });
    expect(hostRequestMock).toHaveBeenLastCalledWith("github_sync.poll", {
      id: "s1",
      request_id: "req-poll",
    });

    hostRequestMock.mockResolvedValueOnce({ item: { id: "s1", revision: 2 } });
    await acceptGitHubProposal({ id: "s1", expected_revision: 1, fields: ["title", "labels"], request_id: "req-acc" });
    expect(hostRequestMock).toHaveBeenLastCalledWith("github_sync.accept", {
      id: "s1",
      request_id: "req-acc",
      expected_revision: 1,
      fields: ["title", "labels"],
    });

    hostRequestMock.mockResolvedValueOnce({ item: { id: "s1", revision: 3 } });
    await dismissGitHubProposal({ id: "s1", expected_revision: 2, request_id: "req-dis" });
    expect(hostRequestMock).toHaveBeenLastCalledWith("github_sync.dismiss", {
      id: "s1",
      request_id: "req-dis",
      expected_revision: 2,
    });
  });

  it("enforces explicit opt-in and confirmation digest on enqueueOutboxWrite", async () => {
    await expect(
      enqueueOutboxWrite({
        task_id: "t1",
        op: "update_issue",
        outbound_opt_in: false,
        confirmed: true,
        confirm_payload_digest: "abc",
        idempotency_key: "k1",
      }),
    ).rejects.toThrow(/explicit opt-in/i);

    await expect(
      enqueueOutboxWrite({
        task_id: "t1",
        op: "update_issue",
        outbound_opt_in: true,
        confirmed: false,
        confirm_payload_digest: "abc",
        idempotency_key: "k1",
      }),
    ).rejects.toThrow(/explicit confirmation/i);

    await expect(
      enqueueOutboxWrite({
        task_id: "t1",
        op: "update_issue",
        outbound_opt_in: true,
        confirmed: true,
        confirm_payload_digest: "   ",
        idempotency_key: "k1",
      }),
    ).rejects.toThrow(/payload digest/i);
  });

  it("supports preview, enqueue, deliver, get, list (with tracker_kind), and cancel on outbox", async () => {
    hostRequestMock.mockResolvedValueOnce({
      preview: {
        sync_id: "s1",
        tracker_kind: "jira",
        external_key: "CORE-89",
        op: "update_issue",
        repo_slug: "jira/CORE",
        issue_number: 89,
        outbound_opt_in: true,
        can_enqueue: true,
        payload_digest: "digest-123",
        conflicts: {},
      },
    });
    const preview = await previewOutboxWrite({ task_id: "t1", op: "update_issue" });
    expect(preview.payload_digest).toBe("digest-123");
    expect(hostRequestMock).toHaveBeenLastCalledWith("outbox.preview", {
      task_id: "t1",
      op: "update_issue",
    });

    hostRequestMock.mockResolvedValueOnce({ item: { id: "o1", state: "pending" } });
    const enqueued = await enqueueOutboxWrite({
      id: "o1",
      request_id: "req-enq",
      task_id: "t1",
      op: "update_issue",
      outbound_opt_in: true,
      confirmed: true,
      confirm_payload_digest: "digest-123",
      idempotency_key: "idem-1",
    });
    expect(enqueued.id).toBe("o1");
    expect(hostRequestMock).toHaveBeenLastCalledWith("outbox.enqueue", {
      id: "o1",
      request_id: "req-enq",
      expected_revision: 0,
      task_id: "t1",
      op: "update_issue",
      outbound_opt_in: true,
      confirmed: true,
      confirm_payload_digest: "digest-123",
      idempotency_key: "idem-1",
    });

    hostRequestMock.mockResolvedValueOnce({ item: { id: "o1", state: "delivered" } });
    await deliverOutboxEntry({ id: "o1", request_id: "req-del" });
    expect(hostRequestMock).toHaveBeenLastCalledWith("outbox.deliver", {
      id: "o1",
      request_id: "req-del",
    });

    hostRequestMock.mockResolvedValueOnce({ item: { id: "o1", state: "delivered" } });
    await getOutboxEntry("o1");
    expect(hostRequestMock).toHaveBeenLastCalledWith("outbox.get", { id: "o1" });

    hostRequestMock.mockResolvedValueOnce({ items: [{ id: "o1" }], total: 1, has_more: false, next_cursor: null });
    const outboxPage = await listOutboxEntries({ tracker_kind: "linear", state: "conflict" });
    expect(outboxPage.items).toHaveLength(1);
    expect(hostRequestMock).toHaveBeenLastCalledWith("outbox.list", {
      tracker_kind: "linear",
      state: "conflict",
    });

    hostRequestMock.mockResolvedValueOnce({ item: { id: "o1", state: "cancelled" } });
    await cancelOutboxEntry({ id: "o1", expected_revision: 2, reason: "Cancelled", request_id: "req-can" });
    expect(hostRequestMock).toHaveBeenLastCalledWith("outbox.cancel", {
      id: "o1",
      request_id: "req-can",
      expected_revision: 2,
      reason: "Cancelled",
    });
  });
});
