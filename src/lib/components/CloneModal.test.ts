import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "CloneModal.svelte"), "utf8");

describe("CloneModal safe LFS smudge defaults", () => {
  it("defaults allowLfsSmudge to false and passes skip_lfs_smudge: !allowLfsSmudge", () => {
    expect(source).toContain("let allowLfsSmudge = $state(false);");
    expect(source).toContain("skip_lfs_smudge: !allowLfsSmudge");
  });

  it("renders an opt-in checkbox with an untrusted-code warning for LFS smudge", () => {
    expect(source).toContain('data-testid="clone-lfs-smudge-control"');
    expect(source).toContain('data-testid="clone-lfs-smudge-warning"');
    expect(source).toContain('data-testid="clone-lfs-smudge-safe-note"');
    expect(source).toContain("GIT_LFS_SKIP_SMUDGE=1");
    expect(source).toContain("untrusted repositories can execute arbitrary code");
  });
});
