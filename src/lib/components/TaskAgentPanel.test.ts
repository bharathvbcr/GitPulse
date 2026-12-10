import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

// The behaviour lives in pure owners (`terminal/checkoutLabel.ts`,
// `workbench/taskSessions.ts`, `workbench/taskTerminal.ts`), tested there;
// the browser harness `task-runs` drives the pane itself. These pin that the
// pane reaches those owners instead of keeping its own copies.
const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "TaskAgentPanel.svelte"), "utf8");
const boardSource = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "TaskBoard.svelte"), "utf8");
const agentsViewSource = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "AgentsView.svelte"), "utf8");
const editorSource = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "TaskEditor.svelte"), "utf8");

// ADVERSARIAL (L1, ft-67f95e2d item 3): `asksForReader` reads a module flag that
// Svelte cannot track. A `$derived` that reaches it through a pure function is
// not recomputed when the reader flips the setting, so the pane's count and the
// board's chip keep the old answer until the next poll or activity tick, while
// the tray (whose store lists the interface store as an input) updates at once.
describe("the bell setting reaches the pane and the board without a reload", () => {
  it("the pane's asking count depends on the setting, so a toggle recomputes it", () => {
    const asking = /const askingCount = \$derived\([^;]*\);/.exec(source)?.[0] ?? "";
    expect(asking).toContain("bellAsksForReader");
  });

  it("the board's per-task agent summaries depend on the setting, so a toggle recomputes them", () => {
    const start = boardSource.indexOf("const agentsByTask = $derived.by");
    expect(start).toBeGreaterThan(-1);
    const derivation = boardSource.slice(start, boardSource.indexOf("\n  });", start));
    expect(derivation).toContain("bellAsksForReader");
  });
});

// The 1 s clock effect writes `now` when it starts, and `now` rebuilds `live` as a new array.
// An effect that read `live` re-ran for its own write whenever Date.now() had moved on, which on a
// slow host it always had: effect_update_depth_exceeded and an 8-12 s main-thread stall in the
// `task-runs` page on the Linux runner (about half of its runs). It reads a boolean instead.
describe("the clock effect does not depend on what its own write rebuilds", () => {
  it("asks anyLive (a boolean), not the live array, and pauses when the Agents tab is hidden", () => {
    expect(source).toContain("const anyLive = $derived(live.length > 0);");
    expect(source).toContain("if (!tabActive || !anyLive) return;");
    expect(source).not.toContain("if (!active || live.length === 0) return;");
  });
});

describe("shared live-runs store and tab gating across TaskBoard, AgentsView, TaskEditor, and TaskAgentPanel", () => {
  it("all three views acquire the shared live-runs store instead of separate pollers", () => {
    for (const [name, text] of [
      ["TaskBoard.svelte", boardSource],
      ["AgentsView.svelte", agentsViewSource],
      ["TaskAgentPanel.svelte", source],
    ] as const) {
      expect(text, name).toContain("createBoardAgents()");
    }
  });

  it("TaskEditor gates TaskAgentPanel with tabActive={active && tab === \"agent\"}", () => {
    expect(editorSource).toContain('tabActive={active && tab === "agent"}');
  });

  it("TaskAgentPanel derives live runs and pending counts from the shared store and pauses timers/history when tabActive is false", () => {
    expect(source).not.toContain("listLiveTaskRuns");
    expect(source).not.toContain("listPendingDecisions");
    expect(source).not.toContain("readPendingRequests");
    expect(source).toContain("if (!tabActive || !anyLive) return;");
    expect(source).toContain("if (loading || disposed || !tabActive) return;");
    expect(source).toContain("if (disposed || !tabActive) return;");
    // Tab badges remain current via the shared store while the sheet is active.
    expect(source).toContain("const liveRuns = $derived($boardAgents.runs.filter((run) => run.task_id === task.id));");
    expect(source).toContain("const pending = $derived($boardAgents.pending);");
    expect(source).toContain("$effect(() => { onCount?.(live.length); });");
    expect(source).toContain("$effect(() => { onAttention?.(askingCount); });");
  });
});

describe("TaskAgentPanel checkout links", () => {
  it("names an attempt's checkout by the canonical rule, not a private basename", () => {
    // A private `checkoutName` returned the path's last segment, which for an
    // agent worktree is a slug with no repository, and disagreed with the
    // tab strip's `repoFamily.checkoutName`.
    expect(source).not.toMatch(/function checkoutName\(/);
    expect(source).toContain("describeCheckout(run.cwd, $repoStore.openTabs, pathOpts)");
  });

  it("decides a shared checkout from the run and its live peers", () => {
    expect(source).toContain("checkoutChanges(run.cwd, $repoStore.openTabs, pathOpts, { runId: run.id, peers: live })");
  });

  it("offers Open checkout for each attempt, through the checkout-root owner", () => {
    expect(source).toContain("openAttemptCheckout(run)");
    expect(source).toContain('data-testid="agent-open-checkout"');
  });

  it("says where the released worktree stays rather than implying it is gone", () => {
    expect(source).toContain("releasedNote(result.run)");
    expect(source).not.toContain('"Released. The checkout is free for another attempt."');
  });
});

describe("a history that could not be read is not an empty task", () => {
  it("the summary and the History empty state name the failed read before saying nothing exists", () => {
    const summary = source.slice(source.indexOf("const summary = $derived.by"));
    expect(summary.indexOf("historyError")).toBeGreaterThan(-1);
    expect(summary.indexOf("historyError")).toBeLessThan(summary.indexOf("No runs yet."));
    const history = source.slice(source.indexOf("{#if !runs.length}"));
    expect(history.indexOf("historyError")).toBeGreaterThan(-1);
    expect(history.indexOf("historyError")).toBeLessThan(history.indexOf("No runs yet."));
  });

  it("keeps the launch form shut until a first read has succeeded, and offers Try again in the banner", () => {
    expect(source).toMatch(/const formOpen = \$derived\(expandedForm \?\? \(readOnce && live\.length === 0\)\);/);
    expect(source).toContain("readOnce = true;");
    const banner = /\{#if historyError\}[^\n]*\{\/if\}/.exec(source)?.[0] ?? "";
    expect(banner).toContain(">Try again</button>");
  });
});

describe("a poll folds the first page into the paged history instead of replacing it", () => {
  const decisions = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "AgentDecisions.svelte"), "utf8");

  it("both lists merge through the one owner and keep no replace-on-refresh path", () => {
    for (const text of [source, decisions]) expect(text).toContain("mergeLoadedPage(");
    expect(source).not.toContain(": page.items;");
    expect(decisions).not.toContain("(more ? rows : [])");
    expect(decisions).not.toContain("questions = more ?");
  });

  it("a head poll keeps the cursor the reader paged to", () => {
    for (const text of [source, decisions]) {
      expect(text).toContain("pagedBeyond = true");
      expect(text).toContain("if (more || !pagedBeyond) cursor = page.next_cursor;");
    }
  });

  it("says why Load more stops at the cap instead of disabling it silently", () => {
    expect(source).toContain(`data-testid="agents-history-cap"`);
    expect(source).not.toContain("runs.length >= MAX_LOADED_RUNS}>Load more");
    expect(decisions).not.toContain("rows.length >= 180}>Load more");
    expect(decisions).toContain("The rest are not loaded here.");
  });
});

describe("one action in flight no longer freezes every card", () => {
  it("has no shared busy flag; every button is gated per card", () => {
    expect(source).not.toContain("disabled={busy}");
    expect(source).not.toMatch(/\bbusy = (true|false)/);
    expect(source).toContain("canAct(run.id, inflight, mutationHolder");
  });

  it("every act() call names the verb its card shows and says whether it takes the git slot", () => {
    const calls = source.match(/\bact\(run, \{[^}]*\}/g) ?? [];
    const sites = source.match(/\bact\(run[,)]/g) ?? [];
    expect(sites.length).toBeGreaterThan(10);
    expect(calls.length).toBe(sites.length);
    for (const call of calls) expect(call).toMatch(/label: "[A-Z][a-z ]+", mutates: (true|false)/);
  });

  it("only merge, discard, release, resume, recover and trust take the slot", () => {
    const taking = (source.match(/act\(run, \{ label: "[^"]*", mutates: true \}/g) ?? []).map((call) => /label: "([^"]*)"/.exec(call)?.[1]).sort();
    expect(taking).toEqual(["Discarding", "Merging", "Releasing", "Resuming", "Resuming", "Trusting"]);
  });
});

describe("TaskAgentPanel Resume conversation supports both Claude Code and Antigravity", () => {
  it("gates both the mutating slot check and Resume conversation button on claude or agy", () => {
    expect(source).not.toContain('run.provider === "claude" && RESUMABLE.includes(run.state)');
    expect(source).toContain('(run.provider === "claude" || run.provider === "agy") && RESUMABLE.includes(run.state)');
    const resumeBtnMatches = source.match(/\(run\.provider === "claude" \|\| run\.provider === "agy"\) && RESUMABLE\.includes\(run\.state\)/g) ?? [];
    expect(resumeBtnMatches.length).toBe(2);
  });
});

