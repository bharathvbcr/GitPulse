import { describe, expect, it } from "vitest";
import {
  DEFAULT_CONSOLIDATION_LABELS,
  SHARED_REGISTRATION_FILES,
  evaluateConflictGuard,
  parseLabels,
} from "./check-pr-conflict-guard.mjs";

describe("check-pr-conflict-guard", () => {
  it("protects the three shared registration files", () => {
    expect(SHARED_REGISTRATION_FILES).toEqual([
      "src-tauri/src/lib.rs",
      "src-tauri/src/commands/forge.rs",
      "src/lib/github/types.ts",
    ]);
    expect(DEFAULT_CONSOLIDATION_LABELS).toContain("pr-visibility-consolidation");
  });

  it("does not flag shared registration files when no consolidation label is present", () => {
    const result = evaluateConflictGuard({
      labels: ["area: github", "enhancement"],
      changedFiles: ["src-tauri/src/lib.rs", "src/lib/github/types.ts"],
    });
    expect(result.active).toBe(false);
    expect(result.flagged).toBe(false);
    expect(result.flaggedFiles).toEqual([]);
  });

  it("passes when consolidation label is present and only isolated submodules are modified", () => {
    const result = evaluateConflictGuard({
      labels: ["pr-visibility-consolidation"],
      changedFiles: [
        "src-tauri/src/github/pr_checks.rs",
        "src/lib/components/github/PrRow.svelte",
      ],
    });
    expect(result.active).toBe(true);
    expect(result.flagged).toBe(false);
    expect(result.flaggedFiles).toEqual([]);
  });

  it("flags PRs touching shared registration files when consolidation label is active", () => {
    const result = evaluateConflictGuard({
      labels: JSON.stringify([{ name: "pr-visibility-consolidation" }, { name: "area: github" }]),
      changedFiles: [
        "src-tauri/src/github/pr_threads.rs",
        "./src-tauri/src/commands/forge.rs",
        "src\\lib\\github\\types.ts",
      ],
    });
    expect(result.active).toBe(true);
    expect(result.flagged).toBe(true);
    expect(result.matchedLabels).toEqual(["pr-visibility-consolidation"]);
    expect(result.flaggedFiles).toEqual([
      "src-tauri/src/commands/forge.rs",
      "src/lib/github/types.ts",
    ]);
    expect(result.message).toContain("src-tauri/src/commands/forge.rs");
    expect(result.message).toContain("src/lib/github/types.ts");
  });

  it("parses labels from JSON arrays, objects, or comma-separated strings", () => {
    expect(parseLabels('[{"name":"consolidation"},{"name":"area: ci"}]')).toEqual([
      "consolidation",
      "area: ci",
    ]);
    expect(parseLabels("pr-visibility-consolidation, area: github")).toEqual([
      "pr-visibility-consolidation",
      "area: github",
    ]);
  });
});
