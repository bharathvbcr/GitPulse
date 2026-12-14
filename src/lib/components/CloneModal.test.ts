import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const HERE = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(HERE, "CloneModal.svelte"), "utf8");

describe("CloneModal staging clone gate", () => {
  it("handles CloneOutcome needs_confirmation and invokes native confirm/abort commands", () => {
    expect(source).toContain('invoke<CloneOutcome>("cmd_clone_repo"');
    expect(source).toContain('outcome.status === "needs_confirmation"');
    expect(source).toContain('invoke<string>("cmd_confirm_staged_clone"');
    expect(source).toContain('invoke("cmd_abort_staged_clone"');
    expect(source).toContain('data-testid="clone-inspection-gate"');
    expect(source).toContain('data-testid="clone-inspection-findings"');
    expect(source).toContain('data-testid="clone-trusted-folder-warning"');
    expect(source).toContain('data-testid="clone-gate-abort"');
    expect(source).toContain('data-testid="clone-gate-confirm-always-ask"');
    expect(source).toContain('data-testid="clone-gate-confirm-trust"');
  });

  it("passes skip_lfs_smudge from clonePolicyStore and cleans up staged clone on dismiss", () => {
    expect(source).toContain("skip_lfs_smudge: skipLfsSmudge");
    expect(source).toContain("$clonePolicyStore.skipLfsSmudgeDefault");
    expect(source).toContain("void abortStagedClone(true)");
  });
});
