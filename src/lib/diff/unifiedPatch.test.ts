import { describe, expect, it } from "vitest";
import {
  applyPrFilePatchEntry,
  normalizeGitHubFileStatus,
  splitUnifiedPatch,
  unifiedPatchFileFromSummary,
} from "./unifiedPatch";

describe("splitUnifiedPatch", () => {
  it("returns empty array for blank patches", () => {
    expect(splitUnifiedPatch("")).toEqual([]);
  });

  it("parses modified, added, deleted, renamed, and binary files with line numbers", () => {
    const patch = [
      "diff --git a/src/app.ts b/src/app.ts",
      "index 1111111..2222222 100644",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -10,3 +10,4 @@ export function run() {",
      "   const a = 1;",
      "-  return a;",
      "+  const b = 2;",
      "+  return a + b;",
      " }",
      "diff --git a/docs/old.md b/docs/new.md",
      "similarity index 100%",
      "rename from docs/old.md",
      "rename to docs/new.md",
      "diff --git a/added.txt b/added.txt",
      "new file mode 100644",
      "--- /dev/null",
      "+++ b/added.txt",
      "@@ -0,0 +1,2 @@",
      "+hello",
      "+world",
      "\\ No newline at end of file",
      "diff --git a/removed.txt b/removed.txt",
      "deleted file mode 100644",
      "--- a/removed.txt",
      "+++ /dev/null",
      "@@ -1 +0,0 @@",
      "-gone",
      "diff --git a/logo.png b/logo.png",
      "Binary files a/logo.png and b/logo.png differ",
      "",
    ].join("\n");

    const parsed = splitUnifiedPatch(patch);
    expect(parsed).toHaveLength(5);

    expect(parsed[0]).toMatchObject({
      path: "src/app.ts",
      status: "modified",
      additions: 2,
      deletions: 1,
      binary: false,
    });
    expect(parsed[0].hunks[0].lines).toEqual([
      { kind: "ctx", oldLine: 10, newLine: 10, text: "  const a = 1;" },
      { kind: "del", oldLine: 11, newLine: null, text: "  return a;" },
      { kind: "add", oldLine: null, newLine: 11, text: "  const b = 2;" },
      { kind: "add", oldLine: null, newLine: 12, text: "  return a + b;" },
      { kind: "ctx", oldLine: 12, newLine: 13, text: "}" },
    ]);

    expect(parsed[1]).toMatchObject({
      path: "docs/new.md",
      oldPath: "docs/old.md",
      status: "renamed",
      additions: 0,
      deletions: 0,
    });

    expect(parsed[2]).toMatchObject({
      path: "added.txt",
      status: "added",
      additions: 2,
      deletions: 0,
    });
    expect(parsed[2].hunks[0].lines[2]).toEqual({
      kind: "meta",
      oldLine: null,
      newLine: null,
      text: "\\ No newline at end of file",
    });

    expect(parsed[3]).toMatchObject({
      path: "removed.txt",
      status: "deleted",
      additions: 0,
      deletions: 1,
    });

    expect(parsed[4]).toMatchObject({
      path: "logo.png",
      status: "binary",
      binary: true,
    });
  });

  it("handles filenames containing spaces and b/ substrings", () => {
    const patch = [
      'diff --git "a/dir with b/file.ts" "b/dir with b/file.ts"',
      "--- \"a/dir with b/file.ts\"",
      "+++ \"b/dir with b/file.ts\"",
      "@@ -1 +1 @@",
      "-a",
      "+b",
    ].join("\n");

    const parsed = splitUnifiedPatch(patch);
    expect(parsed).toHaveLength(1);
    expect(parsed[0].path).toBe("dir with b/file.ts");
    expect(parsed[0].additions).toBe(1);
    expect(parsed[0].deletions).toBe(1);
  });

  it("preserves stripped blank context lines, bare multi-file headers, zero-count hunks, and octal UTF-8 filenames", () => {
    const patch = [
      'diff --git "a/caf\\303\\251.ts" "b/caf\\303\\251.ts"',
      '--- "a/caf\\303\\251.ts"',
      '+++ "b/caf\\303\\251.ts"',
      "@@ -1,3 +1,3 @@",
      " a",
      "",
      "-b",
      "+c",
      "--- a/plain-one.txt",
      "+++ /dev/null",
      "@@ -1 +0,0 @@",
      "-old",
      "--- /dev/null",
      "+++ b/plain-two.txt",
      "@@ -0,0 +1,2 @@",
      "+first",
      "+second",
      "",
    ].join("\n");

    const parsed = splitUnifiedPatch(patch);
    expect(parsed).toHaveLength(3);
    expect(parsed[0].path).toBe("café.ts");
    expect(parsed[0].hunks[0].lines).toEqual([
      { kind: "ctx", oldLine: 1, newLine: 1, text: "a" },
      { kind: "ctx", oldLine: 2, newLine: 2, text: "" },
      { kind: "del", oldLine: 3, newLine: null, text: "b" },
      { kind: "add", oldLine: null, newLine: 3, text: "c" },
    ]);
    expect(parsed[1]).toMatchObject({ path: "plain-one.txt", status: "deleted", deletions: 1 });
    expect(parsed[2]).toMatchObject({ path: "plain-two.txt", status: "added", additions: 2 });
  });
});

describe("PR file summary and paginated entry helpers", () => {
  it("normalizes GraphQL and REST GitHub file statuses", () => {
    expect(normalizeGitHubFileStatus("ADDED")).toBe("added");
    expect(normalizeGitHubFileStatus("removed")).toBe("deleted");
    expect(normalizeGitHubFileStatus("DELETED")).toBe("deleted");
    expect(normalizeGitHubFileStatus("RENAMED")).toBe("renamed");
    expect(normalizeGitHubFileStatus("MODIFIED")).toBe("modified");
    expect(normalizeGitHubFileStatus("CHANGED")).toBe("modified");
  });

  it("builds an unloaded file entry from gh pr view summary", () => {
    const file = unifiedPatchFileFromSummary(
      { path: "src/late.ts", additions: 12, deletions: 3, change_type: "ADDED" },
      "https://github.com/acme/gitpulse/pull/9",
    );
    expect(file).toMatchObject({
      path: "src/late.ts",
      status: "added",
      additions: 12,
      deletions: 3,
      patchState: "unloaded",
      hunks: [],
      externalUrl: "https://github.com/acme/gitpulse/pull/9/files",
    });
  });

  it("parses hunk-only REST patches, truncated patches, omitted patches, and binary entries", () => {
    const loaded = applyPrFilePatchEntry(
      null,
      {
        filename: "src/auth.ts",
        previous_filename: null,
        status: "modified",
        additions: 1,
        deletions: 0,
        changes: 1,
        patch: "@@ -10,2 +10,3 @@\n const a = 1;\n+const b = 2;\n return a;",
        patch_truncated: false,
        patch_omitted: false,
        patch_bytes: 55,
        blob_url: "https://github.com/acme/gitpulse/blob/sha/src/auth.ts",
      },
      "https://github.com/acme/gitpulse/pull/9",
    );
    expect(loaded.patchState).toBe("loaded");
    expect(loaded.hunks).toHaveLength(1);
    expect(loaded.hunks[0].lines[1]).toMatchObject({ kind: "add", newLine: 11, text: "const b = 2;" });

    const truncated = applyPrFilePatchEntry(null, {
      filename: "package-lock.json",
      previous_filename: null,
      status: "modified",
      additions: 5000,
      deletions: 200,
      changes: 5200,
      patch: "@@ -1,1 +1,2 @@\n line1\n+line2",
      patch_truncated: true,
      patch_omitted: false,
      patch_bytes: 120000,
      blob_url: "https://github.com/acme/gitpulse/blob/sha/package-lock.json",
    });
    expect(truncated.patchState).toBe("truncated");
    expect(truncated.patchTruncated).toBe(true);
    expect(truncated.patchTotalBytes).toBe(120000);
    expect(truncated.hunks).toHaveLength(1);

    const omittedLarge = applyPrFilePatchEntry(null, {
      filename: "dist/bundle.js",
      previous_filename: null,
      status: "modified",
      additions: 9000,
      deletions: 0,
      changes: 9000,
      patch: null,
      patch_truncated: false,
      patch_omitted: true,
      patch_bytes: 0,
      blob_url: "https://github.com/acme/gitpulse/blob/sha/dist/bundle.js",
    });
    expect(omittedLarge.patchState).toBe("truncated");
    expect(omittedLarge.patchOmitted).toBe(true);
    expect(omittedLarge.binary).toBe(false);

    const binary = applyPrFilePatchEntry(null, {
      filename: "assets/icon.png",
      previous_filename: null,
      status: "added",
      additions: 0,
      deletions: 0,
      changes: 0,
      patch: null,
      patch_truncated: false,
      patch_omitted: true,
      patch_bytes: 0,
      blob_url: "https://github.com/acme/gitpulse/blob/sha/assets/icon.png",
    });
    expect(binary.patchState).toBe("binary");
    expect(binary.binary).toBe(true);
  });
});
