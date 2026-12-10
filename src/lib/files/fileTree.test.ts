import { describe, expect, it } from "vitest";
import {
  ancestorsOf,
  buildFileTree,
  flattenFileTree,
  isValidRelativePath,
  joinWorktreePath,
  parentDirectoryRowIndex,
  type FileRow,
} from "./fileTree";

const rowsOf = (paths: string[], collapsed: (p: string) => boolean = () => false): FileRow[] =>
  flattenFileTree(buildFileTree(paths), collapsed);

describe("buildFileTree", () => {
  it("nests segments and separates root files", () => {
    const tree = buildFileTree(["src/lib/a.ts", "src/b.ts", "README.md"]);
    expect(tree.files).toEqual(["README.md"]);
    expect(tree.dirs).toHaveLength(1);
    const src = tree.dirs[0];
    expect(src).toMatchObject({ name: "src", path: "src" });
    expect(src.files).toEqual(["src/b.ts"]);
    expect(src.dirs[0]).toMatchObject({ name: "lib", path: "src/lib" });
    expect(src.dirs[0].files).toEqual(["src/lib/a.ts"]);
  });

  it("sorts dirs before same-named files and uses one collator per level", () => {
    // "report" the dir vs "report" the file cannot coexist in git, but the
    // merge ordering must still be deterministic when names tie.
    const rows = rowsOf(["docs/guide.md", "docs/api.md", "a.txt"]);
    // One shared collator per level: root children sort by name regardless of
    // kind, so the file "a.txt" precedes the dir "docs".
    expect(rows.map((r) => r.path)).toEqual(["a.txt", "docs", "docs/api.md", "docs/guide.md"]);
  });

  it("rejects traversal escapes instead of coercing them into rows", () => {
    const hostile = [
      "/absolute/path.txt",
      "..",
      "../escape.txt",
      "a/./b.txt",
      "a/../b.txt",
      "double//slash.txt",
      "trailing/",
      "",
      "   ",
      "\\\\windows\\\\path",
      // Windows drive letters are absolute in spirit even after slash
      // normalization; accepting one fabricates a phantom "C:" dir.
      "C:/evil/payload.txt",
      "c:/relative-looking.txt",
      42 as unknown as string,
      null as unknown as string,
    ];
    const tree = buildFileTree(hostile);
    expect(tree.dirs).toHaveLength(0);
    expect(tree.files).toHaveLength(0);
  });

  it("never fabricates ancestors for absolute or drive-qualified paths", () => {
    expect(ancestorsOf("C:/x/y.txt")).toEqual([]);
    expect(ancestorsOf("/etc/passwd")).toEqual([]);
    expect(ancestorsOf("a/b/c.txt")).toEqual(["a", "a/b"]);
  });

  it("keeps well-formed siblings of rejected entries", () => {
    const tree = buildFileTree(["../evil", "keep/me.txt", "./dot", "ok.txt"]);
    expect(tree.files).toEqual(["ok.txt"]);
    expect(tree.dirs.map((d) => d.path)).toEqual(["keep"]);
    expect(tree.dirs[0].files).toEqual(["keep/me.txt"]);
  });

  it("backslashes normalize to forward slashes for nesting", () => {
    const tree = buildFileTree(["src\\lib\\x.rs"]);
    expect(tree.dirs[0].path).toBe("src");
    expect(tree.dirs[0].dirs[0].files).toEqual(["src/lib/x.rs"]);
  });

  it("lets a dir slot win over a later file claim at the same name", () => {
    const tree = buildFileTree(["weird/file.txt", "weird"]);
    const weird = tree.dirs.find((d) => d.name === "weird");
    expect(weird?.files).toEqual(["weird/file.txt"]);
    expect(tree.files).not.toContain("weird");
  });

  it("is deterministic across reruns (identical JSON)", () => {
    const paths = ["z/y.ts", "a/b/c.ts", "a/d.txt"];
    expect(JSON.stringify(buildFileTree(paths))).toBe(JSON.stringify(buildFileTree([...paths])));
  });
});

describe("flattenFileTree", () => {
  it("assigns depth by nesting and stable keyed identities", () => {
    const rows = rowsOf(["src/lib/deep.ts", "top.ts"]);
    expect(rows.map((r) => [r.kind, r.depth])).toEqual([
      ["dir", 0],
      ["dir", 1],
      ["file", 2],
      ["file", 0],
    ]);
    const keys = new Set(rows.map((r) => r.key));
    expect(keys.size).toBe(rows.length);
  });

  it("collapsing a dir hides its entire subtree but keeps the dir row", () => {
    const rows = rowsOf(["src/lib/a.ts", "src/lib/sub/b.ts", "src/main.rs"], (p) => p === "src/lib");
    // The collapsed dir row stays in place among its sorted siblings; only
    // the subtree beneath it disappears.
    expect(rows.map((r) => r.path)).toEqual(["src", "src/lib", "src/main.rs"]);
  });

  it("interleaves dirs and files alphabetically at each level", () => {
    const rows = rowsOf(["m/alpha/x.txt", "beta.txt", "m/zeta.txt"]);
    // Root level: beta.txt < m. Inside m: alpha(dir) < zeta.txt(file).
    expect(rows.map((r) => r.name)).toEqual(["beta.txt", "m", "alpha", "x.txt", "zeta.txt"]);
  });

  it("flattens hand-constructed FileTree values via the two-pointer merge fallback", () => {
    // Hand-constructed trees are absent from the internal WeakMap cache and
    // must still interleave dirs and files identically (with dir winning ties).
    const handBuilt = {
      dirs: [
        { name: "alpha", path: "alpha", dirs: [], files: ["alpha/z.ts"] },
        { name: "same", path: "same", dirs: [], files: ["same/inside.ts"] },
        { name: "zeta", path: "zeta", dirs: [], files: [] },
      ],
      files: ["a.ts", "beta.ts", "same", "zz.ts"],
    };
    const expanded = flattenFileTree(handBuilt, () => false);
    expect(expanded.map((r) => `${r.kind}:${r.path}@${r.depth}`)).toEqual([
      "file:a.ts@0",
      "dir:alpha@0",
      "file:alpha/z.ts@1",
      "file:beta.ts@0",
      "dir:same@0",
      "file:same/inside.ts@1",
      "file:same@0",
      "dir:zeta@0",
      "file:zz.ts@0",
    ]);
    const collapsed = flattenFileTree(handBuilt, (p) => p === "alpha");
    expect(collapsed.map((r) => r.path)).not.toContain("alpha/z.ts");
    expect(collapsed.map((r) => r.path)).toContain("alpha");
  });

  it("matches Intl.Collator ordering across ASCII, numeric runs, punctuation, and Unicode", () => {
    const reference = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
    const names = [
      "a",
      "A",
      "a.ts",
      "a-1.ts",
      "a-2.ts",
      "a-10.ts",
      "a-01.ts",
      "a-001.ts",
      "a_1.ts",
      "a 1.ts",
      "a1.ts",
      "a100000000000000000001.ts",
      "a100000000000000000002.ts",
      "file0.ts",
      "file00.ts",
      "file1.ts",
      "file2.ts",
      "file10.ts",
      "File20.ts",
      "file-a.ts",
      "file.ts",
      "file_a.ts",
      "0index.ts",
      "9index.ts",
      "10index.ts",
      "a\u0301",
      "a\u0301b",
      "ab",
      "b",
      "café",
      "cafe",
      "cafe\u0301",
      "données",
      "日本語",
      "README.md",
      "readme.txt",
      ".env",
      "..hidden",
      "z-dir",
    ];
    // Deduplicate case/base-equal pairs for strict sort comparison, and test
    // pairwise ordering on distinct names inside a nested directory and at root.
    const uniqueForTree = names.filter((n) => n !== "A" && n !== "a-01.ts" && n !== "a-001.ts" && n !== "file00.ts" && n !== "a\u0301" && n !== "cafe\u0301");
    const expected = [...uniqueForTree].sort(reference.compare);

    const rootTree = buildFileTree(uniqueForTree);
    expect(rootTree.files).toEqual(expected);

    const nestedTree = buildFileTree(uniqueForTree.map((n) => `dir/${n}`));
    expect(nestedTree.dirs[0].files).toEqual(expected.map((n) => `dir/${n}`));

    // Also verify every name with combining marks / leading zeros / case ties
    // sorts identically to reference when placed in a directory with siblings.
    const combiningSet = ["a\u0301b.txt", "aa.txt", "ab.txt", "b.txt", "café.txt", "cafe.txt", "file01a.ts", "file1b.ts"];
    const combiningExpected = [...combiningSet].sort(reference.compare);
    expect(buildFileTree(combiningSet).files).toEqual(combiningExpected);
  });

  it("validates single-pass path edge cases identically", () => {
    expect(isValidRelativePath(".gitignore")).toBe(true);
    expect(isValidRelativePath("src/.env")).toBe(true);
    expect(isValidRelativePath("src/..hidden")).toBe(true);
    expect(isValidRelativePath("src\\nested\\file.ts")).toBe(true);
    expect(isValidRelativePath("日本語/café.txt")).toBe(true);
    expect(isValidRelativePath("\u00a0\t\n")).toBe(false);
    expect(isValidRelativePath("C:\\Windows\\System32")).toBe(false);
    expect(isValidRelativePath("a/b/")).toBe(false);
    expect(isValidRelativePath("a\\b\\")).toBe(false);
    expect(isValidRelativePath("a/./b")).toBe(false);
    expect(isValidRelativePath("a\\..\\b")).toBe(false);
  });
});

describe("ancestorsOf", () => {
  it("returns nearest-last ancestor dirs", () => {
    expect(ancestorsOf("a/b/c.txt")).toEqual(["a", "a/b"]);
    expect(ancestorsOf("root.txt")).toEqual([]);
    // A leading slash is not a repo-relative ancestor boundary.
    expect(ancestorsOf("/etc/passwd")).toEqual([]);
  });
});

describe("parentDirectoryRowIndex", () => {
  it("selects the exact parent directory in a hierarchical listing", () => {
    const rows = rowsOf(["src/lib/deep.ts", "src/main.ts", "top.ts"]);
    const child = rows.findIndex((row) => row.path === "src/lib/deep.ts");
    expect(parentDirectoryRowIndex(rows, child)).toBe(
      rows.findIndex((row) => row.kind === "dir" && row.path === "src/lib"),
    );
  });

  it("does not jump to an unrelated file when flat sorting removes directory rows", () => {
    const flatSorted: FileRow[] = [
      { kind: "file", key: "f:a/root.ts", path: "a/root.ts", name: "root.ts", depth: 1 },
      { kind: "file", key: "f:z/child.ts", path: "z/child.ts", name: "child.ts", depth: 1 },
    ];
    expect(parentDirectoryRowIndex(flatSorted, 1)).toBe(-1);
  });
});

describe("joinWorktreePath", () => {
  it("joins a repo root to a validated relative path", () => {
    expect(joinWorktreePath("/Users/acme/repo", "src/a.ts")).toBe("/Users/acme/repo/src/a.ts");
    expect(joinWorktreePath("/Users/acme/repo/", "README.md")).toBe("/Users/acme/repo/README.md");
  });

  it("refuses traversal, absolute, and empty inputs", () => {
    expect(joinWorktreePath("/repo", "../escape.ts")).toBeNull();
    expect(joinWorktreePath("/repo", "/etc/passwd")).toBeNull();
    expect(joinWorktreePath("", "a.ts")).toBeNull();
    expect(joinWorktreePath("/repo", "")).toBeNull();
    expect(isValidRelativePath("src/a.ts")).toBe(true);
    expect(isValidRelativePath("../x")).toBe(false);
  });
});
