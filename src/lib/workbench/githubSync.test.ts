import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "../ipc/invoke";
import { WorkbenchError } from "./client";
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
import { checkTasksReadiness, getTaskReadiness } from "./readiness";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
const native = vi.mocked(invoke);

beforeEach(() => native.mockReset());

describe("readiness", () => {
  it("queries single-task readiness via items.readiness and rejects malformed replies", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        item: {
          id: "t-single",
          ready: false,
          ready_with_subtasks: false,
          readiness_reason: "blocked_by_tasks",
          blocked_by: [{ id: "t-0", title: "Root blocker", status: "ready" }],
          blocking: [],
          open_subtasks: [],
          open_subtask_count: 0,
          total_subtask_count: 0,
        },
      }),
    );

    const single = await getTaskReadiness("t-single");
    expect(native).toHaveBeenCalledWith("cmd_workbench_request", {
      method: "items.readiness",
      input: JSON.stringify({ id: "t-single" }),
    });
    expect(single.ready).toBe(false);
    expect(single.blocked_by).toEqual([{ id: "t-0", title: "Root blocker", status: "ready" }]);

    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: null }));
    await expect(getTaskReadiness("t-single")).rejects.toThrow(WorkbenchError);
  });

  it("chunks batches above 100 and fails closed on missing or truncated entries", async () => {
    const ids = Array.from({ length: 105 }, (_, i) => `t-${i}`);
    native
      .mockResolvedValueOnce(
        JSON.stringify({
          ok: true,
          items: ids.slice(0, 99).map((id) => ({
            id,
            ready: true,
            ready_with_subtasks: true,
            readiness_reason: "ready",
            blocked_by: [],
            blocking: [],
            open_subtasks: [],
            open_subtask_count: 0,
            total_subtask_count: 0,
          })),
          truncated: true,
        }),
      )
      .mockResolvedValueOnce(
        JSON.stringify({
          ok: true,
          items: ids.slice(100).map((id) => ({
            id,
            ready: false,
            ready_with_subtasks: false,
            readiness_reason: "blocked_by_tasks",
            blocked_by: [{ id: "t-0", title: "Root blocker", status: "ready" }],
            blocking: [],
            open_subtasks: [],
            open_subtask_count: 0,
            total_subtask_count: 0,
          })),
          truncated: false,
        }),
      );

    const map = await checkTasksReadiness(ids);
    expect(native).toHaveBeenCalledTimes(2);
    expect(map.get("t-0")).toMatchObject({ ok: true, readiness: { ready: true } });
    expect(map.get("t-99")).toEqual({ ok: false, error: "readiness batch response was truncated" });
    expect(map.get("t-104")).toMatchObject({
      ok: true,
      readiness: { ready: false, blocked_by: [{ id: "t-0", title: "Root blocker", status: "ready" }] },
    });
  });
});

describe("githubSync & outbox", () => {
  it("polls inbound changes and accepts or dismisses proposals", async () => {
    const proposal = {
      id: "sync-1",
      revision: 2,
      task_id: "task-1",
      repo_slug: "acme/widgets",
      issue_number: 42,
      issue_url: "https://github.com/acme/widgets/issues/42",
      outbound_opt_in: false,
      last_seen: { title: "Local", body: "Local body", state: "open", labels: [] },
      pending_proposal: {
        observed_at: 1700000010,
        remote: { title: "Remote", body: "Updated", state: "open", labels: ["bug"] },
        remote_digest: "deadbeef",
        changed_fields: ["title", "body", "labels"],
        locked_skipped: ["title"],
        applicable_fields: ["body", "labels"],
        conflicting_fields: [],
        conflicts: {},
      },
      last_dismissed_digest: null,
      created_at: 1700000000,
      updated_at: 1700000010,
    };
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: proposal }));
    const polled = await pollGitHubIssue({
      id: "sync-1",
      repo_path: "/repos/widgets",
      request_id: "poll-1",
    });
    expect(polled.pending_proposal?.locked_skipped).toEqual(["title"]);

    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...proposal, revision: 3, pending_proposal: null } }),
    );
    const accepted = await acceptGitHubProposal({
      id: "sync-1",
      request_id: "acc-1",
      expected_revision: 2,
      fields: ["body", "labels"],
    });
    expect(accepted.revision).toBe(3);

    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, item: { ...proposal, revision: 4, pending_proposal: null, last_dismissed_digest: "deadbeef" } }),
    );
    const dismissed = await dismissGitHubProposal({
      id: "sync-1",
      request_id: "dis-1",
      expected_revision: 3,
    });
    expect(dismissed.last_dismissed_digest).toBe("deadbeef");
  });

  it("refuses un-opted-in or unconfirmed outbox writes client-side before sending", async () => {
    await expect(
      enqueueOutboxWrite({
        task_id: "task-1",
        op: "create_issue",
        repo_slug: "acme/widgets",
        outbound_opt_in: false,
        confirmed: true,
        confirm_payload_digest: "abc123",
        idempotency_key: "task1-create-1",
      }),
    ).rejects.toMatchObject<Partial<WorkbenchError>>({ code: "outbound_disabled" });

    await expect(
      enqueueOutboxWrite({
        task_id: "task-1",
        op: "create_issue",
        repo_slug: "acme/widgets",
        outbound_opt_in: true,
        confirmed: false,
        confirm_payload_digest: "abc123",
        idempotency_key: "task1-create-1",
      }),
    ).rejects.toMatchObject<Partial<WorkbenchError>>({ code: "confirmation_required" });

    expect(native).not.toHaveBeenCalled();
  });

  it("previews, confirms, enqueues, and delivers through outbox.deliver", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        preview: {
          sync_id: null,
          op: "create_issue",
          repo_slug: "acme/widgets",
          issue_number: null,
          outbound_opt_in: true,
          can_enqueue: true,
          payload: {
            op: "create_issue",
            task_id: "task-1",
            repo_slug: "acme/widgets",
            issue_number: null,
            fields: ["title", "body", "state", "labels"],
            title: "Ship queue",
            body: "Details",
            state: "open",
            labels: ["queue"],
          },
          payload_digest: "sha256digest",
          conflicts: {},
        },
      }),
    );
    const preview = await previewOutboxWrite({
      task_id: "task-1",
      op: "create_issue",
      repo_slug: "acme/widgets",
    });
    expect(preview.payload_digest).toBe("sha256digest");

    const enqueuedEntry = {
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
      idempotency_key: "task1-create-1",
      payload_digest: "sha256digest",
      payload: preview.payload,
      attempts: 0,
      max_attempts: 5,
      next_attempt_at: 1700000000,
      last_preflight_at: null,
      delivered_at: null,
      last_error: null,
      conflict: null,
      created_at: 1700000000,
      updated_at: 1700000000,
    };
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: enqueuedEntry }));
    const enqueued = await enqueueOutboxWrite({
      id: "ob-1",
      request_id: "enq-1",
      task_id: "task-1",
      op: "create_issue",
      repo_slug: "acme/widgets",
      outbound_opt_in: true,
      confirmed: true,
      confirm_payload_digest: preview.payload_digest,
      idempotency_key: "task1-create-1",
    });
    expect(enqueued.state).toBe("pending");

    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
        item: { ...enqueuedEntry, revision: 3, state: "delivered", issue_number: 77 },
      }),
    );
    const delivered = await deliverOutboxEntry({
      id: "ob-1",
      repo_path: "/repos/widgets",
      request_id: "del-1",
    });
    expect(delivered.state).toBe("delivered");
    expect(delivered.issue_number).toBe(77);
  });
});

describe("multi-tracker sync & outbox IPC wrappers", () => {
  it("links Linear and Jira issues with tracker metadata and outbox_seed", async () => {
    native.mockResolvedValueOnce(
      JSON.stringify({
        ok: true,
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
      }),
    );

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
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "github_sync.link",
      input: JSON.stringify({
        id: "sync-linear-1",
        request_id: "req-1",
        expected_revision: 0,
        task_id: "task-linear-1",
        tracker_kind: "linear",
        external_key: "ENG-418",
        external_id: "uuid-418",
        outbox_seed: { op: "update_issue", confirmed: false },
        outbound_opt_in: false,
      }),
    });
  });

  it("supports get, list with tracker_kind filter, and poll without repo_path", async () => {
    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { id: "s1", task_id: "t1" } }));
    const got = await getGitHubIssueSync({ task_id: "t1" });
    expect(got.id).toBe("s1");
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "github_sync.get",
      input: JSON.stringify({ task_id: "t1" }),
    });

    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, items: [{ id: "s1" }], total: 1, has_more: false, next_cursor: null }),
    );
    const page = await listGitHubIssueSync({ only_pending: true, tracker_kind: "jira", limit: 25 });
    expect(page.total).toBe(1);
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "github_sync.list",
      input: JSON.stringify({ limit: 25, only_pending: true, tracker_kind: "jira" }),
    });

    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { id: "s1", pending_proposal: null } }));
    await pollGitHubIssue({ id: "s1", request_id: "req-poll" });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "github_sync.poll",
      input: JSON.stringify({ id: "s1", request_id: "req-poll" }),
    });
  });

  it("rejects blank confirm_payload_digest client-side and supports outbox get, list, deliver, and cancel", async () => {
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
    expect(native).not.toHaveBeenCalled();

    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { id: "o1", state: "delivered" } }));
    await deliverOutboxEntry({ id: "o1", request_id: "req-del" });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "outbox.deliver",
      input: JSON.stringify({ id: "o1", request_id: "req-del" }),
    });

    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { id: "o1", state: "delivered" } }));
    await getOutboxEntry("o1");
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "outbox.get",
      input: JSON.stringify({ id: "o1" }),
    });

    native.mockResolvedValueOnce(
      JSON.stringify({ ok: true, items: [{ id: "o1" }], total: 1, has_more: false, next_cursor: null }),
    );
    const outboxPage = await listOutboxEntries({ tracker_kind: "linear", state: "conflict" });
    expect(outboxPage.items).toHaveLength(1);
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "outbox.list",
      input: JSON.stringify({ state: "conflict", tracker_kind: "linear" }),
    });

    native.mockResolvedValueOnce(JSON.stringify({ ok: true, item: { id: "o1", state: "cancelled" } }));
    await cancelOutboxEntry({ id: "o1", expected_revision: 2, reason: "Cancelled", request_id: "req-can" });
    expect(native).toHaveBeenLastCalledWith("cmd_workbench_request", {
      method: "outbox.cancel",
      input: JSON.stringify({
        id: "o1",
        request_id: "req-can",
        expected_revision: 2,
        reason: "Cancelled",
      }),
    });
  });
});
