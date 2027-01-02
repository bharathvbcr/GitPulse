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
    expect(submit).toContain("to ? { publish: { to, push: () => publish(branch, to, target) } }");
    expect(submit.indexOf("repoStore.captureTarget()")).toBeLessThan(submit.indexOf("await "));
    // The pull request opens in that same repository, whatever tab is active by then.
    for (const captured of ["const repo = repoPath;", "const shownRepository = repository;"]) {
      expect(submit).toContain(captured);
      expect(submit.indexOf(captured)).toBeLessThan(submit.indexOf("await "));
    }
    expect(submit).toMatch(/confirmAndRunPrAction\(\s*repo,/);
    expect(submit).toMatch(/\},\s*shownRepository,\s*\{ headBranch: branch/);
  });

  it("reads the preflight of the chosen branch, and pushes that one", () => {
    expect(source).toContain("headRef: effectiveHead,");
    const publish = source.slice(source.indexOf("async function publish("), source.indexOf("async function submit()"));
    expect(publish).toContain("repoStore.push(to.remote, branch, false, target, to)");
  });

  it("asks once where the branch is pushed, before the confirmation, and uses that for the push and the head", () => {
    const submit = source.slice(source.indexOf("async function submit()"), source.indexOf("</script>"));
    const asked = submit.indexOf("await readPushDestination(repo, branch)");
    expect(asked).toBeGreaterThan(-1);
    expect(asked).toBeLessThan(submit.indexOf("await confirmAndRunPrAction("));
    expect(source.split("readPushDestination(").length - 1).toBe(1);
    expect(submit).toContain("...(to ? { head_remote: to.remote } : {})");
    // No destination, no push and no pull request.
    const refused = submit.slice(asked, submit.indexOf("const to = pushTo;"));
    expect(refused).toContain("Nothing was pushed.");
    expect(refused).toContain("return;");
  });

  it("is told by the panel when the checked-out branch tracks nothing or lost its remote branch", () => {
    expect(panel).toContain("(!currentBranchInfo.upstream || currentBranchInfo.is_gone)");
    expect(panel).toContain("unpublished={currentUnpublished}");
  });

  it("renders searchable head/base pickers, commit/AI fill buttons, and reviewer/label/assignee inputs", () => {
    const html = form(false);
    expect(html).toContain('aria-label="Head branch"');
    expect(html).toContain('list="pr-create-head-branches"');
    expect(html).toContain('aria-label="Base branch"');
    expect(html).toContain('list="pr-create-base-branches"');
    expect(html).toContain('data-testid="pr-create-fill-commits"');
    expect(html).toContain('data-testid="pr-create-generate-ai"');
    expect(html).toContain('data-testid="pr-create-metadata"');
    expect(html).toContain('aria-label="Reviewers"');
    expect(html).toContain('aria-label="Labels"');
    expect(html).toContain('aria-label="Assignees"');
    expect(source).toContain('"cmd_list_branches"');
    expect(source).toContain('"cmd_github_pr_templates"');
    expect(source).toContain('"cmd_github_pr_fill_from_commits"');
    expect(source).toContain('"cmd_github_generate_pr_draft"');
  });

  it("wires opt-in pre-open Manvi review for the local base..head range", () => {
    expect(source).toContain("ManviReviewSection");
    expect(source).toContain("branchReview=");
  });

  it("adapts labels and metadata inputs for GitLab merge requests and never calls Bitbucket PRs MRs", () => {
    const gitlabHtml = render(PullRequestCreate, {
      props: {
        repoPath: "/repo",
        repository: "gitlab.com/acme/app",
        forgeKind: "git_lab",
        headBranch: "feat/gl",
        unpublished: false,
        defaultBase: "main",
        onCreated: () => {},
        onCancel: () => {},
      },
    }).body;
    expect(gitlabHtml).toContain("Open merge request…");
    expect(gitlabHtml).toContain('aria-label="Merge Request title"');
    expect(gitlabHtml).toContain('aria-label="Labels"');
    expect(gitlabHtml).not.toContain('aria-label="Reviewers"');
    expect(gitlabHtml).not.toContain('aria-label="Assignees"');

    // Remote panel banner must use forgePrNoun (Pull Requests for Bitbucket, Merge Requests for GitLab).
    expect(panel).toContain("Open {forgeKindLabel(discoveredForge.kind)} {forgePrNoun(discoveredForge.kind)}s");
    expect(panel).not.toContain("Open {forgeKindLabel(discoveredForge.kind)} MRs");
    expect(panel).toContain("{#if capabilities.create}");
    expect(panel).toContain("{#if capabilities.view_detail}");
  });
});
