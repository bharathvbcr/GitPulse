// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import GitHubPanel from "./GitHubPanel.svelte";
import { stripMarkupTags } from "../dom/markupText";
import { VIEW_REGISTRY } from "../views/viewRegistry";

// What the panel does with a live page — truncation and error states, the
// narrowing filters, previews and expanders, guarded actions and their
// verdicts, CI:local, the live run poll, cache hydration, layout — is checked in
// harness/github-panel.html on Chrome and WebKit. The three source contracts
// left here pin timer lifecycles that a rendered check cannot reach within a
// harness deadline.
const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "GitHubPanel.svelte"),
  "utf8",
);

describe("GitHubPanel", () => {
  it("renders header and action buttons", () => {
    const { body } = render(GitHubPanel);
    // The heading names the section the reader clicked. Which forge this is
    // stays legible from the owner/repo link beside it, which needs a context
    // this render has not got. The bar is the shared PageHeader, which carries
    // no icon on any page, so the mark is no longer asserted here.
    expect(body).toContain("Remote");
    expect(body).toContain("data-page-header");
    expect(body).toContain("Run CI locally");
    expect(body).toContain("Refresh");
  });

  it("titles the pane the way the section that opens it is labelled", () => {
    // Header and tab disagreeing about a pane's name is how a reader ends up
    // unsure whether they arrived where they clicked.
    const section = VIEW_REGISTRY.work.sections?.find((s) => s.id === "remote");
    expect(section?.label).toBe("Remote");
    const heading = /<h2[^>]*>([\s\S]*?)<\/h2>/.exec(render(GitHubPanel).body)?.[1] ?? "";
    expect(stripMarkupTags(heading).trim()).toBe(section?.label);
  });
});

describe("GitHubPanel confirmation and refresh contracts", () => {
  // Rendered behaviour (the notice outliving the row, the failed refresh keeping
  // the listings) is checked in harness/github-panel.html; effects do not run
  // here. These pin the structure that makes it true.
  it("sets an action's confirmation after the reload that clears it, from both callers", () => {
    expect(source).toContain("async function reloadThenNotice(message: string)");
    const body = source.slice(source.indexOf("async function reloadThenNotice"));
    expect(body.indexOf("await loadAll()")).toBeLessThan(body.indexOf("actionNotice = message"));
    expect(source).toContain("onChanged={(message) => void reloadThenNotice(message)}");
    expect(source).toContain("void reloadThenNotice(message); }}");
    // The old shape: the notice set first, then wiped by loadAll's own reset.
    expect(source).not.toMatch(/actionNotice = message;\s*void loadAll\(\)/);
  });

  it("hands the confirmation up instead of keeping a copy on the row that may unmount", () => {
    const row = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "github", "PullRequestDetail.svelte"), "utf8");
    expect(row).toContain("onChanged: (message: string) => void;");
    expect(row).not.toContain("let notice");
    expect(row).toContain(">Try again</button>");
  });

  it("hands the run timeline the panel's own refresh as its Rescan, not a new fetch path", () => {
    // Behavior is proven in harness/github-panel.html (one click, one context read).
    const timeline = source.slice(source.indexOf("<DeliveryTimeline"), source.indexOf("/>", source.indexOf("<DeliveryTimeline")));
    expect(timeline).toContain("onRescan={() => void loadAll()}");
    expect(source).toContain('onclick={loadAll} class="gp-btn"');
  });

  it("keeps the last good context when a refresh fails, and disables Refresh while one is out", () => {
    expect(source).toContain("if (ctx && !ctx.error) reportRefreshFailure(formatError(err));");
    expect(source).toContain("if (next.error && ctx && !ctx.error) {");
    expect(source).toContain("disabled={loading || workflowsLoading}");
    // The stamp is only moved by a read that landed.
    const failure = source.slice(source.indexOf("function reportRefreshFailure"), source.indexOf("async function loadWorkflowsFor"));
    expect(failure).not.toContain("fetchedAt");
  });
});

describe("GitHubPanel silent background refresh", () => {
  // Ported from ManviOpsPanel's issue monitor, which refreshed once a minute
  // while visible. Remote now owns that single read; no second poller exists.
  it("refreshes once a minute through the adaptive timer, keyed on the repository", () => {
    expect(source).toContain("const BACKGROUND_REFRESH_MS = 60_000;");
    expect(source).toContain("createAdaptiveTimer(() => void refreshQuietly(repo), BACKGROUND_REFRESH_MS)");
  });

  it("runs no timer while a global surface hides the repository", () => {
    // Tasks, Agents and Fleet hide the repository surface without unmounting
    // it; a minute's gh read for a pane nobody can see is pure cost.
    const effect = source.slice(source.indexOf("const repo = $currentRepoPath;\n    if (!repo ||"));
    const guard = effect.slice(0, effect.indexOf("createAdaptiveTimer("));
    expect(guard).toContain('globalSurface !== "repository") return;');
    // Through a strictly-equal derived: a bare `$interfaceStore` read in the
    // effect (or in the `isActive` the timer calls) restarted it per publish.
    expect(guard).not.toContain("$interfaceStore");
    expect(source).toContain("const globalSurface = $derived($interfaceStore.globalSurface);");
    expect(source).toContain('const panelActive = $derived(active && globalSurface === "repository");');
    expect(source).toContain("createSurfaceActivity(() => panelActive)");
    expect(source).not.toMatch(/createSurfaceActivity\(\(\) => [^)]*\$interfaceStore/);
  });

  it("claims neither loading nor the action banner, and yields to a read a person asked for", () => {
    const body = source.slice(source.indexOf("async function refreshQuietly"), source.indexOf("/** A failed refresh over data already on screen"));
    expect(body).toContain("if (quietRefreshing || loading || $repoStore.currentPath !== repo) return;");
    expect(body).not.toContain("loading = true");
    expect(body).not.toContain("actionNotice");
    expect(body).not.toContain("actionError");
    expect(body).toContain("readGitHubContext<GitHubContext>(repo, { force: false })");
  });

  it("keeps what is on screen when the background read fails, and says so beside the stamp", () => {
    const body = source.slice(source.indexOf("async function refreshQuietly"), source.indexOf("/** A failed refresh over data already on screen"));
    expect(body).toContain("if (next.error) {");
    expect(body).toContain("Couldn't refresh GitHub in the background.");
    expect(source).toContain("{#if backgroundError}");
    // Only an explicit Refresh may revive a run poll that gave up.
    expect(body).not.toContain("livePoll");
  });

  it("drops a background answer for a repository that is no longer open", () => {
    const body = source.slice(source.indexOf("async function refreshQuietly"), source.indexOf("/** A failed refresh over data already on screen"));
    expect(body).toContain("if ($repoStore.currentPath !== repo || loading) return;");
  });
});

describe("GitHubPanel pull request pages beside the background read", () => {
  // The harness clicks through Load more, the state picker and #N lookup; the
  // minute-long background read is past its deadline, so its half is pinned here.
  const quiet = source.slice(source.indexOf("async function refreshQuietly"), source.indexOf("/** A failed refresh over data already on screen"));

  it("folds a background first page into the pages already loaded instead of dropping or freezing them", () => {
    expect(quiet).toContain('if (prOverride?.state === "open" && !next.prs_error) {');
    expect(quiet).toContain("items: refreshFirstPage(prOverride.items, next.pull_requests)");
  });

  it("yields to a page a person asked for, before and after its own read", () => {
    expect(quiet.match(/if \(prsPageLoading\) return;/g)).toHaveLength(2);
  });

  it("keeps the merge order on the bounded context page, not on every page loaded", () => {
    const at = source.indexOf("orderLoader.sync(repoPath, prs)");
    const effect = source.slice(source.lastIndexOf("$effect(", at), at);
    expect(effect).toContain("const prs = ctx?.pull_requests ?? [];");
    expect(effect).not.toMatch(/activePrs|listedPrs|openPrs|prOverride/);
  });
});

describe("GitHubPanel pinned detail beside an expanded one", () => {
  it("keeps every action locked while either is busy", () => {
    // A detail reports idle when it mounts and unmounts, so one shared flag
    // would unlock the panel mid-merge as soon as a row is expanded. Both
    // details come from one snippet, which reports by pull request number.
    const detail = source.slice(source.indexOf("{#snippet prDetail("));
    expect(detail.slice(0, detail.indexOf("/>"))).toContain("onBusyChange={busyReporter(number)}");
    expect(source.match(/<PullRequestDetail$/gm)).toHaveLength(1);
    expect(source).toMatch(/\{@render prDetail\(pin\.number, /);
    expect(source).toMatch(/\{@render prDetail\(pr\.number, /);
    const reporter = source.slice(source.indexOf("function busyReporter("));
    expect(reporter.slice(0, reporter.indexOf("\n  }\n"))).toMatch(/busyDetails\.add\(number\);\s*else busyDetails\.delete\(number\);/);
    expect(source).toMatch(/const prActionsLocked = \$derived\([^;]*\bbusyDetails\.size > 0\);/);
  });
});

describe("GitHubPanel's pull requests", () => {
  // The rules themselves are tested where they live (mergeOrderLoader,
  // contextMerge, pullRequestPlacement) and on screen in the harness.
  it("schedules the merge order in the loader, with no teardown that cancels a read", () => {
    const at = source.indexOf("orderLoader.sync(repoPath, prs)");
    expect(at).toBeGreaterThan(0);
    expect(source.slice(at, source.indexOf("});", at))).not.toContain("return");
  });

  it("drops a background read that a newer asked-for read overtook", () => {
    const body = source.slice(source.indexOf("async function refreshQuietly"), source.indexOf("/** \"Couldn't <verb>"));
    expect(body.indexOf("if (asked !== askedReads) return;")).toBeGreaterThan(0);
    expect(body.indexOf("if (asked !== askedReads) return;")).toBeLessThan(body.indexOf("showContext(repo, next)"));
  });

  it("takes a requested pull request only after the effect that hydrates the list", () => {
    expect(source.indexOf("takePullRequestFocus(repo)")).toBeGreaterThan(source.indexOf("void loadFor(repo, false);"));
  });

  it("offers one New pull/merge request button, and names the browser one for what it does", () => {
    expect(source.match(/New \{prNounLower\}\s*</g)).toHaveLength(1);
    expect(source).toContain("Compare on GitHub");
  });

  it("opens an inbox row only in a checkout of that repository, and leaves keys to whatever has the focus", () => {
    expect(source).toContain("inboxCheckouts.get(item.repo_slug.toLowerCase())");
    expect(source).toContain("await checkoutsByRepository(");
    expect(source).toContain("if (e.defaultPrevented || (target && target !== document.body && !panelRoot?.contains(target))) return;");
    expect(source).toContain("if (prQueryNeedsGitHub(prQuery)) void searchPrs();");
  });

  it("renders PR state tabs, @me presets, keyboard navigation, card metadata, and lazy cross-repo inbox", () => {
    expect(source).toContain('data-testid="pr-state-tabs"');
    expect(source).toContain('data-testid="pr-me-presets"');
    expect(source).toContain('data-testid="pr-row-review"');
    expect(source).toContain('data-testid="pr-row-size"');
    expect(source).toContain('data-testid="pr-row-checks"');
    expect(source).toContain('data-testid="pr-row-label"');
    expect(source).toContain("function handlePrListKeydown");
    expect(source).toContain('scope: "view:github"');
    expect(source).toContain('"github.next_pr"');
    expect(source).toContain('"github.prev_pr"');
    expect(source).toContain('"github.focus_filter"');
    expect(source).toContain('e.key === "Escape"');
    // Asked first: one press closes a popover in front of the list, or something in it, not both.
    expect(source).toMatch(/if \(e\.key === "Escape"\) \{\s*\/\/[^\n]*\s*if \(popoverTakesEscape\(\)\) return;/);
    expect(source).toContain('invoke<CrossRepoPrInbox>("cmd_github_cross_repo_inbox"');
    expect(source).toContain('data-testid="pr-view-inbox"');
    expect(source).toContain('data-testid="cross-repo-inbox"');
  });
});

describe("GitHubPanel's issue, outgoing and release additions", () => {
  it("adds no whole-store array read of its own", () => {
    // repoStoreEffects.contract budgets GitHubPanel at two; these were already there.
    expect(source.match(/\$repoStore\.branches\.find/g)).toHaveLength(2);
  });

  it("mounts the three cards where the design puts them", () => {
    expect(source).toContain("<OutgoingCommitReview />");
    expect(source).toContain("<IssueTaskActions issues={ctx.issues} onReported={() => void loadAll()}>");
    expect(source).toContain("runs={runs}");
  });

  it("mounts unified repo-level Merge Queue & Orchestration sharing PrOrderReport state", () => {
    expect(source).toContain('data-testid="repo-merge-queue-orchestration"');
    expect(source).toContain("<PrOrchestrationPanel");
    expect(source).toContain("sharedPrOrder={prOrder}");
    expect(source).toContain("onRefreshPrOrder={loadPrOrder}");
  });

  it("keys PrOrchestrationPanel on $currentRepoPath and guards onExecuted against repository switches", () => {
    const mountSite = source.slice(
      source.indexOf('data-testid="repo-merge-queue-orchestration"'),
      source.indexOf("</div>", source.indexOf('data-testid="repo-merge-queue-orchestration"')),
    );
    expect(mountSite).toContain("{#key $currentRepoPath}");
    expect(mountSite).toContain("{/key}");
    expect(mountSite).toContain("onExecuted={(message, executedRepo) => {");
    expect(mountSite).toContain("if ($repoStore.currentPath !== executedRepo) return;");
    expect(mountSite).toContain("void reloadThenNotice(message);");
  });

  it("wires batch PR triage, risk chips, risk sorting, and pre-creation branch triage", () => {
    expect(source).toContain("runPrTriageBatch(");
    expect(source).toContain('data-testid="pr-sort-control"');
    expect(source).toContain('data-testid="pr-row-risk"');
    expect(source).toContain('data-testid="pr-row-stack-conflict"');
    expect(source).toContain("sortPullRequestsByRisk(");

    const detail = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "github", "PullRequestDetail.svelte"),
      "utf8",
    );
    expect(detail).toContain("triageRiskTone(");
    expect(detail).toContain("prNumber: number");
    expect(detail).toContain("headOid: detail.head_oid");
    expect(detail).toContain("stack_conflict_label");
    expect(detail).toContain("reviewer_route_label");

    const create = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "github", "PullRequestCreate.svelte"),
      "utf8",
    );
    expect(create).toContain('data-testid="pr-create-local-triage"');
    expect(create).toContain("runPrTriage({");
    expect(create).toContain("triageRiskTone(");
  });
});

describe("GitHubPanel live-poll lifecycle contracts", () => {
  it("drops a poll whose repository is no longer the open one", () => {
    // A resolve can land after the path moved; applying it would show one
    // repository's runs under another's name.
    expect(source).toContain("if ($repoStore.currentPath !== repo) return false;");
  });

  it("creates the driver before the effect that feeds it, and tears it down per repository", () => {
    // Svelte runs effects in declaration order. If the sync effect ran first,
    // its one call would hit a null driver and no-op — and on a repository
    // whose runs arrive already in flight from the panel cache, `runs` never
    // changes again, so nothing would ever start the poll.
    const driverAt = source.indexOf("createLivePoll({");
    const syncAt = source.indexOf("livePoll?.sync(moving)");
    expect(driverAt).toBeGreaterThan(0);
    expect(syncAt).toBeGreaterThan(0);
    expect(driverAt, "the driver effect must be declared first").toBeLessThan(syncAt);
    expect(source).toContain("driver.dispose()");
  });
});

describe("GitHubPanel keys its loads on the repository, not on every repoStore publish", () => {
  // repoStore publishes a fresh object on every commit-message keystroke and
  // status poll; `$repoStore.currentPath` inside an effect re-runs it on all
  // of them. `$currentRepoPath` notifies only on a switch.
  function effectAround(marker: string): string {
    const at = source.indexOf(marker);
    expect(at).toBeGreaterThan(-1);
    const start = source.lastIndexOf("$effect(() => {", at);
    return source.slice(start, source.indexOf("\n  });\n", at));
  }

  it("batches PR triage once per repository and listing", () => {
    const effect = effectAround("void runPrTriageBatch(repoPath, payload)");
    expect(effect).toContain("const repoPath = $currentRepoPath;");
    expect(effect).not.toContain("$repoStore");
  });

  it("does not let an unrelated publish cancel the merge-order load behind a memo hit", () => {
    // The memo and its cancellation live in mergeOrderLoader, tested there.
    const effect = effectAround("orderLoader.sync(repoPath, prs)");
    expect(effect).toContain("const repoPath = $currentRepoPath;");
    expect(effect).not.toContain("$repoStore");
    // No per-run teardown: a re-run for a fresh but equal listing (the cached
    // context replaced by the loaded one) cancelled the load and the memo hit
    // started none, so "loading" stuck. The sync runs untracked, and only the
    // panel's own teardown disposes the loader.
    expect(effect).toContain("untrack(() => orderLoader.sync(repoPath, prs));");
    expect(effect).not.toContain("return () =>");
    expect(source.match(/orderLoader\.dispose\(\)/g)).toHaveLength(1);
  });

  it("hands child panels a repository key that notifies only on a switch", () => {
    // A member read passed as a prop is not memoized by the compiler: the
    // child's prop getter reads the whole store, so PullRequestDetail reloaded
    // and reset its Files tab, and FirebasePanel disarmed a deploy, per publish.
    for (const child of ["PullRequestCreate", "PrOrchestrationPanel", "FirebasePanel"]) {
      const tag = source.slice(source.indexOf(`<${child}`), source.indexOf("/>", source.indexOf(`<${child}`)));
      expect(tag, child).toContain("repoPath={$currentRepoPath}");
    }
    // PullRequestDetail stands in two places, through one snippet that is given the key.
    const details = source.match(/\{@render prDetail\([^\n]*\)\}/g) ?? [];
    expect(details).toHaveLength(2);
    // The pinned one's `repoPath` is a `@const` of the same key, itself compared by value.
    expect(source).toContain("{@const repoPath = $currentRepoPath}");
    for (const use of details) expect(use).toMatch(/, (?:\$currentRepoPath|repoPath), /);
    expect(source).not.toContain("repoPath={$repoStore.currentPath}");
  });

  it("filters runs to the branch through a strictly-equal branch name", () => {
    expect(source).toContain('runsOnBranch(runs, runsThisBranch ? (checkedOutBranch ?? "") : "")');
    expect(source.indexOf("const checkedOutBranch = $derived($repoStore.currentBranch);")).toBeLessThan(
      source.indexOf("const visibleRuns = $derived("),
    );
  });
});

describe("GitHubPanel pull request search on GitHub", () => {
  it("asks GitHub only when a person submits the search", () => {
    expect(source.split('"cmd_github_pr_search"')).toHaveLength(2);
    // Enter, the button, a preset only GitHub can answer, and the reload of a
    // search already on screen.
    expect(source.match(/searchPrs\(\)/g)).toHaveLength(5);
    expect(source).toContain("if (prSearch) tasks.push(searchPrs());");
  });

  it("shows a search's rows only while the box and the picker still say that search", () => {
    expect(source).toContain("prSearchRead.query === prQuery.trim() && prSearchRead.state === prState ? prSearchRead : null");
    expect(source).toContain("filterPullRequests(activePrs, prFacet, prQuery, ctx?.viewer_login)");
  });

  it("never pages or counts a search as the queue, and says when it was cut", () => {
    expect(source).toContain("{#if !prSearch && (prsHasNext || prsExtraPagesLoaded)}");
    expect(source).toContain('{#if prState === "open" && activePrs.length > 0 && !prSearch}');
    expect(source).toContain("{#if prSearch.truncated}");
    expect(source).toContain("pull request on GitHub matches this search");
  });

  it("drops a search with the repository or remote it was made in", () => {
    const clear = source.slice(source.indexOf("function clearPrFilter"), source.indexOf("function openDirectPrLookup"));
    expect(clear).toContain("dropPrSearch();");
    expect(source.match(/dropPrSearch\(\);/g)!.length).toBeGreaterThanOrEqual(2);
  });
});

describe("GitHubPanel when the default repository changes outside the app", () => {
  const between = (from: string, to: string) => source.slice(source.indexOf(from), source.indexOf(to));

  it("drops the old repository's rows before either refresh shows the new one", () => {
    // Actions take their repository from `ctx`. A row kept from the old one would
    // check out, or dispatch, whatever has the same number or file in the new one.
    for (const body of [
      between("async function loadFor(", "async function refreshQuietly("),
      between("async function refreshQuietly(", "/** \"Couldn't <verb>"),
    ]) {
      const follow = body.indexOf("followRepository(repo, next);");
      expect(follow).toBeGreaterThan(-1);
      expect(follow).toBeLessThan(body.indexOf("showContext(repo, next);"));
    }
    const follow = between("function followRepository(", "/** Puts a read that worked on screen");
    expect(follow).toContain("dropRemoteRows();");
    expect(follow).toContain("remoteEpoch += 1;");
    expect(follow).toContain("void loadWorkflowsFor(repo);");
    const drop = between("function dropRemoteRows(", "function followRepository(");
    for (const cleared of ["workflows = null;", "prOverride = null;", "dropPrSearch();"]) {
      expect(drop).toContain(cleared);
    }
  });
});
