import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { compile } from "svelte/compiler";
import BisectBar from "./BisectBar.svelte";
import { stripMarkupComments } from "../dom/markupText";
import { IDLE_OPERATION, type BisectInfo, type OperationState, type RepoOperation } from "../repos/operation";

const source = readFileSync(new URL("./BisectBar.svelte", import.meta.url), "utf8");

function bisectInfo(extra: Partial<BisectInfo> = {}): BisectInfo {
  return {
    start_ref: "main",
    current_commit: "1111111111111111111111111111111111111111",
    current_summary: "Midpoint commit",
    bad_ref: "2222222222222222222222222222222222222222",
    good_refs: ["3333333333333333333333333333333333333333"],
    skip_refs: [],
    remaining_commits: 7,
    remaining_steps: 3,
    completed_steps: 2,
    culprit: null,
    ...extra,
  };
}

function bisectOp(extra: Partial<RepoOperation> = {}): RepoOperation {
  return {
    kind: "Bisect",
    current_step: 2,
    total_steps: 5,
    head_ref: "main",
    incoming_ref: "3333333..2222222",
    conflicted_paths: [],
    conflicted_total: 0,
    available: ["abort"],
    bisect: bisectInfo(),
    ...extra,
  };
}

function state(operation: RepoOperation | null): OperationState {
  return { operation, probeFailed: false };
}

describe("BisectBar", () => {
  it("renders nothing when the repository is idle or in another operation", () => {
    expect(
      stripMarkupComments(
        render(BisectBar, { props: { operationState: IDLE_OPERATION } }).body,
      ).trim(),
    ).toBe("");

    expect(
      stripMarkupComments(
        render(BisectBar, {
          props: {
            operationState: state(bisectOp({ kind: "Merge", bisect: undefined })),
          },
        }).body,
      ).trim(),
    ).toBe("");
  });

  it("renders bisect progress, current commit, range, and inline controls", () => {
    const { body } = render(BisectBar, {
      props: { operationState: state(bisectOp()) },
    });

    expect(body).toContain('data-testid="bisect-bar"');
    expect(body).toContain("Git bisect");
    expect(body).toContain("1111111");
    expect(body).toContain("~3 steps left · 7 commits");
    expect(body).toContain("good 3333333");
    expect(body).toContain("bad 2222222");
    expect(body).toContain("Good");
    expect(body).toContain("Bad");
    expect(body).toContain("Skip");
    expect(body).toContain("Run test");
    expect(body).toContain("End bisect");
  });

  it("highlights the culprit commit when bisect identifies it", () => {
    const { body } = render(BisectBar, {
      props: {
        operationState: state(
          bisectOp({
            bisect: bisectInfo({
              remaining_commits: 0,
              remaining_steps: 0,
              culprit: "abcdef1234567890abcdef1234567890abcdef12",
            }),
          }),
        ),
      },
    });

    expect(body).toContain('data-testid="bisect-culprit-banner"');
    expect(body).toContain("First bad commit:");
    expect(body).toContain("abcdef1234");
    expect(body).toContain("Inspect culprit");
  });

  it("uses the shared two-stage armedLabel pattern before running git bisect reset", () => {
    expect(source).toContain('import { armedLabel } from "./OperationBanner.svelte"');
    expect(source).toContain('armedLabel("End bisect", endArmed)');
    expect(source).toContain("repoStore.bisectReset()");
  });

  it("has no Svelte accessibility compiler warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });
});
