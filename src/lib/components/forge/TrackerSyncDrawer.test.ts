import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TrackerSyncDrawer from "./TrackerSyncDrawer.svelte";
import type { IssueSyncLink, OutboxEntry } from "../../workbench/githubSync";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "TrackerSyncDrawer.svelte"), "utf8");

const sampleLinks: IssueSyncLink[] = [
  {
    id: "sync-gh-142",
    revision: 2,
    task_id: "task-142",
    tracker_kind: "github",
    external_key: "acme/waylode #142",
    repo_slug: "acme/waylode",
    issue_number: 142,
    issue_url: "https://github.com/acme/waylode/issues/142",
    outbound_opt_in: false,
    last_seen: {
      title: "Fix OAuth token refresh",
      body: "Original body",
      state: "open",
      labels: ["auth"],
    },
    pending_proposal: {
      observed_at: 1700000000,
      remote: {
        title: "Fix OAuth token refresh",
        body: "Updated body",
        state: "open",
        labels: ["auth", "priority:high"],
      },
      remote_digest: "gh-digest-142",
      changed_fields: ["title", "labels", "body"],
      locked_skipped: ["body"],
      applicable_fields: ["title", "labels"],
      conflicting_fields: [],
      conflicts: {},
    },
    last_dismissed_digest: null,
    created_at: 1700000000,
    updated_at: 1700000001,
  },
  {
    id: "sync-lin-418",
    revision: 1,
    task_id: "task-418",
    tracker_kind: "linear",
    external_key: "ENG-418",
    external_id: "lin-uuid-418",
    repo_slug: "linear/ENG",
    issue_number: 418,
    issue_url: "https://linear.app/acme/issue/ENG-418",
    outbound_opt_in: true,
    last_seen: {
      title: "Persist workspace filter state",
      body: "Details",
      state: "open",
      labels: ["tracker:linear"],
    },
    pending_proposal: {
      observed_at: 1700000100,
      remote: {
        title: "Persist workspace filter state",
        body: "Details",
        state: "closed",
        labels: ["tracker:linear"],
      },
      remote_digest: "lin-digest-418",
      changed_fields: ["state"],
      locked_skipped: [],
      applicable_fields: ["state"],
      conflicting_fields: [],
      conflicts: {},
    },
    last_dismissed_digest: null,
    created_at: 1700000000,
    updated_at: 1700000100,
  },
];

const sampleOutbox: OutboxEntry[] = [
  {
    id: "outbox-jira-89",
    revision: 2,
    sync_id: "sync-jira-89",
    task_id: "task-89",
    tracker_kind: "jira",
    external_key: "CORE-89",
    external_id: "10089",
    site_base_url: "https://acme.atlassian.net",
    op: "update_issue",
    repo_slug: "jira/CORE",
    issue_number: 89,
    state: "conflict",
    confirmed: true,
    outbound_opt_in: true,
    idempotency_key: "jira:CORE-89:1",
    payload_digest: "jira-digest-89abcdef",
    payload: {
      op: "update_issue",
      task_id: "task-89",
      repo_slug: "jira/CORE",
      issue_number: 89,
      fields: ["title", "labels"],
      title: "Audit webhook retry backoff",
      body: "Body",
      state: "open",
      labels: ["priority:high"],
    },
    attempts: 1,
    max_attempts: 3,
    next_attempt_at: 1700000200,
    last_preflight_at: 1700000150,
    delivered_at: null,
    last_error: null,
    conflict: {
      detected_at: 1700000150,
      fields: ["labels"],
      details: {
        Priority: { local: "High", remote: "Critical" },
        Assignee: { local: "@mchen", remote: "Unassigned" },
      },
      remote: {
        title: "Audit webhook retry backoff",
        body: "Body",
        state: "open",
        labels: ["priority:critical"],
      },
    },
    created_at: 1700000000,
    updated_at: 1700000150,
  },
];

describe("TrackerSyncDrawer", () => {
  it("renders nothing when closed", () => {
    const { body } = render(TrackerSyncDrawer, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="tracker-sync-drawer"');
  });

  it("renders header, tabs, tracker filters, inbound proposals, locked badge, conflict diff, and footer", () => {
    const { body } = render(TrackerSyncDrawer, {
      props: {
        isOpen: true,
        initialTab: "inbound",
        initialLinks: sampleLinks,
        initialOutbox: sampleOutbox,
      },
    });

    expect(body).toContain('data-testid="tracker-sync-drawer"');
    expect(body).toContain("Issue Sync");
    expect(body).toContain("Poll all");
    expect(body).toContain("Inbound proposals (2)");
    expect(body).toContain("Outbound queue (1)");
    expect(body).toContain("GitHub");
    expect(body).toContain("Linear");
    expect(body).toContain("Jira");
    expect(body).toContain("acme/waylode #142");
    expect(body).toContain("Fix OAuth token refresh");
    expect(body).toContain("Body locked");
    expect(body).toContain("ENG-418");
    expect(body).toContain("Persist workspace filter state");
    expect(body).toContain("CORE-89");
    expect(body).toContain("Audit webhook retry backoff");
    expect(body).toContain("Local");
    expect(body).toContain("Remote");
    expect(body).toContain("Outbound writes require explicit confirmation");
    expect(body).toContain("Accept all safe proposals");
  });

  it("renders the outbound queue tab with conflict diff and batch deliver CTA", () => {
    const { body } = render(TrackerSyncDrawer, {
      props: {
        isOpen: true,
        initialTab: "outbound",
        initialLinks: sampleLinks,
        initialOutbox: sampleOutbox,
      },
    });

    expect(body).toContain('data-testid="sync-outbox-card"');
    expect(body).toContain("CORE-89");
    expect(body).toContain("Conflict");
    expect(body).toContain("Deliver confirmed (0)");
  });

  it("wires all 12 githubSync client functions", () => {
    for (const fn of [
      "linkGitHubIssue",
      "getGitHubIssueSync",
      "listGitHubIssueSync",
      "pollGitHubIssue",
      "acceptGitHubProposal",
      "dismissGitHubProposal",
      "previewOutboxWrite",
      "enqueueOutboxWrite",
      "deliverOutboxEntry",
      "getOutboxEntry",
      "listOutboxEntries",
      "cancelOutboxEntry",
    ]) {
      expect(source).toContain(fn);
    }
  });
});
