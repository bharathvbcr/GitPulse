import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PullRequestCreate from "./PullRequestCreate.svelte";

const dir = dirname(fileURLToPath(import.meta.url));
const prCreateSource = readFileSync(join(dir, "PullRequestCreate.svelte"), "utf8");
const githubPanelSource = readFileSync(join(dir, "..", "GitHubPanel.svelte"), "utf8");

describe("PullRequestCreate preflight branch push", () => {
  it("shows an unpushed-branch notice and Push branch and open PR button when hasUpstream is false", () => {
    const { body } = render(PullRequestCreate, {
      props: {
        repoPath: "/repo",
        slug: "acme/app",
        headBranch: "feat/new-flow",
        hasUpstream: false,
        defaultBase: "main",
        onCreated: () => {},
        onCancel: () => {},
      },
    });

    expect(body).toContain("data-unpushed-branch-notice");
    expect(body).toContain("feat/new-flow");
    expect(body).toContain("no upstream");
    expect(body).toContain("Push branch and open PR");
    expect(body).not.toContain("Open pull request…");
  });

  it("shows the standard Open pull request button without unpushed notice when hasUpstream is true", () => {
    const { body } = render(PullRequestCreate, {
      props: {
        repoPath: "/repo",
        slug: "acme/app",
        headBranch: "feat/pushed",
        hasUpstream: true,
        defaultBase: "main",
        onCreated: () => {},
        onCancel: () => {},
      },
    });

    expect(body).not.toContain("data-unpushed-branch-notice");
    expect(body).toContain("Open pull request…");
    expect(body).not.toContain("Push branch and open PR");
  });

  it("wires current branch upstream status from GitHubPanel into PullRequestCreate", () => {
    expect(githubPanelSource).toContain("currentBranchHasUpstream");
    expect(githubPanelSource).toContain("hasUpstream={currentBranchHasUpstream}");
  });

  it("pushes through repoStore.push only on submit and aborts before confirmAndRunPrAction on failure", () => {
    // Must not auto-push on form open ($effect / onMount).
    expect(prCreateSource).not.toContain("$effect(");
    expect(prCreateSource).not.toContain("onMount(");

    const submitStart = prCreateSource.indexOf("async function submit()");
    expect(submitStart).toBeGreaterThan(-1);
    const submitBody = prCreateSource.slice(submitStart, prCreateSource.indexOf("</script>", submitStart));

    const pushCall = submitBody.indexOf("await repoStore.push(undefined, headBranch)");
    const prCall = submitBody.indexOf("await confirmAndRunPrAction(");
    expect(pushCall).toBeGreaterThan(-1);
    expect(prCall).toBeGreaterThan(pushCall);

    // On push failure or secret-scan block, returns early without calling confirmAndRunPrAction
    // and without clearing title or body state.
    const between = submitBody.slice(pushCall, prCall);
    expect(between).toContain("if (!pushed.ok)");
    expect(between).toContain("return;");
    expect(between).not.toContain('title = ""');
    expect(between).not.toContain('body = ""');
  });
});
