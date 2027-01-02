// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The delegated-threads panel, the forms beside it, and where a child shows
 * its parent. Rendered with the store filled in, as the page draws them.
 */
import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviAgentsTable from "./MaviAgentsTable.svelte";
import MaviDelegates from "./MaviDelegates.svelte";
import MaviRail from "./MaviRail.svelte";
import MaviTimeline from "./MaviTimeline.svelte";
import MaviView from "./MaviView.svelte";
import { maviStore } from "../../mavi/store.svelte";
import { applyLine, emptyThread } from "../../mavi/reduce";
import { delegation, outcome } from "../../mavi/delegationFixture";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviSummary } from "../../mavi/types";

const read = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");
const rec = (key: string, extra: Partial<ThreadRecord> = {}): ThreadRecord => ({
  key, sessionId: `s-${key}`, title: `Thread ${key}`, target: { kind: "local", root: `/repo/${key}` }, mode: "ask", model: null,
  conversationId: null, createdAt: 1, lastActivityAt: 1, seenAt: 1, movedToTerminalAt: null, ...extra,
});
const live = (id: string, phase = "idle") =>
  ({ id, backend: "claude", target: { kind: "local", root: "/repo" }, mode: "ask", model: null, phase, conversation_id: null, pending: 0, turns: 1, cost_usd: 0, touched: [], background_tasks: 0, started_at_ms: 1, last_activity_ms: 1, exit: null, exit_ok: true, last_turn: null }) as unknown as MaviSummary;

const panel = (running = true) => render(MaviDelegates, { props: { threadKey: "p", running, onOpen: () => {}, onReview: () => {} } }).body;

beforeEach(() => {
  maviStore.records = [rec("p"), rec("c1", { parentKey: "p", delegationId: "d1", backend: "codex" })];
  maviStore.summaries = { "s-p": live("s-p"), "s-c1": live("s-c1") };
  maviStore.timelines = { p: emptyThread(), c1: emptyThread() };
  maviStore.sharedContext = {};
  maviStore.delegations = {};
  maviStore.delegationsState = "ready";
  maviStore.panes = [{ id: "p1", key: "p" }];
  maviStore.focusedPaneId = "p1";
});

describe("the delegated-threads panel", () => {
  it("is absent until something is delegated", () => {
    maviStore.records = [rec("p")];
    expect(panel()).not.toContain("mavi-delegates");
  });

  it("folds to a line, but keeps a thread that needs the person in view", () => {
    maviStore.delegations = {
      d1: delegation({ status: "needs_you", title: "Waiting one" }),
      d2: delegation({ id: "d2", child_key: "c2", title: "Busy one" }),
    };
    const html = panel();
    expect(html).toContain("1 working · 1 needs you");
    expect(html).toContain("Waiting one");
    expect(html).toContain("Open request");
    expect(html).not.toContain("Busy one");
  });

  it("never answers a child's request from the parent", () => {
    const source = read("./MaviDelegates.svelte");
    expect(source).not.toMatch(/MaviApproval|maviStore\.answer|maviClient/);
  });

  it("offers a held result, and only to an agent that is running", () => {
    maviStore.delegations = { d1: delegation({ status: "completed", delivery: "held", outcome: outcome() }) };
    const button = (html: string) => /<button[^>]*>(?:(?!<\/button>)[\s\S])*Send result to agent/.exec(html)![0].split("<button").at(-1)!;
    expect(button(panel(true))).not.toMatch(/ disabled/);
    expect(button(panel(false))).toMatch(/ disabled/);
  });

  it("says that nothing is known about children from before a restart", () => {
    expect(panel()).toContain("1 earlier");
    expect(read("./MaviDelegates.svelte")).toContain("Waylode restarted since these ran");
    maviStore.delegationsState = "loading";
    expect(panel()).not.toContain("earlier");
  });
});

describe("a list of delegated threads that could not be read", () => {
  it("is said even when nothing is known to be delegated, with a way to ask again", () => {
    maviStore.records = [rec("p")];
    maviStore.delegationsState = "failed";
    maviStore.delegationsError = "no answer";
    const html = panel();
    expect(html).toContain("some may be running: no answer");
    expect(html).toContain("Try again");
  });

  it("is not claimed of a thread that can have none", () => {
    maviStore.delegationsState = "failed";
    maviStore.records = [rec("p", { target: { kind: "ssh", host: "box", dir: "~" } })];
    expect(panel()).not.toContain("Try again");
  });
});

describe("where a child shows its parent", () => {
  it("in its pane header, its rail row and the Agents window", () => {
    maviStore.panes = [{ id: "p1", key: "c1" }];
    const html = render(MaviView).body;
    expect(html).toContain("Delegated by Thread p");
    const rail = render(MaviRail, { props: { onNew: () => {}, onOpen: () => {} } }).body;
    expect(rail.indexOf('data-thread-key="p"')).toBeLessThan(rail.indexOf('data-thread-key="c1"'));
    expect(rail).toContain("mavi-thread-child");
    expect(rail.match(/mavi-group-label/g)).toHaveLength(1);
    const row = { key: "c1", title: "Thread c1", where: "c1", root: null, ssh: false, live: true, presence: "Idle", status: "idle" as const, attention: "", needsAction: false, edited: 0, lastActivityAt: 1, backend: "codex" as const, parent: "Thread p" };
    const table = render(MaviAgentsTable, { props: { rows: [row], columnVisible: () => true } }).body;
    expect(table).toContain("Delegated by “Thread p”");
    expect(table).toContain("Codex");
  });
});

describe("Claude-only controls", () => {
  it("are not offered on another agent's thread", () => {
    maviStore.panes = [{ id: "p1", key: "c1" }];
    const codex = render(MaviView).body;
    expect(codex).not.toContain('aria-label="Continue in terminal"');
    expect(codex).not.toContain("Codex threads can't take attached files");
    maviStore.panes = [{ id: "p1", key: "p" }];
    expect(render(MaviView).body).toContain('aria-label="Continue in terminal"');
  });

  it("do not promise to resume an ACP agent", () => {
    maviStore.records = [rec("a", { backend: "acp", launcherId: "goose", conversationId: "x" })];
    maviStore.summaries = { "s-a": live("s-a", "ended") };
    maviStore.timelines = { a: emptyThread() };
    maviStore.panes = [{ id: "p1", key: "a" }];
    const html = render(MaviView).body;
    expect(html).toContain("goose can't pick up a conversation once its agent has ended");
    expect(html).toContain("Start a new agent here");
    expect(html).not.toMatch(/>\s*Resume\s*</);
  });
});

describe("ending and results", () => {
  it("keeps results from delegated threads out of the person's bubbles, folded", () => {
    const thread = emptyThread();
    applyLine(thread, JSON.stringify({ type: "mavi_user", origin: "delegation", turn: 1, text: "### A (delegation d1)\nSecret body" }), 1);
    const html = render(MaviTimeline, {
      props: { thread, root: null, working: false, onAnswer: async () => {}, onShowTurn: () => {}, onOpenFile: () => {} },
    }).body;
    expect(html).toContain("Results from delegated threads");
    expect(html).toContain('aria-expanded="false"');
    expect(html).not.toContain("Secret body");
  });

  it("says in every place that ends a parent that its delegated threads end too", () => {
    for (const file of ["./MaviEndSessionDialog.svelte", "./MaviRail.svelte", "./MaviAgentsTable.svelte"]) {
      expect(read(file), file).toMatch(/delegated > 0[\s\S]{0,400} too[.;]/);
    }
    expect(read("./MaviView.svelte")).toContain("maviStore.unfinishedDelegations(endDialogTarget.key).length");
  });

  it("says in every place that ends a parent when its delegated threads are not known", () => {
    for (const file of ["./MaviRail.svelte", "./MaviAgentsTable.svelte", "./MaviView.svelte", "./MaviContinueDialog.svelte"]) {
      expect(read(file), file).toContain("maviStore.delegationsUnknown(");
    }
    for (const file of ["./MaviEndSessionDialog.svelte", "./MaviRail.svelte", "./MaviAgentsTable.svelte", "./MaviContinueDialog.svelte"]) {
      expect(read(file).match(/DELEGATIONS_UNKNOWN/g)?.length, file).toBe(2);
    }
  });

  it("compiles without accessibility or other warnings", () => {
    for (const name of ["MaviDelegates", "MaviDelegateForm", "MaviContinueDialog", "MaviAgentFields", "MaviProviderIcon", "MaviDelegationResults"]) {
      expect(compile(read(`./${name}.svelte`), { filename: `${name}.svelte` }).warnings.map((w) => w.message), name).toEqual([]);
    }
  });
});
