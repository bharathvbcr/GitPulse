import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviModelEffortPicker from "./MaviModelEffortPicker.svelte";
import MaviComposer from "./MaviComposer.svelte";

describe("MaviModelEffortPicker and MaviComposer model/effort controls", () => {
  it("renders the active model and effort on the combined pill", () => {
    const html = render(MaviModelEffortPicker, {
      props: {
        model: "opus",
        effort: "high",
        onApply: async () => {},
      },
    }).body;
    expect(html).toContain('data-testid="mavi-composer-model-effort-pill"');
    expect(html).toContain("opus");
    expect(html).toContain("High");
  });

  it("shows detected model when no explicit override is set", () => {
    const html = render(MaviModelEffortPicker, {
      props: {
        model: null,
        detectedModel: "claude-sonnet-4",
        effort: null,
        onApply: async () => {},
      },
    }).body;
    expect(html).toContain("claude-sonnet-4");
  });

  it("renders the combined pill and in-place Claude reconnect banner in MaviComposer", () => {
    const readyHtml = render(MaviComposer, {
      props: {
        working: false,
        queue: [],
        pendingApprovals: 0,
        model: "sonnet",
        effort: "medium",
        pendingHandoff: { agent: "claude", model: "opus" },
        onReconfigure: async () => {},
        onSend: async () => {},
        onStop: async () => {},
        onUnqueue: () => {},
        onReviewApproval: () => {},
      },
    }).body;
    expect(readyHtml).toContain('data-testid="mavi-composer-model-effort-pill"');
    expect(readyHtml).toContain("sonnet");
    expect(readyHtml).toContain("Med");
    expect(readyHtml).toContain("Reconnect with opus via --resume");
    expect(readyHtml).toContain("Reconnect");

    const blockedHtml = render(MaviComposer, {
      props: {
        working: true,
        queue: [],
        pendingApprovals: 0,
        model: "sonnet",
        effort: "medium",
        reconfigureBlockedReason: "Wait for this turn to finish or stop it first before changing model or effort.",
        pendingHandoff: { agent: "claude", model: "opus" },
        onReconfigure: async () => {},
        onSend: async () => {},
        onStop: async () => {},
        onUnqueue: () => {},
        onReviewApproval: () => {},
      },
    }).body;
    expect(blockedHtml).toContain("Wait for this turn to finish or stop it first");
    expect(blockedHtml).toMatch(/disabled[^>]*data-testid="mavi-composer-handoff-confirm"|data-testid="mavi-composer-handoff-confirm"[^>]*disabled/);
  });
});
