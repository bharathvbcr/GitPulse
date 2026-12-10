import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ConnectedSourcesStrip from "./ConnectedSourcesStrip.svelte";
import TaskSourceDrawer from "./TaskSourceDrawer.svelte";
import type { TaskSourceStatus } from "../../taskSource/client";

const sampleSources: TaskSourceStatus[] = [
  {
    kind: "github",
    label: "GitHub Issues",
    availability: "ready",
    enabled: true,
    configured: true,
    has_token: true,
    account_id: "github-cli",
    last_sync_at: Math.floor(Date.now() / 1000) - 120,
    pending_outbox_count: 1,
  },
  {
    kind: "jira",
    label: "Jira",
    availability: "needs_setup",
    reason: "Jira source is not configured.",
    enabled: false,
    configured: false,
    has_token: false,
    account_id: "jira-default",
    pending_outbox_count: 0,
  },
];

describe("ConnectedSourcesStrip", () => {
  it("renders connected source chips, pending outbox badge, and outbound confirmation bar", () => {
    const { body } = render(ConnectedSourcesStrip, {
      props: {
        sources: sampleSources,
        totalPendingOutbox: 1,
        pendingOutboundPrompt: {
          taskId: "ext-1",
          taskTitle: "Fix auth",
          sourceKind: "jira",
          externalId: "ENG-42",
          targetState: "done",
        },
      },
    });
    expect(body).toContain('data-testid="connected-sources-strip"');
    expect(body).toContain('data-testid="source-chip-github"');
    expect(body).toContain('data-testid="pending-outbox-badge"');
    expect(body).toContain('data-testid="outbound-confirm-bar"');
    expect(body).toContain("ENG-42");
  });
});

describe("TaskSourceDrawer", () => {
  it("renders nothing when closed", () => {
    const { body } = render(TaskSourceDrawer, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="task-source-drawer"');
  });

  it("renders all four providers without hardcoded acme.atlassian.net default", () => {
    const { body } = render(TaskSourceDrawer, {
      props: {
        isOpen: true,
        initialKind: "jira",
        sources: sampleSources,
      },
    });
    expect(body).toContain('data-testid="task-source-drawer"');
    expect(body).toContain('data-testid="provider-tab-github"');
    expect(body).toContain('data-testid="provider-tab-jira"');
    expect(body).toContain('data-testid="provider-tab-linear"');
    expect(body).toContain('data-testid="provider-tab-trello"');
    expect(body).not.toContain("acme.atlassian.net");
  });
});
