import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import OperationBanner, { armedLabel } from "./OperationBanner.svelte";
import { stripMarkupComments } from "../dom/markupText";
import { IDLE_OPERATION, type OperationState, type RepoOperation } from "../repos/operation";

function op(extra: Partial<RepoOperation> = {}): RepoOperation {
  return {
    kind: "Merge",
    current_step: null,
    total_steps: null,
    head_ref: "main",
    incoming_ref: null,
    conflicted_paths: [],
    conflicted_total: 0,
    available: ["abort"],
    ...extra,
  };
}

function state(extra: Partial<OperationState> = {}): OperationState {
  return { operation: null, probeFailed: false, ...extra };
}

describe("OperationBanner", () => {
  it("renders nothing for an idle repository", () => {
    const { body } = render(OperationBanner, {
      props: { operationState: IDLE_OPERATION },
    });
    // SSR still emits its hydration comment markers; what matters is that no
    // element or text reaches the page.
    expect(stripMarkupComments(body).trim()).toBe("");
  });

  it("states the operation and the next step", () => {
    const { body } = render(OperationBanner, {
      props: {
        operationState: state({
          operation: op({ conflicted_total: 2, available: ["abort"] }),
        }),
      },
    });
    expect(body).toContain("Merge in progress");
    expect(body).toContain("2 files");
    expect(body).toContain("Abort merge");
  });

  it("offers continue only once the backend allows it, and leads with it", () => {
    const blocked = render(OperationBanner, {
      props: {
        operationState: state({ operation: op({ conflicted_total: 1, available: ["abort"] }) }),
      },
    }).body;
    expect(blocked).not.toContain("Commit the merge");

    const clear = render(OperationBanner, {
      props: {
        operationState: state({
          operation: op({ conflicted_total: 0, available: ["abort", "continue"] }),
        }),
      },
    }).body;
    expect(clear).toContain("Commit the merge");
    // The forward action must render before the destructive one.
    expect(clear.indexOf("Commit the merge")).toBeLessThan(clear.indexOf("Abort merge"));
  });

  it("never renders a failed probe as a clean repository", () => {
    const { body } = render(OperationBanner, {
      props: { operationState: state({ probeFailed: true }) },
    });
    expect(body).toContain("Repository state unknown");
    // And it offers no action buttons: acting on state we could not read is
    // exactly what must not happen.
    expect(body).not.toContain("Abort");
    expect(body).not.toContain("gp-btn-primary");
  });

  it("surfaces backend warnings instead of swallowing them", () => {
    const { body } = render(OperationBanner, {
      props: {
        operationState: state({
          operation: op({ warnings: ["cannot list conflicted files: boom"] }),
        }),
      },
    });
    expect(body).toContain("cannot list conflicted files: boom");
  });

  it("puts the consequence of each action on the control itself", () => {
    const { body } = render(OperationBanner, {
      props: {
        operationState: state({
          operation: op({ kind: "Rebase", available: ["abort", "skip"] }),
        }),
      },
    });
    // Tooltips carry the warning before the click, not after.
    expect(body).toContain("discarded");
    expect(body).toContain("will not appear");
  });

  it("labels the bisect escape the way git spells it", () => {
    const { body } = render(OperationBanner, {
      props: {
        operationState: state({ operation: op({ kind: "Bisect", available: ["abort"] }) }),
      },
    });
    expect(body).toContain("End bisect");
    expect(body).not.toContain("Abort bisect");
  });

  it("renders structured bisect progress, current commit, and collapsible log", () => {
    const { body } = render(OperationBanner, {
      props: {
        operationState: state({
          operation: op({
            kind: "Bisect",
            current_step: 2,
            total_steps: 4,
            head_ref: "main",
            incoming_ref: "abc1234 feat: parser",
            available: ["abort"],
          }),
        }),
        bisectStatus: {
          active: true,
          start_ref: "main",
          current_oid: "abc1234567890abcdef1234567890abcdef12345",
          current_commit: "abc1234 feat: parser",
          current_step: 2,
          total_steps: 4,
          remaining_commits: 3,
          estimated_steps_remaining: 2,
          bad_oid: "bad0000000000000000000000000000000000000",
          good_oids: ["good000000000000000000000000000000000000"],
          skipped_oids: [],
          culprit: null,
          possible_culprits: [],
          only_skipped_left: false,
          log: [
            { action: "start", oid: null, subject: null },
            { action: "good", oid: "11111112222222", subject: "fix: seed" },
          ],
          warnings: [],
        },
      },
    });
    expect(body).toContain("Bisect in progress — step 2 of 4, on main");
    expect(body).toContain('data-testid="bisect-current-commit"');
    expect(body).toContain("abc1234 feat: parser");
    expect(body).toContain("3 revisions left after this");
    expect(body).toContain('data-testid="bisect-log"');
    expect(body).toContain("Bisect log (2)");
    expect(body).toContain("fix: seed");
  });

  it("renders a culprit banner when bisect identifies the first bad commit", () => {
    const { body } = render(OperationBanner, {
      props: {
        operationState: state({
          operation: op({ kind: "Bisect", current_step: 3, total_steps: 3, available: ["abort"] }),
        }),
        bisectStatus: {
          active: true,
          start_ref: "main",
          current_oid: "deadbeef1234567890abcdef1234567890abcdef",
          current_commit: "deadbee break: regression",
          current_step: 3,
          total_steps: 3,
          remaining_commits: 0,
          estimated_steps_remaining: 0,
          bad_oid: "deadbeef1234567890abcdef1234567890abcdef",
          good_oids: [],
          skipped_oids: [],
          culprit: {
            oid: "deadbeef1234567890abcdef1234567890abcdef",
            subject: "break: regression",
          },
          possible_culprits: [],
          only_skipped_left: false,
          log: [],
          warnings: [],
        },
      },
    });
    expect(body).toContain('data-testid="bisect-culprit"');
    expect(body).toContain("First bad commit found");
    expect(body).toContain("deadbeef");
    expect(body).toContain("break: regression");
  });

  it("renders possible culprits when only skipped commits remain", () => {
    const { body } = render(OperationBanner, {
      props: {
        operationState: state({
          operation: op({ kind: "Bisect", available: ["abort"] }),
        }),
        bisectStatus: {
          active: true,
          start_ref: "main",
          current_oid: null,
          current_commit: null,
          current_step: 2,
          total_steps: 2,
          remaining_commits: 0,
          estimated_steps_remaining: 0,
          bad_oid: null,
          good_oids: [],
          skipped_oids: [],
          culprit: null,
          possible_culprits: [
            { oid: "aaaa111122223333444455556666777788889999", subject: "commit A" },
            { oid: "bbbb111122223333444455556666777788889999", subject: "commit B" },
          ],
          only_skipped_left: true,
          log: [],
          warnings: [],
        },
      },
    });
    expect(body).toContain('data-testid="bisect-possible-culprits"');
    expect(body).toContain("Only skipped commits left to test");
    expect(body).toContain("commit A");
    expect(body).toContain("commit B");
  });

  it("shows what is being applied when the backend knows", () => {
    const { body } = render(OperationBanner, {
      props: {
        operationState: state({
          operation: op({ kind: "CherryPick", incoming_ref: "abc1234 add parser" }),
        }),
      },
    });
    expect(body).toContain("abc1234 add parser");
  });

  it("escapes hostile ref text rather than emitting it as markup", () => {
    const { body } = render(OperationBanner, {
      props: {
        operationState: state({
          operation: op({ incoming_ref: "<script>alert(1)</script>" }),
        }),
      },
    });
    // Svelte escapes the opening angle bracket, which is what prevents the
    // tag from ever being parsed as markup; `>` is left as a literal.
    expect(body).not.toContain("<script>alert(1)</script>");
    expect(body).toContain("&lt;script>alert(1)&lt;/script>");
  });
});

describe("armedLabel", () => {
  it("marks the armed state so the second click is visibly a confirmation", () => {
    expect(armedLabel("Abort merge", false)).toBe("Abort merge");
    expect(armedLabel("Abort merge", true)).toBe("Confirm: Abort merge");
  });
});
