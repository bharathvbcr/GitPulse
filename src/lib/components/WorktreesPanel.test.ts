// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { escapeRegExp } from "../text/lineSearch";
import WorktreesPanel from "./WorktreesPanel.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "WorktreesPanel.svelte"),
  "utf8"
);

describe("WorktreesPanel", () => {
  it("labels the add-worktree button for screen readers", () => {
    const { body } = render(WorktreesPanel);
    expect(body).toContain('aria-label="Create worktree"');
  });

  it("gives the two-step remove button a spoken label, including the arm state", () => {
    // Rows render from backend data (absent in SSR), so the remove control is
    // asserted at source level like DiffViewer.test.ts does.
    expect(source).toContain("aria-label={removeArmTitle(wt)}");
    expect(source).toContain("Click again to remove");
    expect(source).toContain("Remove this worktree");
  });

  it("drops stale cmd_list_worktrees responses via async guard", () => {
    // Overlapping loads after rapid create/remove must not land out of order:
    // every apply path re-checks the guard captured at trigger time.
    expect(source).toContain("createAsyncGuard()");
    expect(source).toContain("if (!guard.isLive()) return;");
    // A superseded load's finally must not clear the newer load's spinner.
    expect(source).toContain("if (guard.isLive()) isLoading = false;");
  });
});

describe("WorktreesPanel agent worktree affordances", () => {
  it("exposes lock, unlock, and prune commands", () => {
    expect(source).toContain("repoStore.lockWorktree(wt.path, target, true)");
    expect(source).toContain("repoStore.unlockWorktree(wt.path, target, true)");
    // Prune, cache sync, lock and unlock are repoStore mutations: the store owns
    // the command (repoStore.test.ts) and the contract test keeps the panel from sending it.
    expect(source).not.toContain("cmd_lock_worktree");
    expect(source).not.toContain("cmd_unlock_worktree");
    expect(source).toContain("repoStore.pruneWorktrees(target)");
    expect(source).toContain("repoStore.worktreeCowSync(wt.path, target)");
    expect(source).not.toContain("cmd_prune_worktree");
    expect(source).not.toContain("cmd_worktree_cow_sync");
    expect(source).not.toContain("expire:");
  });

  it("reads task bindings through the shared bounded reader, not one at a time", () => {
    // A serial loop made each worktree wait for the previous one's
    // repository check and ledger lookup.
    expect(source).toContain("loadWorktreeTasks(invoke, repo,");
    expect(source).not.toContain('await invoke<string | null>("cmd_worktree_task"');
  });

  it("reloads when repository status generation changes", () => {
    expect(source).toContain("$repoStore.generation");
    expect(source).toContain("cmd_list_worktrees");
  });

  it("names an agent worktree as such, from the directory layout", () => {
    expect(source).toContain("isAgentWorktree");
    expect(source).toContain("agentKind");
    expect(source).toContain("agentSessionSlug");
  });

  it("labels the agent chip for a person, and a GitPulse task worktree as one", () => {
    // The chip used to print the raw directory name, so GitPulse's own task
    // worktrees read as an agent called "gitpulse".
    expect(source).toContain("{agentKindLabel(kind)}</span>");
    expect(source).toContain("isGitPulseLane(kind) ? 'Waylode task worktree'");
    expect(source).not.toContain("Agent session ");
    expect(source).toContain("Agent worktree (");
  });

  it("does not create worktrees in GitPulse's task container from the renderer", () => {
    // The task provisioner is the one creator under .gitpulse/worktrees/: it
    // excludes the directory from git status first and names the branch after
    // the attempt. The panel's "agent lane" preset skipped both, nested inside
    // whichever checkout was selected, and cmd_add_worktree now refuses it.
    expect(source).not.toContain("spawnAgentLane");
    expect(source).not.toContain(".gitpulse/worktrees");
    expect(source).not.toContain("Agent Lane");
    expect(source).not.toMatch(/\bZap\b/);
  });
});

describe("WorktreesPanel controls say what they do", () => {
  const header = source.slice(source.indexOf("<FolderGit2 size={11} />"), source.indexOf("{#if showAddForm}"));

  it("gives prune and AI summary different icons", () => {
    expect(header).toContain("<Eraser size={11} />");
    expect(header).not.toContain("<Sparkles");
    const rail = source.slice(source.indexOf("fetchAiSummary(wt)}"));
    expect(rail).toContain("<Sparkles size={10} />");
  });

  it("names open by whether a tab for the worktree is already open", () => {
    // openRepo focuses an existing tab rather than opening another, so "Open
    // in a new tab" was false whenever one was open.
    expect(source).not.toContain("in a new tab");
    expect(source).toContain('title={hasOpenTab(wt) ? "Show tab" : "Open"}');
    expect(source).toMatch(/hasOpenTab = \$derived\(\(wt: WorktreeInfo\) =>\s*\$repoStore\.openTabs\.some\(\(tab\) => sameRepo\(tab\.path, wt\.path/);
  });

  it("states the merge confirm once, inline, not again in the button title", () => {
    expect(source).not.toContain("Click GitMerge icon again");
    expect(source).not.toContain("Click again to confirm merge");
    expect(source.match(/again to confirm/g)?.length).toBe(1);
    expect(source).toContain("Press merge again to confirm.");
  });

  it("explains an empty list and offers the next step", () => {
    expect(source).toContain('data-testid="worktrees-empty"');
    expect(source).toMatch(/onlyMain = \$derived\(\s*!isLoading && !error && worktrees\.length > 0 && worktrees\.every\(\(wt\) => wt\.is_main\)/);
    const empty = source.slice(source.indexOf('data-testid="worktrees-empty"'));
    expect(empty.slice(0, 600)).toContain("onclick={() => (showAddForm = true)}");
  });
});

describe("WorktreesPanel removal safety", () => {
  // Rendered in harness/branches.html: arming removes nothing; the second
  // click force-removes a scanned dirty worktree after the armed label named
  // "Discard 12 changed files?"; an unscanned one (dirty_files null) says
  // "Not scanned for changes" and is removed without force.
  it("arms a clean worktree's remove without naming a cost it does not have", () => {
    // The fixture has no clean linked worktree; the third branch of the label.
    expect(source).toContain(': "Click again to remove";');
  });

  it("closes the stranded tab instead of leaving it on the removed directory (T-F09)", () => {
    // Any tab on the removed directory, not only the active one: a background
    // tab used to stay open on a deleted path, holding a tab slot.
    const fn = source.slice(source.indexOf("async function remove"), source.indexOf("function open"));
    expect(fn).not.toContain("$repoStore.currentPath === targetPath");
    const removed = fn.indexOf("repoStore.removeWorktree(");
    const closeIdx = fn.indexOf("repoStore.closeTab(stranded.id)");
    const staleReturn = fn.indexOf("repoStore.targetIsActive(target)", removed);
    expect(removed).toBeGreaterThan(-1);
    expect(closeIdx).toBeGreaterThan(removed);
    expect(closeIdx).toBeLessThan(staleReturn);
  });

  it("closes a stranded tab after merge-and-teardown too, active or not", () => {
    // The same directory removal, reached through the merge button, carried
    // the same active-only check.
    const fn = source.slice(source.indexOf("async function mergeTeardown"), source.indexOf("async function fetchAiSummary"));
    expect(fn).not.toContain("$repoStore.currentPath === wt.path");
    const merged = fn.indexOf("repoStore.worktreeMergeTeardown(");
    const closeIdx = fn.indexOf("repoStore.closeTab(stranded.id)");
    const staleReturn = fn.indexOf("repoStore.targetIsActive(target)", closeIdx);
    expect(merged).toBeGreaterThan(-1);
    expect(closeIdx).toBeGreaterThan(merged);
    expect(closeIdx).toBeLessThan(staleReturn);
  });

  it("holds the merge to the commit the row showed, and keeps the tab of a worktree that is still there", () => {
    const fn = source.slice(source.indexOf("async function mergeTeardown"), source.indexOf("async function fetchAiSummary"));
    expect(fn).toMatch(/repoStore\.worktreeMergeTeardown\([\s\S]*?expectedTip: wt\.head/);
    // The tab goes only with a worktree the teardown removed.
    expect(fn).toMatch(/merged\.worktree_removed \? \$repoStore\.openTabs\.find/);
    expect(fn).toContain('worktreeSetupNotices(merged, "merge")');
  });

  it("offers the squash on the armed merge, on by default for an attempt branch, and sends the choice", () => {
    const fn = source.slice(source.indexOf("async function mergeTeardown"), source.indexOf("async function fetchAiSummary"));
    // The choice is armed with the confirm and sent; it is never hard-coded.
    expect(fn).not.toContain("squash: false");
    // ...and read when the confirm is taken, before any await, not after the
    // trust check while another row may have been armed.
    expect(fn).toMatch(/const squash = mergeSquash;[\s\S]*?await repoStore\.trustRepo[\s\S]*?\n\s+squash,\n/);
    expect(fn).not.toContain("squash: mergeSquash");
    expect(fn).toContain("mergeSquash = squashesByDefault(wt.branch)");
    const armed = source.slice(source.indexOf("{#if mergeConfirmPath === wt.path}"));
    expect(armed.slice(0, 1200)).toContain("Press merge again to confirm.");
    expect(armed.slice(0, 1200)).toContain("checked={mergeSquash}");
    expect(armed.slice(0, 1200)).toContain("Squash into one commit");
  });

  it("keeps the concurrent-session guards across the awaits", () => {
    const fn = source.slice(source.indexOf("async function remove"), source.indexOf("function open"));
    // A fresh read of "the repository in front" after the await is what the old
    // currentPath comparison was; the target the confirm captured replaces it.
    expect(fn).not.toContain("$repoStore.currentPath !== repo");
    expect(fn).toMatch(/await repoStore\.trustRepo\(targetPath\)[\s\S]*?repoStore\.removeWorktree\(targetPath, force, target/);
    expect(fn).toMatch(/repoStore\.targetIsActive\(target\)\) return;\s*await load\(\)/);
  });

  it("offers to go past a failed pre_remove hook, and forces only once that is agreed to", () => {
    const fn = source.slice(source.indexOf("async function offerPastFailedHook"), source.indexOf("async function remove("));
    expect(fn).toContain('if (outcome.ok || ipcErrorKind(outcome.cause) !== "pre_remove_hook_failed") return outcome;');
    expect(fn).toMatch(/await askConfirm\([\s\S]*?if \(!agreed \|\| !repoStore\.targetIsActive\(target\)\) return outcome;\s*return repoStore\.removeWorktree\(targetPath, true, target, true\);/);
    const removeFn = source.slice(source.indexOf("async function remove("), source.indexOf("function open"));
    expect(removeFn).toContain("force ? outcome : await offerPastFailedHook(outcome, targetPath, target)");
  });

  it("routes every worktree mutation through repoStore with the target captured before the first await", () => {
    // The store journals (kind, label, ok), counts the call for the quit guard
    // and queues it per repository, so the panel keeps none of that itself.
    expect(source).not.toContain("harnessStore");
    expect(source).not.toMatch(/invoke(<[^>]*>)?\("cmd_(add|remove|lock|unlock)_worktree"/);
    expect(source).not.toContain('"cmd_worktree_merge_teardown"');
    for (const [start, end, wrapper] of [
      ["async function toggleLock", "async function prune", "repoStore.lockWorktree("],
      ["async function create", "function removeArmTitle", "repoStore.addWorktree("],
      ["async function remove", "function open", "repoStore.removeWorktree("],
      ["async function mergeTeardown", "async function fetchAiSummary", "repoStore.worktreeMergeTeardown("],
    ] as const) {
      const body = source.slice(source.indexOf(start), source.indexOf(end));
      const captured = body.indexOf("repoStore.captureTarget()");
      const firstAwait = body.indexOf("await ");
      expect(captured, `${start} captures a target`).toBeGreaterThan(-1);
      expect(captured, `${start} captures before it awaits`).toBeLessThan(firstAwait);
      expect(body, `${start} calls ${wrapper}`).toContain(wrapper);
    }
  });

  it("captures the armed confirm's target on the first click, and refuses to run when it is no longer in front", () => {
    for (const [start, end, armed] of [
      ["async function remove", "function open", "removeTarget = armed;"],
      ["async function mergeTeardown", "async function fetchAiSummary", "mergeTarget = armed;"],
    ] as const) {
      const body = source.slice(source.indexOf(start), source.indexOf(end));
      const arming = body.indexOf(armed);
      const second = body.indexOf("const target = ", arming);
      expect(arming, `${start} arms with a target`).toBeGreaterThan(-1);
      expect(second, `${start} runs on the armed target`).toBeGreaterThan(arming);
    }
    // The remove refuses as the merge does: after the trust prompt, before the destructive call.
    const removeFn = source.slice(source.indexOf("async function remove"), source.indexOf("function open"));
    expect(removeFn).toMatch(/await repoStore\.trustRepo\(targetPath\)[\s\S]*?if \(!repoStore\.targetIsActive\(target\)\) \{\s*toastStore\.error\([^)]*repository changed[^)]*\);\s*return;\s*\}\s*const outcome = await repoStore\.removeWorktree\(/);
    const merge = source.slice(source.indexOf("async function mergeTeardown"), source.indexOf("async function fetchAiSummary"));
    expect(merge).toMatch(/if \(!repoStore\.targetIsActive\(target\)\) \{\s*toastStore\.error\([^)]*repository changed[^)]*\);\s*return;/);
    expect(merge.indexOf("repoStore.targetIsActive(target)")).toBeLessThan(merge.indexOf("repoStore.worktreeMergeTeardown("));
  });

  it("says every handled failure: inline for the repository on screen, a toast once it is not, and never a silent merge without a result", () => {
    // The store is told the panel reports the failure (handled), so a failure
    // that reaches neither the inline error nor a toast is lost.
    const show = source.slice(source.indexOf("function showFailure"), source.indexOf("async function toggleLock"));
    expect(show).toMatch(/if \(tabScope\.isCurrent\(epoch\)\) error = message;\s*else toastStore\.error\(/);
    const merge = source.slice(source.indexOf("async function mergeTeardown"), source.indexOf("async function fetchAiSummary"));
    // A trust check that throws is said, not left as an unhandled rejection.
    for (const [fn, trust] of [[merge, "trustRepo(wt.path)"], [source.slice(source.indexOf("async function remove"), source.indexOf("function open")), "trustRepo(targetPath)"]] as const) {
      expect(fn).toMatch(new RegExp(`try \\{\\s*trusted = await repoStore\\.${escapeRegExp(trust)};?\\s*\\} catch \\(cause\\) \\{\\s*return showFailure\\(`));
    }
    expect(merge).toMatch(/if \(!outcome\.ok\) return showFailure\(/);
    expect(merge).toMatch(/if \(!merged\) \{[\s\S]*?showFailure\([\s\S]*?return;\s*\}/);
  });

  it("freezes worktree creation inputs before calling the store", () => {
    const body = source.slice(source.indexOf("async function create"), source.indexOf("function removeArmTitle"));
    const call = body.indexOf("repoStore.addWorktree(");
    expect(call, "the create call").toBeGreaterThan(-1);
    for (const declaration of [
      "const targetPath = newPath.trim();",
      'const branch = useExisting ? "" : newBranch.trim();',
      "const base = useExisting ? existingBranch : startPoint.trim();",
    ]) {
      const index = body.indexOf(declaration);
      expect(index, declaration).toBeGreaterThan(-1);
      expect(index, `${declaration} before the call`).toBeLessThan(call);
    }
  });
});

describe("WorktreesPanel store-emission churn guards", () => {
  it("keeps exactly one mount trigger for the worktree list load", () => {
    // The load effect runs on mount; a second onMount(load) double-fetched.
    expect(source).not.toContain("onMount");
    const effect = source.slice(source.indexOf("const generation = $derived($repoStore.generation);"), source.indexOf("async function load"));
    expect(effect).toContain("untrack(() => void load());");
  });

  it("depends only on value-compared keys, so unrelated store emissions are no-ops", () => {
    // The hand-copied memo guard this replaced had to list every value the
    // effect read, and re-typing it is how a term got dropped. Now the effect
    // reads only keys that compare by value — the repository path store, a
    // derived generation, the trust count — and runs the load untracked, so
    // nothing else it touches can re-run it. The browser harness
    // (harness/repo-churn.html) proves the armed confirm survives a publish.
    const effect = source.slice(source.indexOf("const generation = $derived($repoStore.generation);"), source.indexOf("async function load"));
    expect(effect).toContain("void $currentRepoPath;");
    expect(effect).toContain("void generation;");
    expect(effect).toContain("void $trustExtended;");
    expect(effect).not.toMatch(/\bprev[A-Z]\w* =/);
    expect(effect.slice(effect.indexOf("$effect("))).not.toContain("$repoStore.");
  });

  it("resets the armed remove confirm only on real repo/generation change or unmount", () => {
    const effect = source.slice(source.indexOf("const generation = $derived($repoStore.generation);"), source.indexOf("async function load"));
    expect(effect).toContain("clearTimeout(confirmTimer)");
    // Clearing the timer without disarming would strand a permanently armed confirm.
    expect(effect).toContain("removingPath = null;");
  });
});

describe("WorktreesPanel legacy-trust extension", () => {
  // The offer itself moved to TrustExtensionBanner, mounted above the branch
  // list so it cannot scroll out of sight; its invariants moved with it, to
  // TrustExtensionBanner.test.ts. What stays here is the half this panel still
  // owns: a grant made up there has to reach these rows.

  it("reloads when trust is extended from outside this panel", () => {
    // The panel used to call `load()` itself from the banner's own handler.
    // With the banner gone, the only thing that can reload these rows is the
    // announcement — and it has to be part of the effect's change check, not
    // merely read by it: the repository and generation are both unchanged
    // across a grant, so an unconsidered count would return early and leave
    // every row showing the gaps the grant just closed.
    expect(source).toContain('import { trustExtended } from "../repos/trustExtension"');
    const effect = source.slice(source.indexOf("const generation = $derived($repoStore.generation);"), source.indexOf("async function load"));
    expect(effect).toContain("void $trustExtended;");
    expect(effect).not.toContain("return;");
  });

  it("no longer carries a second copy of the offer", () => {
    // Two banners gated on two inspections of the same question is the state
    // this refactor exists to avoid; leaving the old one behind would look
    // like it worked.
    expect(source).not.toContain("trustExtendable");
    expect(source).not.toContain("cmd_repository_trust");
  });
});

describe("WorktreesPanel GitPulse task worktrees", () => {
  it("names a task worktree's task and run state, links back to it, and reads runs only when one is listed", () => {
    // Read once per load, gated on a GitPulse lane being listed, so a
    // repository without one sends no run read (the uncommitted harness pins
    // the IPC surface).
    expect(source).toContain("if (!list.some((wt) => isGitPulseLane(agentKind(wt.path)))) {");
    expect(source).toContain("const { runs } = await listAllLiveRuns();");
    expect(source).toContain("await Promise.all([loadTaskState(repo, next, guard), loadLaneRuns(next, guard)]);");
    expect(source).toContain("liveRunIn(wt.path, liveRuns)");
    expect(source).toContain('data-testid="worktree-task"');
    expect(source).toContain("await openTaskForRun(run.id);");
    expect(source).toContain("{lane.task_title || \"Task\"} · {runStateLabel(lane.state)}");
  });
});

/**
 * Repository hooks consent is rendered in harness/branches.html: a new
 * worktree starts with hooks off and cache sharing on and sends that choice;
 * asking for hooks shows the file's exact text and says nothing runs until it
 * is approved; approving after the file changed on disk sends the text that
 * was shown, not the newer file, and leaves it unapproved; approving the text
 * on screen marks it approved; creating then sends runHooks.
 */

describe("the hooks consent belongs to the repository it was read for", () => {
  const reset = source.slice(source.indexOf("const tabScope = repoScope("), source.indexOf("\n  );", source.indexOf("const tabScope = repoScope(")));

  it("a tab switch unticks the box and drops the previous repository's preview", () => {
    expect(reset.length).toBeGreaterThan(100);
    for (const clear of ["runHooks = false;", "hooksPreview = null;", "hooksError = null;", "hooksBusy = false;"]) expect(reset).toContain(clear);
  });

  it("a read or approval that outlives its repository leaves the new one's busy flag and error alone", () => {
    for (const name of ["readHooksPreview", "approveHooks"]) {
      const start = source.indexOf(`async function ${name}(`);
      const body = source.slice(start, source.indexOf("\n  }\n", start));
      expect(body, name).toContain("const epoch = tabScope.epoch;");
      expect(body, name).toContain("if (tabScope.isCurrent(epoch)) hooksBusy = false;");
      expect(body, name).not.toMatch(/^\s*hooksBusy = false;$/m);
    }
    expect(source).toContain("if (tabScope.isCurrent(epoch)) await readHooksPreview();");
  });
});

describe("a task state that could not be read is not an unbound worktree", () => {
  const load = source.slice(source.indexOf("async function loadTaskState("), source.indexOf("async function loadLaneRuns("));

  it("one failed binding read no longer discards the others or hides the line", () => {
    expect(load).not.toContain("throw new Error(failed.detail)");
    expect(load).toContain("unread[read.path] = read.detail;");
    expect(load).toContain("bindingErrors = unread;");
  });

  it("a thrown task-store read is kept as a reason, not collapsed into an absent store", () => {
    expect(load).toContain("taskStateError = reportPanelError(\"worktrees\", err);");
    expect(load).toContain("taskStateError = null;");
  });

  it("the row says task state unavailable for either, and a tab switch forgets both", () => {
    expect(source).toContain("{#if bindingErrors[wt.path]}");
    expect(source).toContain("{:else if taskView?.error || taskStateError}");
    const reset = source.slice(source.indexOf("const tabScope = repoScope("), source.indexOf("\n  );", source.indexOf("const tabScope = repoScope(")));
    expect(reset).toContain("bindingErrors = {};");
    expect(reset).toContain("taskStateError = null;");
  });
});

describe("WorktreesPanel checking out an existing branch", () => {
  const create = source.slice(source.indexOf("async function create()"), source.indexOf("function removeArmTitle"));

  it("sends the chosen branch as the start point, and neither a new branch nor a detach", () => {
    expect(create).toContain('const branch = useExisting ? "" : newBranch.trim();');
    expect(create).toContain("const base = useExisting ? existingBranch : startPoint.trim();");
    expect(create).toContain("detach: !useExisting && !branch,");
    expect(create).toContain("(useExisting && !base)) return;");
  });

  it("starts from the new-branch form, and goes back to it after a create and on a tab switch", () => {
    expect(source).toContain("let useExisting = $state(false);");
    const reset = source.slice(source.indexOf("const tabScope = repoScope("), source.indexOf("\n  );", source.indexOf("const tabScope = repoScope(")));
    for (const code of [create, reset]) {
      expect(code).toContain("useExisting = false;");
      expect(code).toContain('existingBranch = "";');
    }
  });

  it("does not offer a branch another worktree holds, and says which one", () => {
    expect(source).toContain("<option value={choice.name} disabled={choice.heldBy !== null}>");
    expect(source).toContain("(checked out in ${choice.heldBy})");
  });
});

describe("WorktreesPanel DevMap seeding and sparse-cone provisioning", () => {
  // The default was the zero-copy pointer until 2026-11-06, when it was
  // measured to be invisible to the `devmap` binary agents run: a pointer-only
  // worktree answers query_ready:false and DevMap's hook cold-builds a full
  // index beside it (docs/ZERO_COPY_AGENTIC_WORKTREES.md §7). The default is
  // now a CoW-cloned store; the pointer stays available, off by default.
  it("seeds a CoW DevMap store by default, keeps the pointer opt-in, and passes both and sparse paths through repoStore.addWorktree", () => {
    expect(source).toContain("let seedDevmap = $state(true);");
    expect(source).toContain("let zeroCopyDevmap = $state(false);");
    expect(source).toContain("let sparsePathsInput = $state(\"\");");
    expect(source).toContain("Seed the code map index (copy-on-write clone, then built here)");
    expect(source).toContain("Link to the main code map instead of copying it (Waylode only)");
    expect(source).toContain('aria-label="Sparse checkout paths"');
    expect(source).toContain("seedDevmap,");
    expect(source).toContain("zeroCopyDevmap,");
    expect(source).toContain("sparsePaths: sparsePaths.length > 0 ? sparsePaths : null,");
    expect(source).not.toContain("cmd_add_worktree");

    const reset = source.slice(
      source.indexOf("const tabScope = repoScope("),
      source.indexOf("\n  );", source.indexOf("const tabScope = repoScope(")),
    );
    expect(reset).toContain("seedDevmap = true;");
    expect(reset).toContain("zeroCopyDevmap = false;");
    expect(reset).toContain('sparsePathsInput = "";');
  });
});

describe("WorktreesPanel fork lane flow", () => {
  it("arms with target capture, verifies trust and active target, forks via repoStore.addWorktree(forkFrom), checks transcript, and requests a forked Claude session", () => {
    const fn = source.slice(source.indexOf("async function forkLane"), source.indexOf("const hasOpenTab ="));
    expect(fn).toContain("const armed = repoStore.captureTarget();");
    expect(fn).toContain("forkTarget = armed;");
    expect(fn).toContain("await repoStore.trustRepo(wt.path)");
    expect(fn).toContain("if (!repoStore.targetIsActive(target))");
    expect(fn).toContain("forkFrom: wt.path,");
    expect(fn).toContain("await repoStore.trustRepo(created.path)");
    expect(fn).toContain("resolveClaudeForkSource(");
    expect(fn).toContain("created.source_session_id");
    expect(fn).toContain("mode: resumeMode");
    expect(fn).toContain("await checkTranscripts([sourceSessionId])");
    expect(fn).toContain('resolveTranscriptAnswer(hostedClaude, sourceSessionId, "claude", answer)');
    expect(fn).toContain('await terminalLaunchRequests.request(activeForkPath, "claude", undefined, undefined, {');
    expect(fn).toContain("fork: true");

    const captured = fn.indexOf("repoStore.captureTarget()");
    const firstAwait = fn.indexOf("await ");
    expect(captured).toBeGreaterThan(-1);
    expect(captured).toBeLessThan(firstAwait);
    expect(fn.indexOf("repoStore.targetIsActive(target)")).toBeLessThan(fn.indexOf("repoStore.addWorktree("));

    expect(source).toContain('data-testid="worktree-fork"');
    expect(source).toContain('data-testid="worktree-fork-confirm"');

    const effect = source.slice(
      source.indexOf("const generation = $derived($repoStore.generation);"),
      source.indexOf("async function load"),
    );
    const reset = source.slice(
      source.indexOf("const tabScope = repoScope("),
      source.indexOf("\n  );", source.indexOf("const tabScope = repoScope(")),
    );
    for (const block of [effect, reset]) {
      expect(block).toContain("forkTarget = null;");
      expect(block).toContain("clearTimeout(forkTimer)");
      expect(block).toContain("forkConfirmPath = null;");
      expect(block).toContain("forkingPath = null;");
    }
  });

  it("reveals the task unbind button on keyboard focus-within and focus-visible", () => {
    const unbindIdx = source.indexOf("onclick={() => void unbindTask(wt)}");
    expect(unbindIdx).toBeGreaterThan(-1);
    const buttonMarkup = source.slice(unbindIdx, source.indexOf("</button>", unbindIdx));
    expect(buttonMarkup).toContain("group-hover:opacity-100");
    expect(buttonMarkup).toContain("group-focus-within:opacity-100");
    expect(buttonMarkup).toContain("focus-visible:opacity-100");
  });
});

describe("WorktreesPanel Land Queue plan preview and ConflictEditor handoff", () => {
  it("renders inline merge-queue plan preview and cancels stale responses on selection or repo change", () => {
    expect(source).toContain("planWorktreeMergeQueue(repo, null, targets)");
    expect(source).toContain('data-testid="worktrees-land-plan-btn"');
    expect(source).toContain('data-testid="worktrees-land-queue-plan"');
    expect(source).toContain('data-testid="worktrees-plan-status"');
    expect(source).toContain('data-testid="worktrees-plan-degraded"');
    expect(source).toContain('data-testid="worktrees-plan-order"');
    expect(source).toContain('data-testid="worktrees-plan-batches"');
    expect(source).toContain("batchPlan.compatible_batches");
    expect(source).toContain("batchPlan.recommended_order");
    expect(source).toContain("batchPlan.has_conflicts");
    expect(source).toContain("batchPlan.degraded_reason");

    const previewFn = source.slice(
      source.indexOf("async function previewBatchPlan"),
      source.indexOf("async function runBatchLand"),
    );
    expect(previewFn).toContain("batchPlanGuard?.cancel();");
    expect(previewFn).toContain("createAsyncGuard()");
    expect(previewFn).toContain("if (!guard.isLive() || !tabScope.isCurrent(epoch) || $repoStore.currentPath !== repo) return;");
  });

  it("displays plan_applied, plan_batch_index, plan_degraded_reason, and Resolve proposal handoff on batchResult", () => {
    const resultBlock = source.slice(source.indexOf('data-testid="worktrees-land-queue-result"'));
    expect(resultBlock).toContain("batchResult.plan_applied");
    expect(resultBlock).toContain("batchResult.plan_degraded_reason");
    expect(resultBlock).toContain("out.plan_batch_index");
    expect(resultBlock).toContain("out.proposal_ref");
    expect(resultBlock).toContain('data-testid="worktrees-resolve-proposal-btn"');
    expect(resultBlock).toContain("openConflictProposal(out.proposal_ref)");
  });
});

describe("WorktreesPanel live merge-train stream and post-land restack", () => {
  it("hydrates cmd_land_queue_status, subscribes to land-queue-train-event, and renders slot/telemetry/governor state", () => {
    expect(source).toContain('invoke<LandQueueStatusSnapshot>("cmd_land_queue_status"');
    expect(source).toContain("listen<LandQueueTrainEvent>(LAND_QUEUE_TRAIN_EVENT");
    expect(source).toContain('data-testid="worktrees-live-train"');
    expect(source).toContain('data-testid="worktrees-train-slots"');
    expect(source).toContain('data-testid="worktrees-train-telemetry"');
    expect(source).toContain('data-testid="worktrees-train-governor-clamp"');
    expect(source).toContain("trainStatus.governor_clamp_reason");
    expect(source).toContain("trainStatus.speculative_train_hits");
    expect(source).toContain("trainStatus.train_invalidations");
    expect(source).toContain("trainStatus.bisection_steps");
    expect(source).toContain("trainStatus.tree_verify_cache_hits");
    expect(source).toContain("trainStatus.cas_attempts");
  });

  // It used to take its mode from the repository's status and send it with the landing.
  it("changes the person's own restack setting and never sends or preselects a mode", () => {
    expect(source).not.toContain("postLandRestack:");
    expect(source).toContain("let restackSetting = $state<PostLandRestackMode | null>(null);");
    const assigned = [...source.matchAll(/restackSetting = ([^;]+);/g)].map((match) => match[1]);
    expect(assigned).toEqual([
      "$state<PostLandRestackMode | null>(null)",
      'view.config.land_queue?.post_land_restack ?? "suggest"',
      'await invoke<PostLandRestackMode>("cmd_set_post_land_restack", { mode })',
    ]);
    expect(source).toContain("RESTACK_MODE_EXPLAINED[restackSetting]");
  });

  it("shows settling conflicts by rule as off until it is saved as on", () => {
    const assigned = [...source.matchAll(/autoResolveSetting = ([^;]+);/g)].map((match) => match[1]);
    expect(assigned).toEqual([
      "$state<boolean | null>(null)",
      "view.config.land_queue?.auto_resolve_conflicts ?? false",
      'await invoke<boolean>("cmd_set_auto_resolve_conflicts", { on })',
    ]);
    expect(source).toContain("checked={autoResolveSetting === true}");
  });

  // Without a clean worktree to land it was gone, and could not be turned off.
  it("offers settling by rule outside the queue bar, and says when it has no effect", () => {
    const bar = source.indexOf("{#if reviewQueue.length > 0 || eligibleLand.length > 0}");
    const barEnd = source.indexOf("\n  {/if}\n", bar);
    expect(bar).toBeGreaterThan(-1);
    expect(source.indexOf('data-testid="worktrees-auto-resolve"')).toBeGreaterThan(barEnd);
    expect(source).toContain("autoResolveUnavailable = view.auto_resolve_unavailable ?? null;");
    expect(source).toContain('data-testid="worktrees-auto-resolve-unavailable"');
  });

  // The store records each verdict; the panel used to call the command itself and drop it.
  it("restacks and undoes through repoStore, on the repository the click was made in", () => {
    expect(source).not.toMatch(/invoke(<[^(]*>)?\("cmd_(restack|undo_post_land_restack)"/);
    for (const [name, wrapper] of [
      ["runRestack", "repoStore.restackBranch("],
      ["undoRestack", "repoStore.undoPostLandRestack("],
    ] as const) {
      const start = source.indexOf(`async function ${name}(`);
      const body = source.slice(start, source.indexOf("\n  }\n", start));
      const captured = body.indexOf("repoStore.captureTarget()");
      expect(captured, name).toBeGreaterThan(-1);
      expect(captured, name).toBeLessThan(body.indexOf("await "));
      expect(body, name).toContain(wrapper);
      expect(body, name).toContain("showRestackFailure(outcome");
    }
  });

  // One click used to rewrite the branch and everything below it.
  it("restacks only through the question, and says when Git is too old", () => {
    const start = source.indexOf("async function runRestack(");
    const body = source.slice(start, source.indexOf("\n  }\n", start));
    expect(body).toContain("await askAndRestack({");
    expect(source.match(/restackBranch\(/g)).toHaveLength(1);
    expect(body).toContain("repoStore.restackBranch(plan, agreed, target, true)");
    expect(source).toContain('data-testid="worktrees-restack-unavailable"');
    expect(source).toContain("unavailable={restackUnavailable}");
  });

  // Until then a kept worktree looked like a removed one: nothing in the panel said why.
  it("shows a landed branch whose worktree was kept as landed, with the reason", () => {
    expect(source).toMatch(/\{#if out\.ok && !out\.worktree_removed && out\.removal_error\}/);
    // Also with a deleted branch: a commit that came in late is named there.
    expect(source).toMatch(/\{#if out\.ok && out\.branch_error\}/);
    expect(source).toContain("const landedCount = res.outcomes.filter((o) => o.ok).length;");
  });

  it("offers undo and says that an interrupted restack was not continued", () => {
    expect(source).toContain('data-testid="worktrees-undo-restack-btn"');
    expect(source).toContain('data-testid="worktrees-earlier-restack"');
    expect(source).toContain("Nothing was continued.");
    expect(source).toContain('invoke("cmd_acknowledge_post_land_restack"');
  });
});


describe("WorktreesPanel move and repair actions", () => {
  const between = (from: string, to: string) => source.slice(source.indexOf(from), source.indexOf(to));

  it("repairs through the store, after naming the folders that get a .git file", () => {
    const { body } = render(WorktreesPanel);
    expect(body).toContain('aria-label="Repair worktree links"');
    expect(source).not.toContain('"cmd_repair_worktree"');
    const fn = between("async function repairLinks", "async function repair()");
    const [asked, agreed, repaired] = ["cmd_worktree_repair_preview", "repairQuestion(moved, preview)", "repoStore.repairWorktree("].map((part) => fn.indexOf(part));
    expect(asked).toBeGreaterThan(-1);
    expect(agreed).toBeGreaterThan(asked);
    expect(repaired).toBeGreaterThan(agreed);
    expect(fn).toContain("if (!agreed) return false;");
    expect(fn).toContain("repairWorktree({ moved, getsGitFile: preview.gets_git_file }, target, true)");
  });

  it("asks for unsaved edits before it moves anything, and takes the tab along", () => {
    expect(source).toContain('data-testid="worktree-move-form"');
    expect(source).not.toContain('"cmd_move_worktree"');
    const fn = between("async function submitMove", "async function create()");
    expect(fn.indexOf("unsavedIn(wt.path)")).toBeLessThan(fn.indexOf("repoStore.moveWorktree("));
    expect(fn).toContain("await afterRelocation(outcome.output);");
    expect(between("async function afterRelocation", "async function repairLinks")).toContain("followRelocation(");
  });

  it("asks where a missing worktree is now instead of moving it", () => {
    const fn = between("async function submitMove", "async function create()");
    expect(fn).toMatch(/if \(wt\.is_prunable\) \{\s+const moved = \{ recorded: wt\.path, now_at: destinationPath \};/);
    expect(source).toContain("Name the folder it is in now.");
  });

  it("acts on the repository the form was opened in", () => {
    const fn = between("async function submitMove", "async function create()");
    expect(fn).toContain("const target = moveTarget;");
    expect(fn).not.toContain("captureTarget()");
  });
});

describe("WorktreesPanel review queue", () => {
  it("opens a clean lane's commits as a range from the default branch, in the lane's checkout", () => {
    const step = source.slice(source.indexOf("async function stepReviewWorktree"), source.indexOf("function clearBatchPlan"));
    expect(source).toContain("const reviewQueue = $derived(worktreeReviewQueue(worktrees));");
    expect(step).toContain("if (isCleanAheadWorktree(next) && next.branch) {");
    expect(step).toContain("laneReviewBase($repoStore.branches, next.branch, $repoStore.defaultBranch)");
    expect(step).toContain("await selectRangeInCheckout(next.path, base, next.branch);");
    // Uncommitted work still opens as uncommitted work.
    expect(step).toContain("repoStore.previewUncommitted(next.path)");
  });
});

describe("WorktreesPanel row title", () => {
  it("is built in an expression, where a line break is one", () => {
    // In static attribute text Svelte leaves "\\n" as a backslash and an n.
    expect(source).toContain("title={worktreeRowTitle(wt)}");
    expect(source).not.toMatch(/="[^"{]*(\{[^}]*\}[^"{]*)*\}\\n\{/);
  });
});
