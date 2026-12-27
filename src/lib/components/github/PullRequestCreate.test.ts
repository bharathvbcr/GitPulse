// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import PullRequestCreate from "./PullRequestCreate.svelte";

const source = readFileSync(new URL("./PullRequestCreate.svelte", import.meta.url), "utf8");
const panel = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");

function form(unpublished: boolean): string {
  return render(PullRequestCreate, {
    props: {
      repoPath: "/repo",
      repository: "acme/app",
      headBranch: "feat/new",
      unpublished,
      defaultBase: "main",
      onCreated: () => {},
      onCancel: () => {},
    },
  }).body;
}

describe("PullRequestCreate from a branch that is not on a remote", () => {
  it("offers to push the branch first, and only for such a branch", () => {
    const unpublished = form(true);
    expect(unpublished).toContain("does not track an existing remote branch");
    expect(unpublished).toContain("Push it before opening the pull request");
    expect(unpublished).toContain("Push and open pull request…");

    const published = form(false);
    expect(published).not.toContain("does not track an existing remote branch");
    expect(published).toContain("Open pull request…");
    expect(published).not.toContain("Push and open");
  });

  it("hands the push to the confirmed action, for the repository the form was sent in", () => {
    const submit = source.slice(source.indexOf("async function submit()"), source.indexOf("</script>"));
    // Never called from here directly: confirmAndRunPrAction runs it after the yes.
    expect(submit).not.toContain("repoStore.push(");
    expect(submit).toContain("publishing ? { publish: () => publish(branch, target) }");
    expect(submit.indexOf("repoStore.captureTarget()")).toBeLessThan(submit.indexOf("await "));
    expect(source).toContain("repoStore.push(undefined, undefined, false, target)");
    // The pull request opens in that same repository, whatever tab is active by then.
    for (const captured of ["const repo = repoPath;", "const shownRepository = repository;"]) {
      expect(submit).toContain(captured);
      expect(submit.indexOf(captured)).toBeLessThan(submit.indexOf("await "));
    }
    expect(submit).toMatch(/confirmAndRunPrAction\(\s*repo,/);
    expect(submit).toMatch(/\},\s*shownRepository,\s*\{ headBranch: branch/);
  });

  it("is told by the panel when the checked-out branch tracks nothing or lost its remote branch", () => {
    expect(panel).toContain("(!currentBranchInfo.upstream || currentBranchInfo.is_gone)");
    expect(panel).toContain("unpublished={currentUnpublished}");
  });
});
