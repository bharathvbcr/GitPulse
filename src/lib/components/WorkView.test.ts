// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import type { RepoState } from "../stores/repoStore";
import WorkView from "./WorkView.svelte";
import { stripMarkupComments } from "../dom/markupText";
import { ALL_STATUSES } from "../work/projection";
import { functionBody } from "../stores/sourceScan";

const mockRepo = vi.hoisted(() => ({
  currentPath: null as string | null,
  currentBranch: null as string | null,
  isBare: false,
  isLoading: false,
  error: null as string | null,
  hasHydrated: true,
  statusUnavailableSince: null as number | null,
  probeFailed: false,
  conflicted: false,
}));

vi.mock("../stores/repoStore", async (importOriginal) => {
  const real = await importOriginal<typeof import("../stores/repoStore")>();
  const fieldStore = <T,>(read: () => T) => ({
    subscribe: (run: (value: T) => void) => {
      run(read());
      return () => {};
    },
  });
  const statuses = () =>
    mockRepo.conflicted
      ? [{ ...({} as RepoState["statuses"][number]), path: "a.txt", is_conflicted: true }]
      : [];
  const merge = (value: RepoState): RepoState =>
    ({
      ...value,
      currentPath: mockRepo.currentPath,
      currentBranch: mockRepo.currentBranch,
      isBare: mockRepo.isBare,
      isLoading: mockRepo.isLoading,
      error: mockRepo.error,
      hasHydrated: mockRepo.hasHydrated,
      statusUnavailableSince: mockRepo.statusUnavailableSince,
      statuses: statuses(),
      conflictedCount: mockRepo.conflicted ? 1 : 0,
      operation: {
        probeFailed: mockRepo.probeFailed,
        operation: null,
      },
    }) as RepoState;
  const viewState = () => real.deriveRepoStatusViewState(merge({} as RepoState));
  return {
    ...real,
    currentRepoPath: fieldStore(() => mockRepo.currentPath),
    repoStatusViewState: fieldStore(viewState),
    repoStore: {
      ...real.repoStore,
      currentPath: fieldStore(() => mockRepo.currentPath),
      isLoading: fieldStore(() => mockRepo.isLoading),
      statusUnavailableSince: fieldStore(() => mockRepo.statusUnavailableSince),
      statuses: fieldStore(statuses),
      conflictedCount: fieldStore(() => (mockRepo.conflicted ? 1 : 0)),
      repoStatusViewState: fieldStore(viewState),
      subscribe: (run: (value: RepoState) => void) =>
        real.repoStore.subscribe((value) => run(merge(value))),
    },
  };
});

afterEach(() => {
  Object.assign(mockRepo, {
    currentPath: null,
    currentBranch: null,
    isBare: false,
    isLoading: false,
    error: null,
    hasHydrated: true,
    statusUnavailableSince: null,
    probeFailed: false,
    conflicted: false,
  });
});

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "WorkView.svelte"),
  "utf8",
);

describe("WorkView", () => {
  it("renders its header without a repository open", () => {
    const { body } = render(WorkView);
    expect(body).toContain("Dashboard");
    expect(body).toContain("No repository open");
  });

  it("hydrates the cached projection before refetching on remount", () => {
    expect(source).toContain("createRepoPanelCache<{ projection: WorkProjection; loadedAt: number }>()");
    expect(source).toContain("workCache.set(repo, { projection: result, loadedAt: time });");
    expect(source).toContain("workCache.get(repo)");
  });

  /**
   * The tone map is a `Record<PolicyStatus, string>`, so a status added to the
   * union without a colour is a compile error rather than a chip that renders
   * as the default. This asserts the map is actually exhaustive today — a
   * `Record` with a stale key set would still typecheck if the union shrank.
   */
  it("gives every policy status a tone", () => {
    for (const status of ALL_STATUSES) {
      expect(source, `${status} has no tone`).toContain(`${status}:`);
    }
  });

  it("shows unreadable verdicts as their own chip, never as allowed", () => {
    // The failure this guards is the one the whole view exists to avoid: a
    // verdict the ledger recorded and this build could not parse, counted as
    // a clean pass.
    expect(source).toContain("row.verdicts.unparsed > 0");
    expect(source).toContain("unreadable");
    expect(source).not.toContain('?? "allowed"');
  });

  it("states an incomplete screen above the rows, not below them", () => {
    const warning = source.indexOf("degradedSummary");
    const rows = source.indexOf("{#each renderedRows as row");
    expect(warning).toBeGreaterThan(-1);
    expect(rows).toBeGreaterThan(-1);
    expect(source.indexOf("{degraded}")).toBeLessThan(rows);
  });

  it("gives both could-not-check banners a Rescan that is the header's own refresh", () => {
    const banner = (needle: string) => source.slice(source.indexOf(needle), source.indexOf("</div>", source.indexOf(needle)));
    for (const needle of ["Couldn't check overlapping files", "<span>{degraded}</span>"]) {
      const body = banner(needle);
      expect(body).toContain(">Rescan</button>");
      expect(body).toContain("void refresh($repoStore.currentPath)");
    }
  });

  it("tells an absent task store apart from a task store with nothing in it", () => {
    // The distinction is still consulted and still changes what the reader
    // sees — it drives the header subtitle and the catch-all row's label. It
    // no longer produces a dead-end empty state naming DevCouncil, because
    // most readers do not run one and that message gave them nothing to do.
    expect(source).toContain("sources.tasks.present");
    expect(source).toContain("hasTasks");
  });

  it("never sends a reader to a system they may not run", () => {
    // The empty state used to read "This repository has no DevCouncil task
    // store, so there is no task model to project" — accurate, and useless:
    // it named a system the reader has no way to reach from here, on a screen
    // that was otherwise blank.
    // Comments are stripped first: the property is about text a reader sees,
    // and this file's comments legitimately discuss DevCouncil when explaining
    // why a column is hidden from people who do not run one.
    const rendered = stripMarkupComments(source);
    const emptyState = rendered.slice(rendered.indexOf("Nothing in flight"));
    expect(emptyState).not.toContain("DevCouncil");
  });

  it("keys rows on something that exists in every repository", () => {
    // Keying on task id collapsed a repository with no task store into a
    // single row labelled "Not bound to a task". Rows are keyed on `key`,
    // which is the worktree path when there is no task model.
    // Prefer row.key; fall back to an index-suffixed unbound sentinel so two
    // unbound rows cannot collide under Svelte 5's each_key_duplicate.
    expect(source).toContain("as row, i (row.key || `__unbound:${i}`)");
    expect(source).not.toContain("as row (row.taskId");
  });

  it("renders a narrowed list that is derived from the projection, not a second one", () => {
    // The strip's counts and the rows must answer to the same list, or a
    // tile can say three and the list show none of them.
    expect(source).toContain("filterWorkRows(projection.rows, facet, query)");
    expect(source).toContain("{#each renderedRows as row");
  });

  // Rendered in harness/repo-churn.html: a filter matching nothing says "No
  // row matches this filter" (never "Nothing in flight") and counts what it
  // hid; Clear filter brings the rows back; the Uncommitted changes facet is a
  // pressed toggle that narrows the rows; a failed collision scan says it
  // could not check; the Current repository section is drawn.
  it("clears the narrowing when the repository changes", () => {
    // A filter carried across a repository switch hides rows the reader has
    // never seen, for a reason that scrolled off screen with the old repo.
    // Keyed on the repository path store, which notifies only on a switch.
    expect(source).toMatch(/facet = "all";\s+query = "";/);
    const start = source.indexOf("$effect(() => {\n    void $currentRepoPath;\n    untrack(() => {\n      facet = \"all\";");
    expect(start).toBeGreaterThan(-1);
    const effect = source.slice(start, start + 200);
    expect(effect.indexOf("untrack(() => {")).toBeLessThan(effect.indexOf('facet = "all"'));
  });

  it("resets the row page without tracking the limit write", () => {
    const start = source.indexOf("void facet; void query; void $currentRepoPath");
    expect(start).toBeGreaterThan(-1);
    const effect = source.slice(start, start + 160);
    expect(effect).toContain("untrack(() => {");
    expect(effect.indexOf("untrack(() => {")).toBeLessThan(effect.indexOf("rowLimit = 100"));
  });

  it("says where the reader is standing, and admits when it has not measured it", () => {
    // The branch list arrives progressively; rendering its pre-fetch zeroes
    // claims parity with a remote nobody has asked about.
    expect(source).toContain("hereSummary(");
    expect(source).toContain("here.unmeasured");
    expect(source).toContain("sync not measured yet");
  });

  it("never reports a failed operation probe as an idle worktree", () => {
    // A probe that could not run leaves the same empty space as a worktree
    // with nothing parked in it, which is the one thing this screen may not
    // let happen.
    expect(source).toContain("$repoStore.operation.probeFailed");
    expect(source).toContain("Couldn't check for a parked merge or rebase here");
  });

  it("surfaces a parked operation, which is the one thing that needs a person", () => {
    expect(source).toContain("row.operation");
    expect(source).toContain("headline(row.operation)");
  });

  it("lets the reader act on a row rather than only read it", () => {
    // A row you cannot open is a report. The whole value of showing that a
    // worktree is stuck is being one click from the view that unsticks it.
    expect(source).toContain("openWorktree");
    expect(source).toContain("openPathFor");
    expect(source).toContain("repoStore.openRepo");
  });

  it("names the agent from the directory, not a hard-coded product", () => {
    expect(source).toContain("agentKindsOn");
    expect(source).not.toContain("isAgentWorktree");
    expect(source).toContain("{kind}");
  });

  it("does not print a ledger column to a reader with no ledger", () => {
    expect(source).toContain("projection.sources.ledger.present");
  });

  it("opens the stuck worktree, not the first one on the row", () => {
    expect(source).toContain("openPathFor(row)");
    // A parked operation goes to Overview, which leads with the conflict editor
    // while one is parked — the same section, so it never leaves the view the
    // row was clicked in. Anything else lands on the working-tree diff, a
    // section of History.
    expect(source).toContain("showConflicts();\n          else reviewChanges();");
    expect(source).toContain('repoStore.setActiveTab("history", "graph")');
  });

  it("sends every Resolve control to Overview, and scrolls the editor into view when already there", () => {
    // Policy retired; a button that switched to a section that no longer
    // exists would do nothing, and one that only switched would do nothing
    // from Overview itself, where the reader may be scrolled among the rows.
    expect(source).not.toContain('"policy"');
    const body = functionBody(source, "showConflicts");
    // The one door navigates and leaves a request the Overview pane takes,
    // which scrolls to the editor whether or not the switch remounted it.
    expect(body).toContain("openConflicts();");
    expect(source.match(/onclick=\{showConflicts\}/g)).toHaveLength(7);
  });

  it("renders a disabled Conflicts action in the header when no repository is open", () => {
    const { body } = render(WorkView);
    const match = body.match(/<button[^>]*data-testid="overview-conflicts-btn"[^>]*>/);
    expect(match).not.toBeNull();
    expect(match?.[0]).toContain("disabled");
    expect(body).not.toContain('data-testid="overview-repo-conflicts-btn"');
  });

  it("keeps header Conflicts disabled without chips and avoids interactive Resolve buttons when bare and probeFailed", () => {
    Object.assign(mockRepo, { currentPath: "/bare/repo.git", isBare: true, probeFailed: true });
    const { body } = render(WorkView);
    const btnStart = body.indexOf('data-testid="overview-conflicts-btn"');
    const openTagStart = body.lastIndexOf("<button", btnStart);
    const closeTagEnd = body.indexOf("</button>", btnStart);
    const headerBtnHtml = body.slice(openTagStart, closeTagEnd);
    expect(headerBtnHtml).toContain("disabled");
    expect(headerBtnHtml).toContain('aria-label="Conflicts"');
    expect(headerBtnHtml).toContain('title="Bare repositories have no working tree to resolve"');
    expect(headerBtnHtml).toContain(">Conflicts</span>");
    expect(headerBtnHtml).not.toContain("Resolve conflicts");
    expect(headerBtnHtml).not.toContain("Unchecked");
    expect(headerBtnHtml).not.toContain("gp-chip");
    expect(body).not.toContain('data-testid="overview-repo-conflicts-btn"');
    expect(body).not.toContain('data-testid="overview-probe-failed-conflicts-btn"');
    expect(body).toContain("Bare repository");
    expect(body).toContain("Couldn't check for a parked merge or rebase here");
  });

  it("keeps Conflicts and Resolve accessible across clean, draft-only, probe-failed, and conflicted states", () => {
    const headerActionStart = source.indexOf('data-testid="overview-conflicts-btn"');
    expect(headerActionStart).toBeGreaterThan(-1);
    expect(source.indexOf("{#if $repoStore.currentPath}")).toBeGreaterThan(headerActionStart);
    const headerButtonTag = source.slice(source.lastIndexOf("<button", headerActionStart), source.indexOf(">", headerActionStart) + 1);
    expect(headerButtonTag).toContain("aria-expanded=");
    expect(headerButtonTag).toContain("aria-controls=");
    expect(headerButtonTag).toContain("aria-label=");
    expect(headerButtonTag).toContain("disabled={!$repoStore.currentPath || $repoStore.isBare}");

    const repoButtons = source.match(/data-testid="overview-repo-conflicts-btn"/g);
    expect(repoButtons).toHaveLength(2);
    expect(source).toContain("data-testid=\"overview-probe-failed-conflicts-btn\"");
    expect(source).toContain("data-testid=\"work-row-resolve-current\"");
    expect(source).toContain("const { conflictedCount, statuses } = repoStore;");
    expect(source).toContain("conflictsPanelOpen");
  });

  it("refreshes when repository status generation changes", () => {
    expect(source).toContain("const generation = $derived($repoStore.generation);");
    const start = source.indexOf("$effect(() => {\n    const repo = $currentRepoPath;\n    void generation;");
    expect(start).toBeGreaterThan(-1);
    expect(source.slice(start, start + 220)).toContain("if (repo) refresh(repo);");
    // The hydration from cache keys on the repository alone and is declared
    // first, so a switch hydrates before it refreshes.
    expect(source.indexOf("projection = cached?.projection ?? null;")).toBeLessThan(start);
  });

  it("shows an insights strip derived from the projection, not a second guess", () => {
    expect(source).toContain("insightSummary(projection)");
    expect(source).toContain("Agent worktrees");
    expect(source).toContain("unscanned");
  });

  it("offers MCP setup without sending the reader to a system they may not run", () => {
    expect(source).toContain("gitpulse:settings");
    expect(source).toContain("Connect an agent");
    expect(source).toContain("Agents read this same snapshot over MCP 2.0");
    expect(source).not.toContain("gitpulse_insights");
  });

  it("offers named review and repository navigation actions", () => {
    expect(source).toContain("Review changes");
    expect(source).toContain('repoStore.setActiveTab("code", "explorer")');
    expect(source).toContain('repoStore.setActiveTab("history", "graph")');
  });

  it("marks the current worktree and shows each worktree's path", () => {
    expect(source).toContain("Current worktree");
    expect(source).toContain("{row.worktrees[0].worktree.path}");
  });

  it("keeps the disclosures in order, collapsed, and nothing new above the rows", () => {
    const order = [
      "Remotes, submodules and stash",
      "Branch chains and stacked diffs",
      "<BranchTagCleanup bind:open={showCleanup} />",
      "<PolicyActivity bind:open={showActivity} />",
    ].map((marker) => source.indexOf(marker));
    expect(order.every((index) => index > -1)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);
    // All four sit after the rows.
    expect(order[0]).toBeGreaterThan(source.indexOf("{#each renderedRows as row"));
    // None starts open: only the reader or a deep link expands one.
    for (const name of ["showRepoDetail", "showStackDetail", "showCleanup", "showActivity"]) {
      expect(source).toContain(`let ${name} = $state(false);`);
    }
  });

  it("draws no cleanup disclosure with no repository open", () => {
    const { body } = render(WorkView);
    // No repository: the disclosures are about a repository, so none is drawn.
    expect(body).not.toContain("Branch and tag cleanup");
  });
});

describe("WorkView deep links", () => {
  it("says why nothing opened when the card is not offered, instead of a dead click", () => {
    // Policy activity is hidden while Manvi is absent and nothing is recorded.
    // The request is already taken, so it cannot fire later; the reader is
    // told rather than left at the top of Overview wondering.
    const body = functionBody(source, "revealFocus");
    const missing = body.slice(body.indexOf("if (!section) {"));
    expect(missing).toContain("toastStore.info(");
    expect(missing.indexOf("toastStore.info(")).toBeLessThan(missing.indexOf("return;"));
  });

  it("takes only the requests whose card lives on a view, on mount and on every change", () => {
    expect(source).toContain('takeManviFocusFor("view")');
    expect(source).toContain("$manviFocusRequest");
    expect(source).not.toContain("takeManviFocus()");
  });

  it("expands the disclosure before looking for the anchor", () => {
    const reveal = source.slice(source.indexOf("async function revealFocus"));
    expect(reveal.indexOf("showCleanup = true")).toBeLessThan(
      reveal.indexOf("document.getElementById(manviSectionId(id))"),
    );
    expect(reveal.indexOf("showActivity = true")).toBeLessThan(
      reveal.indexOf("document.getElementById(manviSectionId(id))"),
    );
    expect(reveal).toContain("await tick();");
  });

  it("lands instantly and moves focus with the scroll", () => {
    // Smooth scrolling never advances in a webview that is not compositing,
    // which turns the whole deep link into a no-op; every other
    // scroll-into-view in the app is instant too.
    expect(source).not.toContain('behavior: "smooth"');
    expect(source).toContain('section.scrollIntoView({ block: "start" });');
    expect(source).toContain("section.focus({ preventScroll: true });");
  });

  it("re-aligns over the page's settle, and yields to a scroll gesture", () => {
    // Cards above the target grow as their data arrives; without the second
    // pass the reader lands just under the heading they asked for.
    expect(source).toContain("const REALIGN_DELAYS_MS = [0, 250];");
    expect(source).toContain("window.addEventListener(event, clearRealign, { once: true, passive: true });");
  });

  it("flashes the landing cue for 1.6 s, then drops it with its timers and listeners on teardown", () => {
    expect(source).toContain('section.classList.add("gp-focus-flash");');
    expect(source).toContain("window.setTimeout(() => clearFlash(), 1600)");
    expect(source).toContain('flashed?.classList.remove("gp-focus-flash");');
    const teardown = source.slice(source.indexOf("return () => {\n      clearFlash();"));
    expect(teardown).toContain("clearRealign();");
    expect(teardown).toContain("window.removeEventListener(event, clearRealign);");
  });

  it("offers the policy journal unless Manvi is known to be absent", () => {
    expect(source).toContain("policyActivityVisible(");
    expect(source).toContain("{#if showPolicyActivity}");
  });

  it("sits flush with the section pane above the header and ends with gp-page's buffer below the last block", () => {
    // The page header (PageHeader) sits flush under the section tabs; the
    // blocks start one gap step under it. Under the last block the scroller
    // keeps the buffer every page has (gp-page's padding-block-end), so the
    // last section is not flush against the status bar -- this used to pin
    // "nothing pads under the last block", which is the defect. Inline padding
    // stays so the bands still inset from the sides.
    const ruleStart = source.indexOf(".work-overview {");
    const rule = source.slice(ruleStart, source.indexOf("}", ruleStart));
    expect(rule).toContain("padding-block-start: var(--gp-space-2)");
    expect(rule).not.toMatch(/(^|\n)\s*padding(?:-block)?\s*:/);
    expect(rule).not.toContain("padding-block-end");
    const markupStart = source.indexOf('class="work-overview');
    const markup = source.slice(markupStart, source.indexOf(">", markupStart));
    expect(markup).toMatch(/\bgp-page\b/);
    expect(markup).not.toMatch(/\b(?:p|py|pt|pb)-\d/);
  });
});

describe("WorkView's lazily loaded disclosures", () => {
  const source = readFileSync(new URL("./WorkView.svelte", import.meta.url), "utf8");

  it("waits for the requested disclosure's chunk before looking for its section", () => {
    // Branch and tag cleanup and Policy activity load as chunks of their own.
    // A deep link that looked one tick later found nothing while the chunk was
    // still in flight, and told the user the card had nothing to show.
    const reveal = source.slice(source.indexOf("async function revealFocus"));
    const awaitCleanup = reveal.indexOf("await loadBranchTagCleanup()");
    const awaitActivity = reveal.indexOf("await loadPolicyActivity()");
    const lookup = reveal.indexOf("document.getElementById(manviSectionId(id))");
    expect(awaitCleanup).toBeGreaterThan(-1);
    expect(awaitActivity).toBeGreaterThan(-1);
    expect(awaitCleanup).toBeLessThan(lookup);
    expect(awaitActivity).toBeLessThan(lookup);
  });

  it("can retry a chunk that failed to load instead of replaying the rejection", () => {
    expect(source).toContain("cleanupModule = null;");
    expect(source).toContain("activityModule = null;");
    expect(source).toContain("onclick={() => cleanupAttempt++}>Try again</button>");
    expect(source).toContain("onclick={() => activityAttempt++}>Try again</button>");
    expect(source).toContain("{#key cleanupAttempt}");
    expect(source).toContain("{#key activityAttempt}");
  });
});

describe("WorkView repoStatusViewState guards", () => {
  it("renders Status stale with a refresh button instead of working tree clean when status polls stall", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/stale",
      currentBranch: "main",
      hasHydrated: true,
      statusUnavailableSince: 1_700_000_000_000,
    });
    const { body } = render(WorkView);
    expect(body).toContain('data-testid="work-status-stale"');
    expect(body).toContain("Status stale");
    expect(body).toContain("Refresh");
    expect(body).not.toContain("working tree clean");
    expect(source).toContain("onclick={() => void repoStore.refresh()}");
  });

  it("renders Status unavailable with Try again instead of working tree clean on error", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/error",
      currentBranch: "main",
      error: "git status failed",
      hasHydrated: false,
    });
    const { body } = render(WorkView);
    expect(body).toContain('data-testid="work-status-error"');
    expect(body).toContain("Status unavailable");
    expect(body).toContain("Try again");
    expect(body).not.toContain("working tree clean");
  });

  it("renders Status loading instead of working tree clean while loading", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/loading",
      currentBranch: "main",
      isLoading: true,
      hasHydrated: false,
    });
    const { body } = render(WorkView);
    expect(body).toContain('data-testid="work-status-loading"');
    expect(body).toContain("Status loading");
    expect(body).not.toContain("working tree clean");
  });

  it("enforces error > loading > stale precedence via repoStatusViewState", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/precedence",
      currentBranch: "main",
      error: "boom",
      isLoading: true,
      hasHydrated: true,
      statusUnavailableSince: 12345,
    });
    const errBody = render(WorkView).body;
    expect(errBody).toContain('data-testid="work-status-error"');
    expect(errBody).not.toContain('data-testid="work-status-loading"');
    expect(errBody).not.toContain('data-testid="work-status-stale"');

    mockRepo.error = null;
    const loadBody = render(WorkView).body;
    expect(loadBody).toContain('data-testid="work-status-loading"');
    expect(loadBody).not.toContain('data-testid="work-status-stale"');

    expect((source.match(/onclick=\{\(\) => void repoStore\.refresh\(\)\}/g) ?? []).length).toBeGreaterThanOrEqual(2);
  });

  it("renders working tree clean when hydrated, healthy, and empty", () => {
    Object.assign(mockRepo, {
      currentPath: "/r/clean",
      currentBranch: "main",
      hasHydrated: true,
    });
    const { body } = render(WorkView);
    expect(body).toContain("working tree clean");
    expect(body).not.toContain('data-testid="work-status-error"');
    expect(body).not.toContain('data-testid="work-status-loading"');
    expect(body).not.toContain('data-testid="work-status-stale"');
  });
});

describe("WorkView pull request rows", () => {
  const list = source.slice(source.indexOf("{#each row.pullRequests as pr"), source.indexOf("{#if renderedRows.length < visibleRows.length}"));

  it("open in the app, with the card on hover and the browser as the second way", () => {
    expect(list).toContain("openPullRequest(pr.number, { repoPath: $currentRepoPath, url: pr.url })");
    expect(list).toContain("data-tip-pr={pr.number}");
    expect(list).toContain("data-tip-pr-repo={$currentRepoPath}");
    expect(list).toContain("openGithub(pr.url)");
  });

  it("tone checks and review through the shared table", () => {
    expect(list).toContain("data-tone={checks.tone}");
    expect(list).toContain("data-tone={review.tone}");
    expect(list).not.toContain("pr.review_decision");
  });
});
