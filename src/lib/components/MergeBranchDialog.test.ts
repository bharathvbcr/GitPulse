import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MergeBranchDialog from "./MergeBranchDialog.svelte";
import type { MergeRequest } from "../branches/mergeSelection";

const source = readFileSync(new URL("./MergeBranchDialog.svelte", import.meta.url), "utf8");

function makeRequest(overrides: Partial<MergeRequest> = {}): MergeRequest {
  return {
    repoPath: "/repo",
    targetBranch: "main",
    sourceRef: "refs/heads/feature",
    mode: "squash",
    ...overrides,
  };
}

function inputTagById(html: string, id: string): string {
  const escaped = id.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = new RegExp(`<input\\b[^>]*id="${escaped}"[^>]*>`).exec(html)?.[0];
  if (!match) throw new Error(`No <input id="${id}"> found in rendered HTML`);
  return match;
}

describe("MergeBranchDialog custom message and no-commit controls", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "MergeBranchDialog.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("renders commit message input and Stage without committing (--no-commit) checkbox enabled for squash and default modes", () => {
    for (const mode of ["default", "no-ff", "squash"] as const) {
      const html = render(MergeBranchDialog, {
        props: { request: makeRequest({ mode }), onClose: () => {} },
      }).body;

      expect(html).toContain("Stage without committing (--no-commit)");
      const msgInput = inputTagById(html, "merge-commit-message");
      const noCommitBox = inputTagById(html, "merge-no-commit");
      expect(msgInput).not.toMatch(/\sdisabled(\s|=|>)/);
      expect(noCommitBox).not.toMatch(/\sdisabled(\s|=|>)/);
    }
  });

  it("disables both the commit message input and the no-commit checkbox when mode is ff-only", () => {
    const html = render(MergeBranchDialog, {
      props: { request: makeRequest({ mode: "ff-only" }), onClose: () => {} },
    }).body;

    const msgInput = inputTagById(html, "merge-commit-message");
    const noCommitBox = inputTagById(html, "merge-no-commit");
    expect(msgInput).toMatch(/\sdisabled(\s|=|>)/);
    expect(noCommitBox).toMatch(/\sdisabled(\s|=|>)/);
  });

  it("disables the commit message input when noCommit is checked", () => {
    expect(source).toContain("let message = $state(\"\");");
    expect(source).toContain("let noCommit = $state(false);");
    expect(source).toMatch(/messageDisabled\s*=\s*\$derived\([^)]*effectiveNoCommit/);
    expect(source).toContain("disabled={messageDisabled}");
  });

  it("forwards trimmed message and noCommit to repoStore.mergeBranch and reports a staged toast when noCommit is true", () => {
    const submitStart = source.indexOf("async function submit()");
    expect(submitStart).toBeGreaterThan(-1);
    const submitBody = source.slice(submitStart, source.indexOf("</script>", submitStart));

    expect(submitBody).toContain("message.trim()");
    expect(submitBody).toContain("repoStore.mergeBranch(mergeRef(chosen), mode,");
    expect(submitBody).toContain("message:");
    expect(submitBody).toContain("noCommit:");
    expect(submitBody).toMatch(/Staged\b/);
  });
});
