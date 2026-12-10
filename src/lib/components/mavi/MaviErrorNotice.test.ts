import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviErrorNotice from "./MaviErrorNotice.svelte";
import MaviView from "./MaviView.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { emptyThread } from "../../mavi/reduce";
import { INTERNAL_ERROR_COPY } from "../../ui/formatError";
import type { MaviError } from "../../mavi/errors";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviSummary } from "../../mavi/types";

function makeError(overrides: Partial<MaviError> = {}): MaviError {
  return {
    scope: "replay",
    headline: "Couldn't load this thread.",
    detail: "IPC timeout",
    retryable: true,
    isInternalFault: false,
    occurredAt: 1,
    ...overrides,
  };
}

function record(key: string, title: string): ThreadRecord {
  return {
    key,
    sessionId: `mavi-${key}`,
    title,
    target: { kind: "local", root: `/repo/${key}` },
    mode: "ask",
    model: null,
    conversationId: null,
    createdAt: 1,
    lastActivityAt: 1,
    seenAt: 1,
    movedToTerminalAt: null,
  };
}

function live(id: string): MaviSummary {
  return {
    id,
    backend: "claude",
    target: { kind: "local", root: "/repo" },
    mode: "ask",
    model: null,
    phase: "idle",
    conversation_id: null,
    pending: 0,
    turns: 0,
    cost_usd: 0,
    touched: [],
    background_tasks: 0,
    started_at_ms: 1,
    last_activity_ms: 1,
    exit: null,
    exit_ok: true,
    last_turn: null,
    reconnecting: false,
  } as MaviSummary;
}

describe("MaviErrorNotice", () => {
  it("renders headline, detail, Try again, and Dismiss, hiding Open Diagnostics for non-faults", () => {
    const html = render(MaviErrorNotice, {
      props: {
        error: makeError(),
        onRetry: () => {},
        onDismiss: () => {},
      },
    }).body;
    expect(html).toContain('data-tone="danger"');
    expect(html).toContain("Couldn't load this thread.");
    expect(html).toContain("IPC timeout");
    expect(html).toContain("Try again");
    expect(html).toContain('aria-label="Dismiss"');
    expect(html).not.toContain("Open Diagnostics");
  });

  it("renders Open Diagnostics for internal faults and hides Try again when not retryable", () => {
    const html = render(MaviErrorNotice, {
      props: {
        error: makeError({
          scope: "send",
          headline: "Couldn't send the message.",
          detail: INTERNAL_ERROR_COPY,
          retryable: false,
          isInternalFault: true,
        }),
        onRetry: () => {},
        onDismiss: () => {},
      },
    }).body;
    expect(html).toContain("Open Diagnostics");
    expect(html).toContain(INTERNAL_ERROR_COPY);
    expect(html).not.toContain("Try again");
  });

  it("renders status note and disabled retry button while retrying", () => {
    const html = render(MaviErrorNotice, {
      props: {
        error: makeError({ scope: "host", headline: "Couldn't reach the Mavi host." }),
        statusNote: "Retrying automatically (attempt 1 of 2)…",
        retrying: true,
        onRetry: () => {},
      },
    }).body;
    expect(html).toContain("Retrying automatically (attempt 1 of 2)…");
    expect(html).toContain("animate-spin");
    expect(html).toMatch(/data-testid="mavi-error-notice-retry"[^>]*disabled/);
  });
});

describe("MaviView and MaviPane error surfaces", () => {
  beforeEach(() => {
    maviStore.hostStatus = "ready";
    maviStore.hostError = null;
    maviStore.hostRetryAttempt = 0;
    maviStore.records = [record("a", "Fix parser")];
    maviStore.summaries = { "mavi-a": live("mavi-a") };
    maviStore.timelines = {};
    maviStore.errors = {};
    maviStore.panes = [{ id: "p1", key: "a" }];
    maviStore.focusedPaneId = "p1";
  });

  it("renders host startup MaviErrorNotice with retry status in MaviView", () => {
    maviStore.hostStatus = "error";
    maviStore.hostRetryAttempt = 1;
    maviStore.hostError = makeError({
      scope: "host",
      headline: "Couldn't reach the Mavi host.",
      detail: "daemon restarting",
    });
    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-host-error"');
    expect(html).toContain("daemon restarting");
    expect(html).toContain("Retrying automatically (attempt 1 of 2)…");
    expect(html).toContain("Try again");
  });

  it("renders MaviErrorNotice in MaviPane when initial replay fails before a timeline exists", () => {
    maviStore.errors = {
      a: makeError({
        scope: "replay",
        headline: "Couldn't load this thread.",
        detail: INTERNAL_ERROR_COPY,
        retryable: true,
        isInternalFault: true,
      }),
    };
    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-thread-error"');
    expect(html).toContain("Try again");
    expect(html).toContain("Open Diagnostics");
    expect(html).toContain('aria-label="Dismiss"');
    expect(html).not.toContain("Loading the conversation…");
  });

  it("renders MaviErrorNotice in MaviPane for send errors on a loaded timeline without Try again", () => {
    maviStore.timelines = { a: emptyThread() };
    maviStore.errors = {
      a: makeError({
        scope: "send",
        headline: "Couldn't send the message.",
        detail: "The agent has ended.",
        retryable: false,
      }),
    };
    const html = render(MaviView).body;
    expect(html).toContain('data-testid="mavi-thread-error"');
    expect(html).toContain("The agent has ended.");
    expect(html).not.toContain('data-testid="mavi-thread-error-retry"');
  });
});
