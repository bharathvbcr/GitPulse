import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { escapeRegExp } from "../text/lineSearch";
import WorktreesPanel from "./WorktreesPanel.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "WorktreesPanel.svelte"), "utf8");
const createModalSource = readFileSync(join(here, "CreateWorktreeModal.svelte"), "utf8");
const landReportSource = readFileSync(join(here, "WorktreeLandReportModal.svelte"), "utf8");

describe("WorktreesPanel", () => {
  it("labels the add-worktree button for screen readers", () => {
    const { body } = render(WorktreesPanel);
    expect(body).toContain('aria-label="Create worktree"');
  });

  it("gives the remove button a spoken label and renders an explicit inline confirm bar", () => {
    // Rows render from backend data (absent in SSR), so the remove control is
    // asserted at source level like DiffViewer.test.ts does.
    expect(source).toContain('aria-label="Remove this worktree"');
    expect(source).toContain('"worktree-remove-confirm"');
    expect(source).toContain('"Confirm remove"');
    expect(source).toContain("Cancel");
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
    for (const src of [source, createModalSource]) {
      expect(src).not.toContain("spawnAgentLane");
      expect(src).not.toContain(".gitpulse/worktrees");
      expect(src).not.toContain("Agent Lane");
      expect(src).not.toMatch(/\bZap\b/);
    }
  });
});

describe("WorktreesPanel controls say what they do", () => {
  const header = source.slice(source.indexOf("<FolderGit2 size={11} />"), source.indexOf("{#if error}"));

  it("gives prune and AI summary different icons", () => {
    expect(header).toContain("<Eraser size={11}");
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

  it("states the merge confirm once, inline, with explicit Confirm and Cancel buttons", () => {
    expect(source).not.toContain("Click GitMerge icon again");
    expect(source).not.toContain("Click again to confirm merge");
    expect(source).not.toContain("holdMergeConfirm");
    expect(source).not.toContain("mergeTimer");
    expect(source).toContain('"worktree-merge-confirm"');
    expect(source).toContain('"Confirm merge"');
  });

  it("explains an empty list and offers the next step", () => {
    expect(source).toContain('data-testid="worktrees-empty"');
    expect(source).toMatch(/onlyMain = \$derived\(\s*!isLoading && !error && worktrees\.length > 0 && worktrees\.every\(\(wt\) => wt\.is_main\)/);
    const empty = source.slice(source.indexOf('data-testid="worktrees-empty"'));
    expect(empty.slice(0, 600)).toContain("onclick={launchCreateModal}");
  });
});

describe("WorktreesPanel removal safety", () => {
  // Rendered in harness/branches.html: arming removes nothing; the second
  // click force-removes a scanned dirty worktree after the armed label named
  // "Discard 12 changed files?"; an unscanned one (dirty_files null) says
  // "Not scanned for changes" and is removed without force.
  it("arms a clean worktree's remove without naming a cost it does not have", () => {
    // The fixture has no clean linked worktree; the third branch of the label.
    expect(source).toContain(": `Remove ${wt.name} and its directory?`");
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
    const arm = source.slice(source.indexOf("function armMerge"), source.indexOf("async function mergeTeardown"));
    const fn = source.slice(source.indexOf("async function mergeTeardown"), source.indexOf("async function fetchAiSummary"));
    // The choice is armed with the confirm and sent; it is never hard-coded.
    expect(fn).not.toContain("squash: false");
    // ...and read when the confirm is taken, before any await, not after the
    // trust check while another row may have been armed.
    expect(fn).toMatch(/const squash = mergeSquash;[\s\S]*?await repoStore\.trustRepo[\s\S]*?\n\s+squash,\n/);
    expect(fn).not.toContain("squash: mergeSquash");
    expect(arm).toContain("mergeSquash = squashesByDefault(wt.branch)");
    const armed = source.slice(source.indexOf("{#if mergeConfirmPath === wt.path}"));
    expect(armed.slice(0, 600)).toContain('"Confirm merge"');
    expect(source).toContain("checked={mergeSquash}");
    expect(source).toContain("Squash into one commit");
  });

  it("keeps the concurrent-session guards across the awaits", () => {
    const fn = source.slice(source.indexOf("async function remove"), source.indexOf("function open"));
    // A fresh read of "the repository in front" after the await is what the old
    // currentPath comparison was; the target the confirm captured replaces it.
    expect(fn).not.toContain("$repoStore.currentPath !== repo");
    expect(fn).toMatch(/await repoStore\.trustRepo\(targetPath\)[\s\S]*?repoStore\.removeWorktree\(targetPath, force, target/);
    expect(fn).toMatch(/repoStore\.targetIsActive\(target\)\) return;\s*await load\(\)/);
  });

  it("routes every worktree mutation through repoStore with the target captured before the first await", () => {
    // The store journals (kind, label, ok), counts the call for the quit guard
    // and queues it per repository, so the panel keeps none of that itself.
    for (const src of [source, createModalSource]) {
      expect(src).not.toContain("harnessStore");
      expect(src).not.toMatch(/invoke(<[^>]*>)?\("cmd_(add|remove|lock|unlock)_worktree"/);
      expect(src).not.toContain('"cmd_worktree_merge_teardown"');
    }
    for (const [src, start, end, wrapper] of [
      [source, "async function toggleLock", "async function prune", "repoStore.lockWorktree("],
      [createModalSource, "async function create", "function requestClose", "repoStore.addWorktree("],
      [source, "function armRemove", "function open", "repoStore.removeWorktree("],
      [source, "function armMerge", "async function fetchAiSummary", "repoStore.worktreeMergeTeardown("],
    ] as const) {
      const body = src.slice(src.indexOf(start), src.indexOf(end));
      const captured = body.indexOf("repoStore.captureTarget()");
      const firstAwait = body.indexOf("await ");
      expect(captured, `${start} captures a target`).toBeGreaterThan(-1);
      expect(captured, `${start} captures before it awaits`).toBeLessThan(firstAwait);
      expect(body, `${start} calls ${wrapper}`).toContain(wrapper);
    }
  });

  it("captures the armed confirm's target on the first click, and refuses to run when it is no longer in front", () => {
    for (const [start, end, armed] of [
      ["function armRemove", "function open", "removeTarget = armed;"],
      ["function armMerge", "async function fetchAiSummary", "mergeTarget = armed;"],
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
    const show = source.slice(source.indexOf("function showFailure"), source.indexOf("function withPath"));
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
    const body = createModalSource.slice(
      createModalSource.indexOf("async function create"),
      createModalSource.indexOf("function requestClose"),
    );
    const call = body.indexOf("repoStore.addWorktree(");
    expect(call, "the create call").toBeGreaterThan(-1);
    for (const declaration of [
      "const targetPath = newPath.trim();",
      "const branch = newBranch.trim();",
      "const base = startPoint.trim();",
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

  it("resets armed confirms on real repo/generation change or unmount without auto-expiring timers", () => {
    const effect = source.slice(source.indexOf("const generation = $derived($repoStore.generation);"), source.indexOf("async function load"));
    expect(source).not.toContain("confirmTimer");
    expect(effect).toContain("clearArmedConfirms();");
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
  const reset = createModalSource.slice(
    createModalSource.indexOf("const tabScope = repoScope("),
    createModalSource.indexOf("\n  );", createModalSource.indexOf("const tabScope = repoScope(")),
  );

  it("a tab switch unticks the box and drops the previous repository's preview", () => {
    expect(reset.length).toBeGreaterThan(100);
    for (const clear of ["runHooks = false;", "hooksPreview = null;", "hooksError = null;", "hooksBusy = false;"]) expect(reset).toContain(clear);
  });

  it("a read or approval that outlives its repository leaves the new one's busy flag and error alone", () => {
    for (const name of ["readHooksPreview", "approveHooks"]) {
      const start = createModalSource.indexOf(`async function ${name}(`);
      const body = createModalSource.slice(start, createModalSource.indexOf("\n  }\n", start));
      expect(body, name).toContain("const epoch = tabScope.epoch;");
      expect(body, name).toContain("if (tabScope.isCurrent(epoch)) hooksBusy = false;");
      expect(body, name).not.toMatch(/^\s*hooksBusy = false;$/m);
    }
    expect(createModalSource).toContain("if (tabScope.isCurrent(epoch)) await readHooksPreview();");
  });

  it("reads the hooks preview when opening the create modal, defaults runHooks to approved, and names .waylode/hooks.json when absent", () => {
    expect(createModalSource).toContain("untrack(() => void readHooksPreview(true));");
    expect(createModalSource).toContain("runHooks = Boolean(preview?.approved);");
    expect(createModalSource).toContain("if (initializeRunHooks && !hooksTouched) {");
    expect(createModalSource).toContain("hooksTouched = true;");
    expect(createModalSource).toContain("This repository has no hooks file. Add <code class=\"font-mono\">.waylode/hooks.json</code>");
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

describe("CreateWorktreeModal DevMap seeding, folder picker, and sparse-cone provisioning", () => {
  // The default was the zero-copy pointer until 2026-11-06, when it was
  // measured to be invisible to the `devmap` binary agents run: a pointer-only
  // worktree answers query_ready:false and DevMap's hook cold-builds a full
  // index beside it (docs/ZERO_COPY_AGENTIC_WORKTREES.md §7). The default is
  // now a CoW-cloned store; the pointer stays available, off by default.
  it("seeds a CoW DevMap store by default, keeps the pointer opt-in, and passes both and sparse paths through repoStore.addWorktree", () => {
    expect(createModalSource).toContain("let seedDevmap = $state(true);");
    expect(createModalSource).toContain("let zeroCopyDevmap = $state(false);");
    expect(createModalSource).toContain("let sparsePathsInput = $state(\"\");");
    expect(createModalSource).toContain("Seed the code map index (copy-on-write clone, then built here)");
    expect(createModalSource).toContain("Link to the main code map instead of copying it (Waylode only)");
    expect(createModalSource).toContain('aria-label="Sparse checkout paths"');
    expect(createModalSource).toContain("seedDevmap,");
    expect(createModalSource).toContain("zeroCopyDevmap,");
    expect(createModalSource).toContain("sparsePaths: sparsePaths.length > 0 ? sparsePaths : null,");
    expect(createModalSource).not.toContain("cmd_add_worktree");

    const reset = createModalSource.slice(
      createModalSource.indexOf("const tabScope = repoScope("),
      createModalSource.indexOf("\n  );", createModalSource.indexOf("const tabScope = repoScope(")),
    );
    expect(reset).toContain("seedDevmap = true;");
    expect(reset).toContain("zeroCopyDevmap = false;");
    expect(reset).toContain('sparsePathsInput = "";');
  });

  it("uses CloneModal accessibility patterns, cmd_pick_folder, sibling path preview, and collapsible advanced options", () => {
    // The shared Dialog shell owns the focus trap, Escape, scrim dismiss and
    // the modal layer (design-lint rule 20); the modal only gates dismissal
    // while a create, hooks read/approve or competitor import is in flight.
    expect(createModalSource).toContain('import Dialog from "./Dialog.svelte";');
    expect(createModalSource).toContain("guardedDismiss(isCreating || hooksBusy || competitorBusy, onClose)");
    expect(createModalSource).toContain("dismissable={!(isCreating || hooksBusy || competitorBusy)}");
    expect(createModalSource).toContain("onclose={requestClose}");
    expect(createModalSource).not.toContain('role="dialog"');
    expect(createModalSource).toContain('invoke<string | null>("cmd_pick_folder")');
    expect(createModalSource).toContain("suggestWorktreePath(");
    expect(createModalSource).toContain("defaultWorktreeParentDir(");
    expect(createModalSource).toContain('data-testid="worktree-advanced-options"');
    expect(createModalSource).toContain("<details");
  });
});

describe("WorktreeLandReportModal and persistent Land Queue state", () => {
  it("persists batch results per repository outside the eligibleLand block and auto-opens only on issues", () => {
    expect(source).toContain("let batchResultsByRepo = $state<Record<string, WorktreeMergeBatchResult>>({});");
    expect(source).toContain("batchResultsByRepo = { ...batchResultsByRepo, [target.path]: res };");
    expect(source).toContain("if (summary.hasIssues) launchLandReport();");
    expect(source).toContain('data-testid="worktrees-land-summary-pill"');
    expect(source).toContain('data-testid="worktrees-land-summary-dismiss"');

    // The summary pill must render outside the queue bar so clearing eligibleLand never unmounts it.
    const pillIdx = source.indexOf('data-testid="worktrees-land-summary-pill"');
    const queueBarIdx = source.indexOf('data-testid="worktrees-queue-bar"');
    expect(pillIdx).toBeGreaterThan(-1);
    expect(queueBarIdx).toBeGreaterThan(pillIdx);
  });

  it("adds Cancel and a 6-second auto-disarm timer to batchConfirm and shows active lane count while busy", () => {
    expect(source).toContain('data-testid="worktrees-land-queue-cancel"');
    expect(source).toContain("}, 6000);");
    expect(source).toContain("disarmBatchConfirm()");
    expect(source).toContain("Landing ${batchActiveCount} worktree");
  });

  it("renders all WorktreeMergeBatchOutcome fields and modal lifecycle guards in WorktreeLandReportModal", () => {
    expect(landReportSource).toContain('import Dialog from "./Dialog.svelte";');
    expect(landReportSource).toContain("guardedDismiss(false, onClose)");
    expect(landReportSource).toContain("onclose={requestClose}");
    expect(landReportSource).not.toContain('role="dialog"');
    for (const field of [
      "out.error",
      "out.conflict_paths",
      "out.held_reason",
      "describeHeldReason(out.held_reason)",
      "out.removal_error",
      "out.branch_error",
      "out.checkout_note",
      "out.would_refuse",
      "out.green_ref_note",
      "out.worktree_removed",
      "out.branch_deleted",
      "out.checkout_advanced",
    ]) {
      expect(landReportSource, field).toContain(field);
    }
    expect(landReportSource).toContain('data-testid="land-report-open-worktree"');
    expect(landReportSource).toContain('data-testid="land-report-copy-conflicts"');
    expect(landReportSource).toContain("copyText(");
  });
});

describe("WorktreesPanel fork lane flow", () => {
  it("arms with target capture, verifies trust and active target, forks via repoStore.addWorktree(forkFrom), checks transcript, and requests a forked Claude session", () => {
    const fn = source.slice(source.indexOf("function armFork"), source.indexOf("const isActiveWorktree ="));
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
    expect(source).toContain('"worktree-fork-confirm"');
    expect(source).not.toContain("forkTimer");

    const effect = source.slice(
      source.indexOf("const generation = $derived($repoStore.generation);"),
      source.indexOf("async function load"),
    );
    const reset = source.slice(
      source.indexOf("const tabScope = repoScope("),
      source.indexOf("\n  );", source.indexOf("const tabScope = repoScope(")),
    );
    for (const block of [effect, reset]) {
      expect(block).toContain("clearArmedConfirms();");
      expect(block).toContain("forkingPath = null;");
    }
  });

  it("offers a force-remove fallback only after a pre_remove hook failure on a scanned clean worktree", () => {
    expect(source).toContain('data-testid="worktree-force-remove-fallback"');
    expect(source).toContain(`failure.includes("Hook 'pre_remove'")`);
    expect(source).toContain("wt.dirty_files === 0");
    expect(source).toContain("repoStore.removeWorktree(pending.path, true, pending.target, true)");
  });
});

describe("WorktreesPanel WCAG 2.5.8 target sizing", () => {
  it("sizes the Prune and Create worktree header buttons to at least 24x24px", () => {
    const { body } = render(WorktreesPanel);
    const pruneMatch = body.match(/<button[^>]*aria-label="Prune stale worktree metadata"[^>]*>/);
    const createMatch = body.match(/<button[^>]*aria-label="Create worktree"[^>]*>/);
    expect(pruneMatch?.[0]).toMatch(/\bmin-w-6\b/);
    expect(pruneMatch?.[0]).toMatch(/\bmin-h-6\b/);
    expect(createMatch?.[0]).toMatch(/\bmin-w-6\b/);
    expect(createMatch?.[0]).toMatch(/\bmin-h-6\b/);
  });

  it("sizes the uncommitted-changes pill button to at least 24px tall", () => {
    const pillStart = source.indexOf("repoStore.previewUncommitted(wt.path)");
    const snippet = source.slice(pillStart - 300, pillStart + 80);
    expect(snippet).toContain("min-h-6");
    expect(snippet).toContain("min-w-6");
  });
});

describe("WorktreesPanel active state, busy feedback, and keyboard visibility", () => {
  it("highlights the active worktree via sameRepo and shows active/open badges", () => {
    expect(source).toContain("const isActiveWorktree = $derived((wt: WorktreeInfo) =>");
    expect(source).toContain("sameRepo($currentRepoPath, wt.path");
    expect(source).toContain('data-active={active ? "true" : undefined}');
    expect(source).toContain('data-testid="worktree-active-badge"');
    expect(source).toContain('data-testid="worktree-open-badge"');
  });

  it("keeps the action rail visible when armed or busy and exposes task unbind on focus", () => {
    expect(source).toContain("rowArmedOrBusy");
    expect(source).toContain("group-focus-within:opacity-100");
    const unbindAt = source.indexOf("unbindTask(wt)");
    expect(source.slice(unbindAt, unbindAt + 300)).toContain("group-focus-within:opacity-100");
  });

  it("tracks reactive busy states, emits completion toasts, and offers Refresh and error retry", () => {
    expect(source).toContain("let lockingPaths = $state<Set<string>>(new Set());");
    expect(source).toContain("let isPruning = $state(false);");
    expect(source).toContain("let syncingPaths = $state<Set<string>>(new Set());");
    expect(source).toContain('toastStore.success("Pruned stale worktree metadata.")');
    expect(source).toContain("toastStore.success(`Synced build cache for ${wt.name}.`)");
    expect(source).toContain('aria-label="Refresh worktrees"');
    expect(source).toContain('retryTestId="worktrees-retry-btn"');
    expect(source).toContain('event.key === "Escape"');
  });
});

describe("WorktreesPanel list preview bound and scan notice", () => {
  const reset = source.slice(
    source.indexOf("const tabScope = repoScope("),
    source.indexOf("\n  );", source.indexOf("const tabScope = repoScope(")),
  );

  it("slices only the rendered row loop with LIST_PREVIEW_ROWS and mounts ListPreviewToggle", () => {
    expect(source).toContain('import ListPreviewToggle from "./ListPreviewToggle.svelte";');
    expect(source).toContain('import { LIST_PREVIEW_ROWS, previewSlice } from "../ui/previewList";');
    expect(source).toContain("let expandedWorktrees = $state(false);");
    expect(source).toContain("{#each previewSlice(worktrees, expandedWorktrees, LIST_PREVIEW_ROWS) as wt (wt.path)}");
    expect(source).toContain("<ListPreviewToggle");
    expect(source).toContain("total={worktrees.length}");
    expect(source).toContain('noun="worktrees"');
    expect(source).toContain("bind:expanded={expandedWorktrees}");
    // Queue and empty-state derivations must keep reading the full list, never the preview slice.
    expect(source).toContain("const dirtyQueue = $derived(dirtyReviewQueue(worktrees));");
    expect(source).toContain("const eligibleLand = $derived(eligibleLandWorktrees(worktrees));");
    expect(source).toContain("const scanSummary = $derived(worktreeScanSummary(worktrees));");
  });

  it("resets expandedWorktrees to false on repository switch inside tabScope", () => {
    expect(reset).toContain("expandedWorktrees = false;");
  });

  it("renders a panel-level scan notice and a row-level not scanned label when worktrees are unscanned", () => {
    expect(source).toContain("{#if scanSummary.unscanned > 0}");
    expect(source).toContain('data-testid="worktrees-scan-notice"');
    expect(source).toContain('role="status"');
    expect(source).toContain("{scanSummary.scanned} of {scanSummary.total} worktrees scanned");
    expect(source).toContain("unscanned worktrees are excluded from queue counts");
    expect(source).toContain("{:else if wt.dirty_files === null && !wt.is_bare}");
    expect(source).toContain("wt.scan_note");
    expect(source).toContain(">not scanned</span>");
  });
});

describe("CreateWorktreeModal competitor hook importer and inline editor", () => {
  const bannerSource = readFileSync(
    join(here, "CompetitorHooksBanner.svelte"),
    "utf8",
  );
  const editorSource = readFileSync(
    join(here, "WorktreeHooksEditor.svelte"),
    "utf8",
  );

  it("detects competitor hooks when Add Worktree opens, guards overwrites, and approves on import", () => {
    expect(createModalSource).toContain('invoke<CompetitorHooksCandidate[]>("cmd_detect_competitor_hooks"');
    expect(createModalSource).toContain('invoke<WorktreeHooksPreview>("cmd_import_competitor_hooks"');
    expect(createModalSource).toContain("loadCompetitorHooksBanner");
    expect(createModalSource).toContain("if (candidate.target_exists && !competitorOverwriteConfirm)");
    expect(bannerSource).toContain('data-testid="competitor-hooks-import-banner"');
    expect(bannerSource).toContain('data-testid="competitor-hooks-converted-preview"');
    expect(bannerSource).toContain('data-testid="competitor-hooks-import-btn"');
    expect(bannerSource).toContain("Overwrite & Approve");
    expect(bannerSource).toContain("Import & Approve");
  });

  it("supports inline editing, reordering, and Save & Approve for all four hooks", () => {
    expect(createModalSource).toContain('invoke<WorktreeHooksPreview>("cmd_save_worktree_hooks"');
    expect(createModalSource).toContain("loadWorktreeHooksEditor");
    expect(editorSource).toContain('data-testid="worktree-hooks-inline-editor"');
    expect(editorSource).toContain('data-testid="worktree-hooks-save-approve"');
    expect(editorSource).toContain("addHookCommand");
    expect(editorSource).toContain("moveHookCommand");
    expect(editorSource).toContain("removeHookCommand");
    expect(editorSource).toContain("Save & Approve");
  });

  it("resets importer and inline editor state on repository tab switch", () => {
    const reset = createModalSource.slice(
      createModalSource.indexOf("const tabScope = repoScope("),
      createModalSource.indexOf("\n  );", createModalSource.indexOf("const tabScope = repoScope(")),
    );
    for (const clear of [
      "hooksEditing = false;",
      "hooksDraft = emptyHooksConfig();",
      "competitorCandidates = [];",
      "selectedCompetitorFile = null;",
      "competitorDismissed = false;",
      "competitorOverwriteConfirm = false;",
      "competitorBusy = false;",
      "competitorError = null;",
    ]) {
      expect(reset).toContain(clear);
    }
  });
});

describe("Worktree lifecycle hooks and Worktree Setup modal", () => {
  it("wires the Worktree Setup modal, toast requests and the per-row Run action", () => {
    expect(source).toContain('data-testid="worktree-setup-open"');
    expect(source).toContain('data-testid="worktree-run"');
    expect(source).toContain("launchWorktreeRunAction");
    expect(source).toContain("worktreeSetupRequests");
    expect(source).toContain("WorktreeSetupModal.svelte");
    expect(source).toContain("notifyWorktreeSetupNotices");
    expect(createModalSource).toContain("notifyWorktreeSetupNotices");
  });

  it("enables runHooks: true for agent worktrees in the Mavi dispatcher and TerminalDock", () => {
    const dispatchSource = readFileSync(
      new URL("../mavi/dispatchController.svelte.ts", import.meta.url),
      "utf8",
    );
    const dockSource = readFileSync(
      new URL("./TerminalDock.svelte", import.meta.url),
      "utf8",
    );
    expect(dispatchSource).toContain("runHooks: true");
    expect(dockSource).toContain("runHooks: true");
    expect(dockSource).toContain("launchWorktreeRunAction");
  });
});
