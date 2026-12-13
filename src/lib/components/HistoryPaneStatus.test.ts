import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { withoutHtmlComments } from "../testing/markup";
import HistoryPaneStatus from "./HistoryPaneStatus.svelte";

describe("HistoryPaneStatus", () => {
  it("renders a loading skeleton with accessible status semantics", () => {
    const { body } = render(HistoryPaneStatus, {
      props: {
        state: { kind: "loading" },
        compact: true,
        loadingLabel: "Loading commits",
      },
    });
    expect(body).toContain('role="status"');
    expect(body).toContain('aria-busy="true"');
    expect(body).toContain('aria-label="Loading commits"');
    expect(body).toContain("data-skeleton-shown");
  });

  it("renders an error alert with Try again when onRetry is provided", () => {
    const { body } = render(HistoryPaneStatus, {
      props: {
        state: { kind: "error", message: "git log exited 128" },
        compact: true,
        errorPrefix: "Couldn't load commits.",
        onRetry: () => {},
      },
    });
    expect(body).toContain('role="alert"');
    expect(body).toContain("Couldn't load commits.");
    expect(body).toContain("git log exited 128");
    expect(body).toContain("Try again");
  });

  it("renders a filtered-empty card with a Clear filters button when onClearFilter is provided", () => {
    const { body } = render(HistoryPaneStatus, {
      props: {
        state: { kind: "filtered-empty" },
        compact: true,
        onClearFilter: () => {},
      },
    });
    expect(body).toContain("No commits match the filters");
    expect(body).toContain("Clear filters");
  });

  it("renders a true-empty card without a clear action", () => {
    const { body } = render(HistoryPaneStatus, {
      props: {
        state: { kind: "empty" },
        onClearFilter: () => {},
      },
    });
    expect(body).toContain("No commits yet");
    expect(body).not.toContain("Clear filters");
  });

  it("renders nothing when state is ready", () => {
    const { body } = render(HistoryPaneStatus, {
      props: { state: { kind: "ready" } },
    });
    expect(withoutHtmlComments(body).trim()).toBe("");
  });
});
