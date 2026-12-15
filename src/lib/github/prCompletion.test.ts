import { describe, expect, it } from "vitest";
import { derivePrCompletionPlan } from "./prCompletion";

const base = {
  state: "OPEN",
  is_draft: false,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  ci_status: "success",
  auto_merge: false,
};

describe("derivePrCompletionPlan", () => {
  it("recommends Ready for review on draft PRs", () => {
    const plan = derivePrCompletionPlan({ ...base, is_draft: true });
    expect(plan.stage).toBe("draft");
    expect(plan.primaryAction).toBe("ready");
    expect(plan.secondaryActions).toEqual(["close"]);
  });

  it("recommends Update branch when behind base", () => {
    const plan = derivePrCompletionPlan({ ...base, merge_state: "BEHIND" });
    expect(plan.stage).toBe("behind");
    expect(plan.primaryAction).toBe("update_branch");
    expect(plan.secondaryActions).toEqual(["enable_auto_merge", "convert_to_draft", "close"]);
  });

  it("recommends Update branch and offers Disable auto-merge when behind with auto-merge on", () => {
    const plan = derivePrCompletionPlan({ ...base, merge_state: "BEHIND", auto_merge: true });
    expect(plan.stage).toBe("behind");
    expect(plan.primaryAction).toBe("update_branch");
    expect(plan.secondaryActions).toEqual(["disable_auto_merge", "convert_to_draft", "close"]);
  });

  it("recommends Enable auto-merge when blocked or checks are pending", () => {
    const blocked = derivePrCompletionPlan({ ...base, merge_state: "BLOCKED" });
    expect(blocked.stage).toBe("blocked");
    expect(blocked.primaryAction).toBe("enable_auto_merge");
    expect(blocked.secondaryActions).toEqual(["convert_to_draft", "close"]);

    const pending = derivePrCompletionPlan({ ...base, merge_state: "CLEAN", ci_status: "pending" });
    expect(pending.stage).toBe("blocked");
    expect(pending.statusLabel).toBe("Checks running");
    expect(pending.primaryAction).toBe("enable_auto_merge");
  });

  it("recommends Disable auto-merge when auto-merge is active", () => {
    const plan = derivePrCompletionPlan({ ...base, merge_state: "BLOCKED", auto_merge: true });
    expect(plan.stage).toBe("auto_merge");
    expect(plan.primaryAction).toBe("disable_auto_merge");
    expect(plan.secondaryActions).toEqual(["convert_to_draft", "close"]);
  });

  it("recommends Merge when clean and checks pass", () => {
    const plan = derivePrCompletionPlan(base);
    expect(plan.stage).toBe("clean");
    expect(plan.primaryAction).toBe("merge");
    expect(plan.secondaryActions).toEqual(["enable_auto_merge", "convert_to_draft", "close"]);
  });

  it("identifies merge conflicts without recommending merge or auto-merge", () => {
    const plan = derivePrCompletionPlan({ ...base, merge_state: "DIRTY", mergeable: "CONFLICTING" });
    expect(plan.stage).toBe("conflicting");
    expect(plan.primaryAction).toBeNull();
    expect(plan.secondaryActions).toEqual(["convert_to_draft", "close"]);
  });

  it("recommends Reopen PR on closed unmerged PRs", () => {
    const plan = derivePrCompletionPlan({ ...base, state: "CLOSED" });
    expect(plan.stage).toBe("closed");
    expect(plan.primaryAction).toBe("reopen");
    expect(plan.secondaryActions).toEqual([]);
  });

  it("shows merged state with no actions on merged PRs", () => {
    const plan = derivePrCompletionPlan({ ...base, state: "MERGED" });
    expect(plan.stage).toBe("merged");
    expect(plan.primaryAction).toBeNull();
    expect(plan.secondaryActions).toEqual([]);
  });
});
