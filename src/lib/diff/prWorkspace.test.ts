import { describe, expect, it } from "vitest";
import { splitUnifiedPatch } from "./unifiedPatch";
import { buildSplitRows } from "./rowModel";
import { stepUnviewedFile, viewedFilesStore } from "./viewedFiles";
import {
  buildPrDiffLines,
  buildPrFileRail,
  formatByteCount,
  isPreviewableImagePath,
  prBlobToPreviewSrc,
  prViewedScopeKey,
  resolveCommitBaseOid,
} from "./prWorkspace";

const MULTI_FILE_PATCH = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -1,4 +1,5 @@",
  " export function check() {",
  "-  const a = 1;",
  "+  const a  =  1;",
  "-  return false;",
  "+  return true;",
  "+  // added",
  " }",
  "diff --git a/src/newFile.ts b/src/newFile.ts",
  "new file mode 100644",
  "--- /dev/null",
  "+++ b/src/newFile.ts",
  "@@ -0,0 +1,2 @@",
  "+export const ok = true;",
  "+export const version = 2;",
  "diff --git a/assets/logo.png b/assets/logo.png",
  "Binary files a/assets/logo.png and b/assets/logo.png differ",
].join("\n");

describe("prWorkspace adapters", () => {
  it("builds a FileRail from splitUnifiedPatch with status codes and churn", () => {
    const files = splitUnifiedPatch(MULTI_FILE_PATCH);
    const rail = buildPrFileRail(files);

    expect(rail.source).toBe("commit");
    expect(rail.entries).toHaveLength(3);
    expect(rail.entries[0]).toMatchObject({
      path: "src/auth.ts",
      statusCode: "M",
      additions: 3,
      deletions: 2,
      isStaged: false,
    });
    expect(rail.entries[1]).toMatchObject({
      path: "src/newFile.ts",
      statusCode: "A",
      additions: 2,
      deletions: 0,
    });
    expect(rail.entries[2]).toMatchObject({
      path: "assets/logo.png",
      statusCode: "M",
    });
  });

  it("keys viewed state by repo, PR number, and head or selected commit OID", () => {
    expect(prViewedScopeKey("/repo", 412, "head123", null)).toBe("pr:/repo:412:head123");
    expect(prViewedScopeKey("/repo", 412, "head123", "commit456")).toBe("pr:/repo:412:commit456");

    const scope = prViewedScopeKey("/repo-test", 412, "head999", null);
    viewedFilesStore.clearScope(scope);
    const files = splitUnifiedPatch(MULTI_FILE_PATCH);
    const rail = buildPrFileRail(files);

    viewedFilesStore.setViewed(scope, "src/auth.ts", true);
    const viewed = viewedFilesStore.getSet(scope);
    expect(viewed.has("src/auth.ts")).toBe(true);

    const next = stepUnviewedFile(rail, "src/auth.ts", false, viewed, 1);
    expect(next?.path).toBe("src/newFile.ts");
    viewedFilesStore.clearScope(scope);
  });

  it("resolves base OID for full PR and per-commit inspection", () => {
    const commits = [
      { oid: "1111111", message_headline: "first", author: "ada", authored_date: "" },
      { oid: "2222222", message_headline: "second", author: "ada", authored_date: "" },
    ];
    expect(resolveCommitBaseOid(commits, null, "0000000")).toBe("0000000");
    expect(resolveCommitBaseOid(commits, "1111111", "0000000")).toBe("0000000");
    expect(resolveCommitBaseOid(commits, "2222222", "0000000")).toBe("1111111");
  });

  it("builds split rows and collapses whitespace-only changes when ignoreWhitespace is enabled", () => {
    const files = splitUnifiedPatch(MULTI_FILE_PATCH);
    const authFile = files[0];

    const raw = buildPrDiffLines(authFile, { ignoreWhitespace: false });
    const rawSplit = buildSplitRows(raw.lines);
    const rawDelLines = raw.lines.filter((l) => l.type === "del");
    expect(rawDelLines).toHaveLength(2);
    expect(rawSplit.rows.some((r) => r.kind === "code" && r.left?.type === "del" && r.right?.type === "add")).toBe(
      true,
    );

    const noWs = buildPrDiffLines(authFile, { ignoreWhitespace: true });
    // `const a = 1;` vs `const a  =  1;` collapses to context; `return false;` vs `return true;` stays changed.
    expect(noWs.lines.filter((l) => l.type === "del").map((l) => l.content)).toEqual(["  return false;"]);
    expect(noWs.lines.filter((l) => l.type === "add").map((l) => l.content)).toEqual([
      "  return true;",
      "  // added",
    ]);
  });

  it("classifies previewable image and SVG paths and formats blob previews", () => {
    expect(isPreviewableImagePath("icons/logo.png")).toBe(true);
    expect(isPreviewableImagePath("icons/mark.svg")).toBe(true);
    expect(isPreviewableImagePath("src/app.ts")).toBe(false);

    const png = prBlobToPreviewSrc(
      {
        exists: true,
        is_image: true,
        is_svg: false,
        mime: "image/png",
        byte_size: 128,
        oversized: false,
        base64: "iVBORw0KGgo=",
      },
      "logo.png",
      "dark",
    );
    expect(png.src).toBe("data:image/png;base64,iVBORw0KGgo=");
    expect(png.error).toBeNull();

    const oversized = prBlobToPreviewSrc(
      {
        exists: true,
        is_image: true,
        is_svg: false,
        mime: "image/png",
        byte_size: 5 * 1024 * 1024,
        oversized: true,
      },
      "huge.png",
      "dark",
    );
    expect(oversized.src).toBeNull();
    expect(oversized.error).toContain("5.0 MB");

    expect(formatByteCount(512)).toBe("512 B");
    expect(formatByteCount(2048)).toBe("2.0 KB");
  });
});
