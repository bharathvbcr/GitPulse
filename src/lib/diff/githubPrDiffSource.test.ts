import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import type { PullRequestDetail, PullRequestDiff, PullRequestFileBlobs } from "../github/types";
import { splitPatchByFile } from "./dataSource";
import { createGitHubPrDiffSource, GITHUB_PR_CAPABILITIES } from "./githubPrDiffSource";
import { repoStore } from "../stores/repoStore";
import { graphStore } from "../stores/graphStore";
import DiffViewer from "../components/DiffViewer.svelte";

const invokeMock = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

const SAMPLE_MULTI_FILE_PATCH = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -1,3 +1,4 @@",
  " export function verify(token: string) {",
  "-  return token.length > 0;",
  "+  if (!token) return false;",
  "+  return token.startsWith('gp_');",
  " }",
  "diff --git a/src/newFile.ts b/src/newFile.ts",
  "new file mode 100644",
  "index 0000000..3333333",
  "--- /dev/null",
  "+++ b/src/newFile.ts",
  "@@ -0,0 +1,2 @@",
  "+export const VERSION = 1;",
  "+export const READY = true;",
  "diff --git a/assets/logo.png b/assets/logo.png",
  "index 4444444..5555555 100644",
  "Binary files a/assets/logo.png and b/assets/logo.png differ",
].join("\n");

const SAMPLE_COMMIT_PATCH = [
  "diff --git a/src/auth.ts b/src/auth.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth.ts",
  "+++ b/src/auth.ts",
  "@@ -1,2 +1,3 @@",
  " export function verify(token: string) {",
  "+  if (!token) return false;",
  " }",
].join("\n");

function makeDetail(overrides: Partial<PullRequestDetail> = {}): PullRequestDetail {
  return {
    number: 412,
    title: "Unify DiffViewer adapter",
    state: "OPEN",
    is_draft: false,
    author: "bharath",
    head_ref: "feat/unify-diff-viewer",
    base_ref: "main",
    head_oid: "aaaa1111bbbb2222cccc3333dddd4444eeee5555",
    base_oid: "0000111122223333444455556666777788889999",
    url: "https://github.com/org/repo/pull/412",
    body: "Unifies PR diff review",
    body_truncated: false,
    additions: 4,
    deletions: 1,
    changed_files: 3,
    mergeable: "MERGEABLE",
    merge_state: "CLEAN",
    review_decision: "",
    ci_status: "success",
    commits: [
      {
        oid: "1111111111111111111111111111111111111111",
        message_headline: "Add DiffDataSource interface",
        author: "bharath",
        committed_date: "2026-06-01T10:00:00Z",
      },
      {
        oid: "aaaa1111bbbb2222cccc3333dddd4444eeee5555",
        message_headline: "Mount DiffViewer in PullRequestDetail",
        author: "bharath",
        committed_date: "2026-06-01T11:00:00Z",
      },
    ],
    ...overrides,
  };
}

describe("splitPatchByFile", () => {
  it("splits multi-file patches into per-file sections with statuses and counts", () => {
    const sections = splitPatchByFile(SAMPLE_MULTI_FILE_PATCH);
    expect(sections).toHaveLength(3);

    expect(sections[0].entry).toMatchObject({
      path: "src/auth.ts",
      statusCode: "M",
      additions: 2,
      deletions: 1,
      isStaged: false,
    });
    expect(sections[0].patch).toContain("diff --git a/src/auth.ts b/src/auth.ts");
    expect(sections[0].patch).not.toContain("src/newFile.ts");

    expect(sections[1].entry).toMatchObject({
      path: "src/newFile.ts",
      statusCode: "A",
      additions: 2,
      deletions: 0,
    });

    expect(sections[2].entry).toMatchObject({
      path: "assets/logo.png",
      statusCode: "M",
      additions: 0,
      deletions: 0,
    });
  });

  it("handles renames and deletions cleanly", () => {
    const patch = [
      "diff --git a/old.ts b/new.ts",
      "similarity index 90%",
      "rename from old.ts",
      "rename to new.ts",
      "--- a/old.ts",
      "+++ b/new.ts",
      "@@ -1 +1 @@",
      "-old",
      "+new",
      "diff --git a/gone.ts b/gone.ts",
      "deleted file mode 100644",
      "--- a/gone.ts",
      "+++ /dev/null",
      "@@ -1 +0,0 @@",
      "-bye",
    ].join("\n");

    const sections = splitPatchByFile(patch);
    expect(sections).toHaveLength(2);
    expect(sections[0].entry).toMatchObject({ path: "new.ts", statusCode: "R", additions: 1, deletions: 1 });
    expect(sections[1].entry).toMatchObject({ path: "gone.ts", statusCode: "D", additions: 0, deletions: 1 });
  });
});

describe("GitHubPrDiffSource", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("exposes read-only remote capabilities with all local-only features disabled", () => {
    expect(GITHUB_PR_CAPABILITIES).toEqual({
      localMutations: false,
      canStage: false,
      canOpenInEditor: false,
      supportsCodeintel: false,
      supportsIgnoreWhitespace: false,
      supportsExpandContext: false,
      supportsTurns: false,
      supportsPopout: false,
      supportsCompare: false,
      supportsWorkingTree: false,
    });
  });

  it("fetches PR diff strictly on demand, caches per PR and per commit OID, and never mutates local stores", async () => {
    const repoBefore = get(repoStore);
    const graphBefore = get(graphStore);

    invokeMock.mockImplementation(async (cmd: string, args: Record<string, unknown>) => {
      if (cmd === "cmd_github_pr_diff") {
        return {
          patch: SAMPLE_MULTI_FILE_PATCH,
          truncated: false,
          total_bytes: SAMPLE_MULTI_FILE_PATCH.length,
        } satisfies PullRequestDiff;
      }
      if (cmd === "cmd_github_pr_commit_diff") {
        expect(args.commitOid).toBe("1111111111111111111111111111111111111111");
        return {
          patch: SAMPLE_COMMIT_PATCH,
          truncated: false,
          total_bytes: SAMPLE_COMMIT_PATCH.length,
        } satisfies PullRequestDiff;
      }
      throw new Error(`Unexpected command: ${cmd}`);
    });

    const source = createGitHubPrDiffSource({
      repoPath: "/workspace/repo",
      number: 412,
      detail: makeDetail(),
    });

    // Zero eager network calls on construction.
    expect(invokeMock).toHaveBeenCalledTimes(0);

    // First on-demand load fetches whole PR diff.
    await source.ensureLoaded();
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_github_pr_diff", {
      repoPath: "/workspace/repo",
      number: 412,
    });

    const st1 = get(source.state);
    expect(st1.rail.entries.map((e) => e.path)).toEqual([
      "src/auth.ts",
      "src/newFile.ts",
      "assets/logo.png",
    ]);
    expect(st1.selectedFilePath).toBe("src/auth.ts");
    expect(st1.selectedDiff).toContain("diff --git a/src/auth.ts b/src/auth.ts");
    expect(st1.selectedDiff).not.toContain("src/newFile.ts");
    expect(st1.changeLabel).toBe("PR #412 · All commits (2)");
    expect(st1.commits).toHaveLength(2);

    // Switching files uses the cached parsed patch without another IPC call.
    source.openRailEntry(st1.rail.entries[1]);
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(get(source.state).selectedFilePath).toBe("src/newFile.ts");
    expect(get(source.state).selectedDiff).toContain("export const VERSION = 1;");

    // Selecting a commit fetches cmd_github_pr_commit_diff once and caches it.
    await source.selectCommit!("1111111111111111111111111111111111111111");
    expect(invokeMock).toHaveBeenCalledTimes(2);
    expect(get(source.state).selectedCommitId).toBe("1111111111111111111111111111111111111111");
    expect(get(source.state).rail.entries).toHaveLength(1);
    expect(get(source.state).changeLabel).toContain("Add DiffDataSource interface");

    // Switching back to All commits hits cache (no extra IPC).
    await source.selectCommit!(null);
    expect(invokeMock).toHaveBeenCalledTimes(2);
    expect(get(source.state).rail.entries).toHaveLength(3);

    // Switching back to the same commit hits cache (no extra IPC).
    await source.selectCommit!("1111111111111111111111111111111111111111");
    expect(invokeMock).toHaveBeenCalledTimes(2);

    // Global repoStore and graphStore remain completely untouched.
    expect(get(repoStore)).toEqual(repoBefore);
    expect(get(graphStore)).toEqual(graphBefore);

    source.dispose();
  });

  it("fetches and caches remote image blobs on demand via cmd_github_pr_file_blobs", async () => {
    invokeMock.mockResolvedValue({
      old_blob: { data_base64: "b2xk", mime: "image/png", size: 3 },
      new_blob: { data_base64: "bmV3", mime: "image/png", size: 3 },
      old_error: null,
      new_error: null,
    } satisfies PullRequestFileBlobs);

    const source = createGitHubPrDiffSource({
      repoPath: "/workspace/repo",
      number: 412,
      detail: makeDetail(),
    });

    const first = await source.loadImageBlobs("assets/logo.png", null, null);
    expect(first.oldSide.blob?.mime).toBe("image/png");
    expect(first.newSide.blob?.data_base64).toBe("bmV3");
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenCalledWith("cmd_github_pr_file_blobs", {
      repoPath: "/workspace/repo",
      number: 412,
      filePath: "assets/logo.png",
      baseRef: "0000111122223333444455556666777788889999",
      headRef: "aaaa1111bbbb2222cccc3333dddd4444eeee5555",
    });

    // Second request for same file & refs returns cached result.
    const second = await source.loadImageBlobs("assets/logo.png", null, null);
    expect(second).toEqual(first);
    expect(invokeMock).toHaveBeenCalledTimes(1);

    source.dispose();
  });

  it("renders DiffViewer with GitHubPrDiffSource without local-only controls", async () => {
    invokeMock.mockResolvedValue({
      patch: SAMPLE_MULTI_FILE_PATCH,
      truncated: false,
      total_bytes: SAMPLE_MULTI_FILE_PATCH.length,
    } satisfies PullRequestDiff);

    const source = createGitHubPrDiffSource({
      repoPath: "/workspace/repo",
      number: 412,
      detail: makeDetail(),
    });
    await source.ensureLoaded();

    const { body } = render(DiffViewer, {
      props: {
        source,
        onBack: () => {},
        backLabel: "PR #412",
      },
    });

    // PR chrome & unified diff features are rendered.
    expect(body).toContain("PR #412");
    expect(body).toContain("src/auth.ts");
    expect(body).toContain("Commits");
    expect(body).toContain("Next unviewed");
    expect(body).toContain("Split");
    expect(body).toContain("Unified");

    // Local-only controls are gated out.
    expect(body).not.toContain("Open file in editor");
    expect(body).not.toContain("Open diff viewer in a separate window");
    expect(body).not.toContain("Ignore whitespace");
    expect(body).not.toContain("Stage hunk");
    expect(body).not.toContain("Unstage hunk");
    expect(body).not.toContain("Stage selected lines");

    source.dispose();
  });
});
