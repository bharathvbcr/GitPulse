import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import ReviewCommentsDrawer from "./ReviewCommentsDrawer.svelte";
import { reviewCommentsStore } from "../diff/reviewComments";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "ReviewCommentsDrawer.svelte"),
  "utf8",
);

const SCOPE = "mavi:test-drawer-scope";

describe("ReviewCommentsDrawer", () => {
  afterEach(() => {
    reviewCommentsStore.clearScope(SCOPE);
  });

  it("compiles with zero Svelte warnings and stays decoupled from repoStore and maviStore", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "ReviewCommentsDrawer.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).not.toContain("repoStore");
    expect(source).not.toContain("maviStore");
  });

  it("renders nothing when the scope has no pending comments", () => {
    const { body } = render(ReviewCommentsDrawer, {
      props: {
        scopeKey: SCOPE,
        onDispatch: () => {},
      },
    });
    expect(body).not.toContain('data-testid="review-comments-drawer"');
  });

  it("lists pending comments with file:line anchors, edit/remove controls, and dispatch button", () => {
    reviewCommentsStore.add({
      scopeKey: SCOPE,
      filePath: "src/lib/mavi/store.svelte.ts",
      startLine: 745,
      endLine: 748,
      side: "new",
      snippet: "+pendingRetry.add(id);",
      note: "Preserve attachments when retrying",
    });
    reviewCommentsStore.add({
      scopeKey: SCOPE,
      filePath: "src/lib/diff/reviewComments.ts",
      startLine: 138,
      endLine: 138,
      side: "new",
      note: "Cap snippet preview to 12 lines",
    });

    const { body } = render(ReviewCommentsDrawer, {
      props: {
        scopeKey: SCOPE,
        dispatchLabel: (n: number) => `Send ${n} comments to thread`,
        onDispatch: () => {},
        onSelectComment: () => {},
      },
    });

    expect(body).toContain('data-testid="review-comments-drawer"');
    expect(body).toContain("Review comments (2)");
    expect(body).toContain("store.svelte.ts:745-748");
    expect(body).toContain("Preserve attachments when retrying");
    expect(body).toContain("reviewComments.ts:138");
    expect(body).toContain("Cap snippet preview to 12 lines");
    expect(body).toContain('data-testid="review-comment-edit"');
    expect(body).toContain('data-testid="review-comment-remove"');
    expect(body).toContain('data-testid="review-comments-clear"');
    expect(body).toContain("Send 2 comments to thread");
  });
});
