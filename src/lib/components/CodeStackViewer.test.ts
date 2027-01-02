// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
    expect(fn).toContain("restackingKey = branch;");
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
    expect(source.match(/disabled={restackingKey !== null/g)?.length).toBeGreaterThanOrEqual(2);
    expect(source).toMatch(/disabled=\{isLoading \|\| restackingKey !== null\}/);
  });

  // The store counts, journals and records the verdict of a mutation, whichever way it settles
  // and whether or not this view is still current. The view used to do that by hand.
  it("restacks through repoStore, on the repository the click was made in", () => {
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("async function runStep"));
    const captured = fn.indexOf("repoStore.captureTarget()");
    expect(captured).toBeGreaterThan(-1);
    expect(captured).toBeLessThan(fn.indexOf("await "));
    const body = source.slice(source.indexOf("async function runStep"));
    const step = body.slice(0, body.indexOf("\n  }"));
    expect(step).toContain("await repoStore.restackBranch(plan, agreed, target, true)");
    expect(step).not.toContain("guard.isLive()");
    // A failed step still ends the cascade: the error travels up rather than
    // letting the next branch restack onto a parent that did not move.
    expect(step).toContain("if (!outcome.ok) throw ");
  });

  it("names the branches a restack left where they were", () => {
    expect(source).toContain('data-testid="stack-left-out"');
    expect(source).toContain("restackLeftOut = describeStaying(plans);");
  });

  it("keeps every rejection routed through the diagnostics reporting seam", () => {
    // Catches (load + restack + submit stack + whether Git can restack) report through reportPanelError, which
    // formats like formatError and additionally feeds the diagnostics ring.
    expect(source).toContain('from "../diagnostics/report"');
    expect((source.match(/reportPanelError\("stack", err\)/g) ?? []).length).toBe(4);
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
  // It used to plan from the tree on screen, with each parent's current tip as its
  // child's fork point: wrong as soon as the parent had a commit since. It moved a
  // backup on the same commit, and left out unrecorded branches that move along.
  it("has the backend plan everything above, and has no other way to a restack", () => {
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("async function runStep"));
    expect(fn).toContain("await askAndRestack({");
    expect(fn).toContain("const args = { repoPath, branch, onto, forkPoint, above: true };");
    expect(fn).toContain('invoke<StackRestackPlan[]>("cmd_plan_restack", args)');
    expect(source.match(/restackBranch\(/g)).toHaveLength(1);
    expect(source.match(/runStep\(/g)).toHaveLength(2);
    expect(source).not.toMatch(/"cmd_restack"/);
    expect(source).not.toMatch(/tip_commit_id/);
  });

  it("says that Git is too old before anybody presses the button", () => {
    expect(source).toContain('data-testid="stack-restack-unavailable"');
    expect(source).toContain('invoke<string | null>("cmd_restack_unavailable", { repoPath })');
    expect(source).toContain("disabled={restackingKey !== null || restackUnavailable !== null}");
  });

  // What it says is tested with `describeRestacks`. The view used to add "No branch was
  // moved." to every error, also to one that came after the branches had moved.
  it("reports what moved, also when it stops part-way or the repository changes", () => {
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("async function restackProposal"));
    const [ran, failed] = fn.split("} catch (err) {");
    expect(ran.indexOf("describeRestacks(plans, done, null)")).toBeGreaterThan(-1);
    expect(ran.indexOf("elsewhere(told)")).toBeLessThan(ran.lastIndexOf("if (!isHere()) return;"));
    expect(failed).toContain('describeRestacks(plans, done, reportPanelError("stack", err))');
    expect(failed).toContain("toastStore.error(elsewhere(told));");
    expect(source).not.toContain("No branch was moved");
  });

  it("takes over a proposal as it was given, and has a button for it without any stack", () => {
    const fn = source.slice(source.indexOf("async function restackProposal"), source.indexOf("async function runStep"));
    expect(fn).toContain("await restack(proposal)");
    const button = source.indexOf('data-testid="stack-restack-onto-btn"');
    expect(button).toBeGreaterThan(-1);
    expect(button).toBeLessThan(source.indexOf("{#each rows as row"));
    expect(source).toContain("restack({ branch: node.branch_name, onto, forkPoint: null })");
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
    expect(attempt.indexOf("restackError = null;")).toBeLessThan(attempt.indexOf("await askAndRestack("));
  });

  it("reloads the tree after a failure, whatever that one moved", () => {
    // A stale tree is what a second click would plan its fork points from.
    const fn = source.slice(source.indexOf("async function restack"), source.indexOf("async function runStep"));
    const caught = fn.indexOf("} catch");
    expect(fn.indexOf("await repoStore.refresh();", caught)).toBeGreaterThan(caught);
    expect(fn.slice(caught)).not.toContain("done.length");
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
});

describe("CodeStackViewer stack sync", () => {
  it("retargets a pull request through the gate instead of handing over a command to paste", () => {
    const run = source.slice(source.indexOf("async function executeSubmitStack"), source.indexOf("async function loadStack"));
    expect(run).toContain("await sendPrAction(repoPath, repository, retarget, ");
    expect(run).toContain("await fillStackTables(plan, created, {");
    expect(run).toContain('if (item.action === "create" && !created.has(item.branch)) {');
    expect(source).not.toContain("gh pr edit");
    const send = source.slice(source.indexOf("async function sendPrAction"), source.indexOf("async function executeSubmitStack"));
    expect(send).toContain('"cmd_github_pr_action", { repoPath, action, repository }');
    // The repository the plan was read from, not whichever is chosen by then.
    expect(run).toContain('const repository = stackPrTarget?.repository ?? "";');
    expect(send).toContain("harnessStore.recordVerdict(res.policy, repoPath)");
  });

  it("forces only the branches the person was asked about, never checks out a branch, and names the head", () => {
    const run = source.slice(source.indexOf("async function executeSubmitStack"), source.indexOf("async function loadStack"));
    expect(run).toContain("repoStore.push(item.rewrites.remote, item.branch, true, target)");
    expect(run).toContain("repoStore.push(to.remote, item.branch, false, target, to)");
    expect(run.indexOf("askConfirm(forcePush)")).toBeGreaterThan(-1);
    expect(run.indexOf("askConfirm(forcePush)")).toBeLessThan(run.indexOf("repoStore.push("));
    expect(source).toContain("let allowForcePush = $state(false);");
    expect(run).not.toContain("checkoutBranch");
  });

  it("asks where every push goes before the first push", () => {
    const run = source.slice(source.indexOf("async function executeSubmitStack"), source.indexOf("async function loadStack"));
    const asked = run.indexOf("await stackPushDestinations(plan, (branch, remote) => readPushDestination(repoPath, branch, true, remote))");
    expect(asked).toBeGreaterThan(run.indexOf("try {"));
    expect(asked).toBeLessThan(run.indexOf("repoStore.push("));
    expect(run).toContain("const pushedTo = push\n");
  });

  it("checks every pull request before the first push", () => {
    const run = source.slice(source.indexOf("async function executeSubmitStack"), source.indexOf("async function loadStack"));
    const checked = run.indexOf("await checkPullRequestCreate(");
    expect(checked).toBeGreaterThan(-1);
    expect(checked).toBeLessThan(run.indexOf("repoStore.push("));
    expect(run.slice(0, run.indexOf("repoStore.push(")).match(/for \(const item of plan\.items\)/g)).toHaveLength(2);
    // One whose base changes too, and where each base is or will be.
    const checks = run.slice(run.lastIndexOf("for (const item of plan.items)", checked), run.indexOf("repoStore.push("));
    expect(checks).toContain(": stackRetargetAction(item);");
    expect(checks).toContain("remote: pushedTo.get(item.baseBranch)?.remote,");
    expect(checks).toContain("inStack: plan.items.some((each) => each.branch === item.baseBranch),");
  });

  it("names the remote a branch is pushed to in the check before the push and in what is sent", () => {
    const run = source.slice(source.indexOf("async function executeSubmitStack"), source.indexOf("async function loadStack"));
    expect(run).toContain("pushedTo: pushedTo.get(item.branch)?.remote,");
    const checked = run.indexOf("await checkPullRequestCreate(repoPath, repository, action, {");
    const pushed = run.indexOf("repoStore.push(");
    const sent = run.indexOf("const action = createAction(item);");
    expect(run.indexOf("await stackPushDestinations(")).toBeGreaterThan(-1);
    expect(checked).toBeGreaterThan(run.indexOf("await stackPushDestinations("));
    expect(pushed).toBeGreaterThan(checked);
    expect(sent).toBeGreaterThan(pushed);
    expect(run).toContain("await sendPrAction(repoPath, repository, action, ");
  });
});

describe("CodeStackViewer stack sync without a confirmed repository", () => {
  it("refuses before the first push", () => {
    const run = source.slice(source.indexOf("async function executeSubmitStack"), source.indexOf("async function loadStack"));
    const refusal = run.indexOf("if (!repository) {");
    expect(refusal).toBeGreaterThan(-1);
    expect(run.slice(refusal, run.indexOf("}", refusal))).toContain("nothing was pushed or changed");
    expect(refusal).toBeLessThan(run.indexOf("repoStore.push("));
    expect(refusal).toBeLessThan(run.indexOf("sendPrAction("));
    expect(run).not.toContain("repoStore.checkoutBranch(");
  });
});

describe("CodeStackViewer pull requests", () => {
  const preview = source.slice(source.indexOf("async function openSubmitStackPreview"), source.indexOf("async function executeSubmitStack"));

  it("says what the read missed, on the plan itself, for a resolved failure and a thrown one", () => {
    expect(preview).toContain("submitReadNote = stackReadNote(ctx);");
    expect(preview).toContain('submitReadNote = stackReadNote(null, describeError(error, "stack"));');
    expect(source).toContain('data-testid="stack-submit-read-note"');
    // Running the plan clears its own notices; the doubt about the plan stands.
    const run = source.slice(source.indexOf("async function executeSubmitStack"), source.indexOf("async function loadStack"));
    expect(run).not.toContain("submitReadNote");
  });
});
