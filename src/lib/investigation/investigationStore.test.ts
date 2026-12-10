import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  activeInvestigation,
  describeStepLabel,
  investigationStore,
} from "./investigationStore";

describe("investigationStore", () => {
  it("isolates trails per repository and supports back/forward/jump navigation", () => {
    const repoA = "/tmp/repo-a";
    const repoB = "/tmp/repo-b";

    investigationStore.bindRepo(repoA);
    investigationStore.pushStep(repoA, {
      mode: "pickaxe_s",
      query: "legacy_fn",
      selectedCommitId: "aaaaaaa111111111111111111111111111111111",
    });
    investigationStore.pushStep(repoA, {
      mode: "line_history",
      filePath: "src/my file.ts",
      lineStart: 10,
      lineEnd: 25,
      selectedCommitId: "bbbbbbb222222222222222222222222222222222",
    });
    investigationStore.pushStep(repoA, {
      mode: "blame",
      filePath: "src/my file.ts",
      revision: "bbbbbbb^",
      blameFlags: {
        ignore_whitespace: true,
        detect_moved: true,
        detect_copied: false,
        ignore_revs_file: ".git-blame-ignore-revs",
      },
      inspectorTab: "blame",
    });

    let stateA = get(activeInvestigation);
    expect(stateA.steps).toHaveLength(3);
    expect(stateA.cursor).toBe(2);
    expect(stateA.draft.mode).toBe("blame");
    expect(stateA.draft.blameFlags.ignore_whitespace).toBe(true);

    // Step back preserves prior line-history state
    investigationStore.goBack(repoA);
    stateA = get(activeInvestigation);
    expect(stateA.cursor).toBe(1);
    expect(stateA.draft.mode).toBe("line_history");
    expect(stateA.draft.lineStart).toBe(10);
    expect(stateA.draft.lineEnd).toBe(25);

    // Step back again restores pickaxe query state
    investigationStore.goBack(repoA);
    stateA = get(activeInvestigation);
    expect(stateA.cursor).toBe(0);
    expect(stateA.draft.mode).toBe("pickaxe_s");
    expect(stateA.draft.query).toBe("legacy_fn");

    // Step forward returns to line_history
    investigationStore.goForward(repoA);
    stateA = get(activeInvestigation);
    expect(stateA.cursor).toBe(1);
    expect(stateA.draft.mode).toBe("line_history");

    // Switching repos keeps repo B separate and preserves repo A on return
    investigationStore.bindRepo(repoB);
    expect(get(activeInvestigation).steps).toHaveLength(0);

    investigationStore.bindRepo(repoA);
    expect(get(activeInvestigation).steps).toHaveLength(3);
    expect(get(activeInvestigation).cursor).toBe(1);

    // Jump directly to step 2
    investigationStore.jumpToStep(repoA, 2);
    expect(get(activeInvestigation).cursor).toBe(2);
    expect(get(activeInvestigation).draft.mode).toBe("blame");
  });

  it("seeds deep-linked context and increments pendingRunNonce when autoRun is true", () => {
    const repo = "/tmp/repo-seed";
    investigationStore.bindRepo(repo);
    const beforeNonce = get(activeInvestigation).pendingRunNonce;

    investigationStore.seed(repo, {
      mode: "pickaxe_g",
      query: "foo.*bar",
      revision: "main",
      ignoreCase: true,
      autoRun: true,
    });

    const next = get(activeInvestigation);
    expect(next.draft.mode).toBe("pickaxe_g");
    expect(next.draft.query).toBe("foo.*bar");
    expect(next.draft.revision).toBe("main");
    expect(next.draft.ignoreCase).toBe(true);
    expect(next.pendingRunNonce).toBe(beforeNonce + 1);
  });

  it("formats descriptive step labels including flags and revision", () => {
    const label = describeStepLabel({
      mode: "blame",
      query: "",
      filePath: "src/lib/app.ts",
      revision: "1234567890abcdef",
      lineStart: 1,
      lineEnd: 20,
      ignoreCase: false,
      followRenames: true,
      blameFlags: {
        ignore_whitespace: true,
        detect_moved: false,
        detect_copied: true,
        ignore_revs_file: ".git-blame-ignore-revs",
      },
      selectedCommitId: null,
      selectedPath: "src/lib/app.ts",
      inspectorTab: "blame",
    });
    expect(label).toContain("blame app.ts@1234567");
    expect(label).toContain("-w");
    expect(label).toContain("-C");
    expect(label).toContain("--ignore-revs");
  });
});
