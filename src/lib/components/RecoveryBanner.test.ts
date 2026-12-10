import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import RecoveryBanner from "./RecoveryBanner.svelte";

describe("RecoveryBanner", () => {
  it("renders a live status bar while bounded retries are in progress", () => {
    const { body } = render(RecoveryBanner, {
      props: {
        title: "Mavi host connection failed",
        status: "retrying",
        retryingLabel: "Reconnecting to Mavi host…",
        retriesDone: 1,
        maxRetries: 2,
        testId: "mavi-init-recovery",
      },
    });
    expect(body).toContain('role="status"');
    expect(body).toContain('aria-live="polite"');
    expect(body).toContain("Reconnecting to Mavi host…");
    expect(body).toContain("Retry 1/2");
    expect(body).not.toContain('role="alert"');
  });

  it("renders a structured alert banner with Retry now, Open Diagnostics, and Dismiss after retries exhaust", () => {
    const { body } = render(RecoveryBanner, {
      props: {
        title: "Mavi host connection failed",
        message: "Something went wrong inside Waylode. Details are in Diagnostics.",
        status: "error",
        retriesDone: 2,
        maxRetries: 2,
        onRetry: () => {},
        onDismiss: () => {},
        testId: "mavi-init-recovery",
      },
    });
    expect(body).toContain('role="alert"');
    expect(body).toContain('data-tone="danger"');
    expect(body).toContain("Mavi host connection failed");
    expect(body).toContain("Auto-retry paused after 2 attempts");
    expect(body).toContain("Something went wrong inside Waylode. Details are in Diagnostics.");
    expect(body).toContain("Retry now");
    expect(body).toContain("Open Diagnostics");
    expect(body).toContain('aria-label="Dismiss"');
  });

  it("renders compact sidebar card copy for exhausted diff reads", () => {
    const { body } = render(RecoveryBanner, {
      props: {
        compact: true,
        title: "Diff read failed",
        message: "Unable to read git diff.",
        status: "error",
        retriesDone: 2,
        maxRetries: 2,
        onRetry: () => {},
        onDismiss: () => {},
        testId: "mavi-diff-recovery",
      },
    });
    expect(body).toContain('role="alert"');
    expect(body).toContain("Diff read failed after 2 retries");
    expect(body).toContain("Retry now");
    expect(body).toContain("Open Diagnostics");
    expect(body).toContain('aria-label="Dismiss"');
  });
});
