import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";

import CodeStackViewer from "./CodeStackViewer.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "CodeStackViewer.svelte"),
  "utf8"
);

describe("CodeStackViewer restack safety", () => {
  it("latches exactly one restack in flight and refuses re-entry", () => {
    // A frontend guard cancel() abandons the await but cannot kill the
    // backend git rebase; only a latch prevents queueing a second one.
    expect(source).toContain("let restackingKey = $state<string | null>(null);");
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("$effect"));
    expect(fn).toContain("if (restackingKey !== null) return;");
    expect(fn).toContain("restackingKey = node.branch_name;");
  });

  it("releases the restack latch on every exit path", () => {
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("$effect"));
    // finally-release, not success-only release.
    expect(fn).toContain("} finally {");
    expect(fn).toContain("restackingKey = null;");
  });

  it("clears the previous restack error before starting a new attempt", () => {
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("$effect"));
    const clearIdx = fn.indexOf("restackError = null;");
    const tryIdx = fn.indexOf("try {");
    expect(clearIdx).toBeGreaterThan(-1);
    expect(tryIdx).toBeGreaterThan(clearIdx);
  });

  it("disables row actions while any restack is in flight", () => {
    expect(source.match(/disabled={restackingKey !== null}/g)?.length).toBeGreaterThanOrEqual(2);
    expect(source).toMatch(/disabled=\{isLoading \|\| restackingKey !== null\}/);
  });

  it("records the harness verdict and journals the action", () => {
    // README contract: mutating verdicts are recorded centrally and surface
    // in the header badge; restack used to bypass both.
    expect(source).toContain('from "../stores/harnessStore"');
    expect(source).toContain("harnessStore.recordVerdict(result.policy, repoPath)");
    expect(source).toMatch(/harnessStore\.recordAction\(\{\s+repoPath,/);
    expect(source).toContain('kind: "restack"');
  });

  it("journals the settled restack before returning stale UI work", () => {
    // Each rebase settles inside runStep, which journals on both paths and
    // holds no liveness check of its own — so a superseded cascade cannot
    // return past a rebase that really ran and leave it out of the journal.
    const body = source.slice(source.indexOf("async function runStep"), source.lastIndexOf("</script>"));
    const step = body.slice(0, body.indexOf("\n  }"));
    expect(step).not.toContain("guard.isLive()");
    const settled = step.indexOf('await invoke("cmd_restack"');
    const successJournal = step.indexOf("harnessStore.recordAction", settled);
    expect(successJournal).toBeGreaterThan(settled);
    const caught = step.indexOf("} catch", successJournal);
    const failureJournal = step.indexOf("harnessStore.recordAction", caught);
    expect(failureJournal).toBeGreaterThan(caught);
    // A failed step still ends the cascade: the error travels up rather than
    // letting the next branch rebase onto a parent that did not move.
    expect(step.slice(failureJournal)).toContain("throw err;");
  });

  it("keeps every rejection routed through the diagnostics reporting seam", () => {
    // Catches (load + restack + submit stack) report through reportPanelError, which
    // formats like formatError and additionally feeds the diagnostics ring.
    expect(source).toContain('from "../diagnostics/report"');
    expect((source.match(/reportPanelError\("stack", err\)/g) ?? []).length).toBe(3);
    expect(source).not.toContain('from "../ui/formatError"');
    expect(source).not.toMatch(/String\(\s*(err|reason|error|e)\s*\)/);
  });
});

describe("CodeStackViewer load correctness", () => {
  it("derives nothing from a frontend branch guess: no defaultStackRoot", () => {
    expect(source).not.toContain("defaultStackRoot");
    // The payload carries the backend-resolved root.
    expect(source).toContain(".default_branch");
  });

  it("tracks repo path AND generation so watcher refreshes reload the stack", () => {
    // Two script blocks exist (module cache + instance); slice the
    // instance block by its closing tag.
    const effectStart = source.indexOf("$effect(() => {\n    const repo");
    const effect = source.slice(effectStart, source.lastIndexOf("</script>"));
    expect(effect).toContain("const repo = $currentRepoPath;");
    expect(effect).toContain("void generation;");
    // Both keys compare by value, so unrelated store emissions do not refetch.
    expect(source).toContain("const generation = $derived($repoStore.generation);");
  });

  it("fetches only while mounted: one effect owns every load, with cleanup, and nothing polls", () => {
    // The backend walk is per refresh, so the frontend must not start one
    // outside the mounted view: loadStack is called from the effect (cancelled
    // by its cleanup), from the Retry button, and after a restack, and no
    // timer or event listener starts it.
    expect(source).not.toMatch(/setInterval|setTimeout|listen\(/);
    const effectStart = source.indexOf("$effect(() => {\n    const repo");
    const effect = source.slice(effectStart, source.lastIndexOf("</script>"));
    expect(effect).toContain("void loadStack(repo);");
    expect(effect).toContain("inflight?.cancel();");
    expect(effect).toMatch(/return \(\) => \{/);
    // WorkView mounts the view lazily, only while the branch-chains detail is open.
    const work = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "WorkView.svelte"), "utf8");
    expect(work).toMatch(/\{#if showStackDetail\}\s*<[^>]*>\s*<LazyView load=\{loadStack\}/);
  });

  it("says out loud how many branches the backend left unresolved", () => {
    expect(source).toContain("unresolvedStackNotice(payload)");
    expect(source).toContain('data-testid="stack-unresolved"');
  });

  it("shows a loading state instead of a false empty state on first fetch", () => {
    expect(source).toContain("{:else if isLoading}");
  });

  it("keys each stack row", () => {
    // Index-suffixed: branch_name alone is not unique across stacked rows that
    // share a name after a restack / rename collision.
    expect(source).toContain("{#each rows as row, i (`${i}:${row.node.branch_name}`)}");
  });
});

describe("CodeStackViewer accessibility", () => {
  it("announces error banners", () => {
    expect((source.match(/role="alert"/g) ?? []).length).toBe(3);
  });

  it("keeps banner text readable in light theme", () => {
    // The tone is a role, resolved per theme by the notice itself, not a
    // palette pair that has to be remembered for light mode.
    expect(source).toContain('class="gp-notice" data-tone="danger"');
    // Page content fills the pane (DESIGN_LANGUAGE 7a): no fixed measure on a banner.
    expect(source).not.toMatch(/gp-notice[^"]*max-w-/);
    expect(source).not.toMatch(/text-rose-|dark:text-/);
  });

  it("marks the busy row for assistive tech", () => {
    expect(source).toContain("aria-busy={restackingKey === node.branch_name}");
  });

  it("renders without a repository (SSR smoke)", () => {
    const { body } = render(CodeStackViewer);
    expect(body).toContain("Stack");
  });

  it("titles the pane Stack", () => {
    expect(source).toContain("\n        Stack\n");
  });
});

describe("CodeStackViewer cascade contracts", () => {
  it("plans the whole subtree from the snapshot on screen, before anything moves", () => {
    // Once a parent is rebased the commit its children were cut from is no
    // longer reachable from it, so the fork points have to be read before the
    // first rewrite — which is the tree the reader was looking at.
    expect(source).toContain("cascadePlan(stackNodes, node.branch_name)");
    expect(source).toContain("forkPoint: step.forkPoint");
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("async function runStep"));
    const plan = fn.indexOf("cascadePlan(");
    const firstInvoke = fn.indexOf("runStep(");
    expect(plan).toBeGreaterThan(-1);
    expect(firstInvoke).toBeGreaterThan(plan);
  });

  it("names every branch a rewrite would touch before running it", () => {
    // "Restack 4 branches" does not tell the reader which four, and this
    // rewrites commits on all of them.
    expect(source).toContain("askConfirm(");
    expect(source).toContain("describeCascade(steps)");
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("async function runStep"));
    expect(fn.indexOf("askConfirm(")).toBeLessThan(fn.indexOf("runStep("));
  });

  it("reports what moved when a cascade stops part-way", () => {
    // Two of four branches rebased and then a failure leaves a repository the
    // reader has to know about; the error alone describes it as if nothing
    // had happened.
    expect(source).toContain("Rebased: ${done.join(\", \")}");
    expect(source).toContain("Still on their old base:");
    expect(source).toContain("No branch was rebased.");
  });

  it("does not erase the partial-cascade report with the reload it triggers", () => {
    // Caught in the real UI: the failure path sets the banner and then calls
    // loadStack, which cleared it — so a half-rebased repository showed a
    // screen saying nothing had happened. Clearing belongs to the next
    // attempt, which does it before its first await; a watcher tick is not
    // an attempt.
    const load = source.slice(source.indexOf("async function loadStack"), source.indexOf("async function restack"));
    expect(load).not.toContain("restackError = null");
    const attempt = source.slice(source.indexOf("async function restack"), source.indexOf("async function runStep"));
    expect(attempt.indexOf("restackError = null;")).toBeLessThan(attempt.indexOf("await runStep("));
  });

  it("reloads the tree once any branch has moved", () => {
    // A stale tree is what a second click would plan its fork points from.
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("async function runStep"));
    const caught = fn.indexOf("} catch");
    expect(fn.indexOf("if (done.length > 0)", caught)).toBeGreaterThan(caught);
  });

  it("draws the hierarchy as a tree rather than a flat list of parent names", () => {
    expect(source).toContain("stackTreeRows(stackNodes)");
    expect(source).toContain("row.depth");
  });

  it("says what the hierarchy cannot see, and lists what it placed nowhere", () => {
    // A branch left behind by a rebase of its parent stops being a child and
    // reappears as its own root. Without saying so, a stack that fell apart
    // reads as a repository that never had one.
    expect(source).toContain("rootlessBranches(stackNodes");
    expect(source).toContain("On no stack (");
    expect(source).toMatch(/only while it sits on its parent's current tip/);
  });

  it("wires Submit Stack force-with-lease checkbox (default false) with target capture and confirmation", () => {
    expect(source).toContain("let forcePushWithLease = $state(false);");
    expect(source).toContain('label="Force-push rewritten branches (--force-with-lease)"');
    const submitFn = source.slice(
      source.indexOf("async function executeSubmitStack"),
      source.indexOf("async function loadStack"),
    );
    const captureIdx = submitFn.indexOf("repoStore.captureTarget()");
    const confirmIdx = submitFn.indexOf("askConfirm(");
    // A diverged branch always pushes with lease; the checkbox extends that
    // to every rewritten branch, so the flag passed is the union of the two.
    expect(submitFn).toContain('const force = forcePushWithLease || item.pushMode === "force_with_lease";');
    const pushIdx = submitFn.indexOf("repoStore.push(undefined, item.branch, force, target)");
    expect(captureIdx).toBeGreaterThan(-1);
    expect(confirmIdx).toBeGreaterThan(captureIdx);
    expect(pushIdx).toBeGreaterThan(confirmIdx);
    expect(submitFn).toContain("destructive: true");
  });
});

describe("CodeStackViewer two-pass stack sync & post-merge sync", () => {
  it("removes manual gh pr edit copy commands in favor of automated backend retargeting", () => {
    expect(source).not.toContain("gh pr edit");
    expect(source).not.toContain("Copy cmd");
    expect(source).toContain('data-testid="stack-retarget-badge"');
    expect(source).toContain('data-testid="stack-sync-passes"');
  });

  it("uses force-with-lease for diverged branches and routes PR mutations through cmd_forge_pr_action", () => {
    expect(source).toContain('item.pushMode === "force_with_lease"');
    expect(source).toContain("repoStore.push(undefined, item.branch, force, target)");
    expect(source).toContain("runForgePrAction(");
    expect(source).toContain("readForgePrBody(");
    expect(source).toContain("discoverForgeRemote(");
    expect(source).toContain("readGitHubContext<GitHubContext>(repoPath)");
  });

  it("provides a Sync Merged workflow that fetches, restacks, retargets, and confirms before deleting local branches", () => {
    expect(source).toContain('data-testid="stack-sync-merged-btn"');
    expect(source).toContain("async function syncMergedStack()");
    expect(source).toContain("repoStore.fetch(");
    expect(source).toContain("planPostMergeSync(");
    expect(source).toContain("Delete merged local branches");
    expect(source).toContain("repoStore.deleteBranch(");
  });
});
