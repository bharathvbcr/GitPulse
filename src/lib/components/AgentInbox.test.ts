// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import type { AgentInboxThread } from "../agents/inboxTypes";
import AgentInbox from "./AgentInbox.svelte";

const mockThreads: AgentInboxThread[] = [
  {
    thread_key: "thread-decide-1",
    title: "Database Architecture Selection",
    status: "open",
    ask_type: "decide",
    from_agent: "claude-worker-1",
    to_agent: "developer",
    updated_at_ms: Date.now() - 60000,
    latest_msg: {
      seq: 1,
      from_agent: "claude-worker-1",
      to_agent: "developer",
      kind: "ask",
      body: JSON.stringify({
        ask_type: "decide",
        question: "Should we use SQLite or JSON Lines for agent coordination bus?",
        options: ["SQLite", "JSON Lines", "PostgreSQL"],
        recommendation: "SQLite",
      }),
      branch: "feat/agent-bus",
      created_at_ms: Date.now() - 60000,
      thread_key: "thread-decide-1",
    },
    messages: [
      {
        seq: 1,
        from_agent: "claude-worker-1",
        to_agent: "developer",
        kind: "ask",
        body: JSON.stringify({
          ask_type: "decide",
          question: "Should we use SQLite or JSON Lines for agent coordination bus?",
          options: ["SQLite", "JSON Lines", "PostgreSQL"],
          recommendation: "SQLite",
        }),
        branch: "feat/agent-bus",
        created_at_ms: Date.now() - 60000,
        thread_key: "thread-decide-1",
      },
    ],
  },
  {
    thread_key: "thread-do-2",
    title: "Execute Manual Database Seed",
    status: "open",
    ask_type: "do",
    from_agent: "claude-worker-2",
    to_agent: null,
    updated_at_ms: Date.now() - 120000,
    latest_msg: {
      seq: 2,
      from_agent: "claude-worker-2",
      to_agent: null,
      kind: "ask",
      body: JSON.stringify({
        ask_type: "do",
        question: "Perform verification checklist before release",
        steps: ["Verify schema migrations", "Check test pass rate", "Confirm secret redaction"],
      }),
      branch: "main",
      created_at_ms: Date.now() - 120000,
      thread_key: "thread-do-2",
    },
    messages: [
      {
        seq: 2,
        from_agent: "claude-worker-2",
        to_agent: null,
        kind: "ask",
        body: JSON.stringify({
          ask_type: "do",
          question: "Perform verification checklist before release",
          steps: ["Verify schema migrations", "Check test pass rate", "Confirm secret redaction"],
        }),
        branch: "main",
        created_at_ms: Date.now() - 120000,
        thread_key: "thread-do-2",
      },
    ],
  },
  {
    thread_key: "thread-answered-3",
    title: "Auth Route Configuration",
    status: "answered",
    ask_type: "answer",
    from_agent: "claude-worker-3",
    to_agent: "developer",
    updated_at_ms: Date.now() - 3600000,
    latest_msg: {
      seq: 4,
      from_agent: "developer",
      to_agent: "claude-worker-3",
      kind: "reply",
      body: "Use Bearer token in Authorization header",
      branch: null,
      created_at_ms: Date.now() - 3600000,
      thread_key: "thread-answered-3",
    },
    messages: [
      {
        seq: 3,
        from_agent: "claude-worker-3",
        to_agent: "developer",
        kind: "ask",
        body: JSON.stringify({
          ask_type: "answer",
          question: "Which authentication header format should the client send?",
        }),
        branch: "feat/auth",
        created_at_ms: Date.now() - 7200000,
        thread_key: "thread-answered-3",
      },
      {
        seq: 4,
        from_agent: "developer",
        to_agent: "claude-worker-3",
        kind: "reply",
        body: "Use Bearer token in Authorization header",
        branch: null,
        created_at_ms: Date.now() - 3600000,
        thread_key: "thread-answered-3",
      },
    ],
  },
];

/** The markup without the comments Svelte leaves in it. Repeated, since removing one can join another. */
function withoutComments(html: string): string {
  for (let before = ""; before !== html; ) {
    before = html;
    html = html.replace(/<!--[\s\S]*?-->/g, "");
  }
  return html;
}

describe("AgentInbox", () => {
  it("sends the free-text composer as a reply and only the answer forms as answers", () => {
    const source = readFileSync(new URL("./AgentInbox.svelte", import.meta.url), "utf8");
    const composer = source.slice(source.indexOf("function handleSendCustomReply()"));
    expect(composer.slice(0, composer.indexOf("\n  }"))).toContain("sendResponse(body, false)");
    expect(source.match(/void sendResponse\(.*, true\);/g)).toHaveLength(4);
  });

  it("renders the inbox root element with data-testid", () => {
    const html = render(AgentInbox, { props: { initialThreads: [] } }).body;
    expect(html).toContain('data-testid="agent-inbox"');
    expect(html).toContain("Agent inbox");
    expect(html).toContain('placeholder="Search threads…"');
  });

  it("displays empty state when no threads are present", () => {
    const html = render(AgentInbox, { props: { initialThreads: [] } }).body;
    expect(html).toContain('data-testid="empty-threads"');
    expect(html).toContain("No threads found");
  });

  it("renders thread items with title, badges, agent chips, and timestamps", () => {
    const html = render(AgentInbox, { props: { initialThreads: mockThreads } }).body;
    expect(html).toContain("Database Architecture Selection");
    expect(html).toContain("Execute Manual Database Seed");
    expect(html).toContain("Auth Route Configuration");
    expect(html).toContain("thread-decide-1");
    expect(html).toContain("thread-do-2");
    expect(html).toContain("claude-worker-1");
    expect(html).toContain("claude-worker-2");
  });

  it("displays open asks badge when unresolved asks exist", () => {
    const html = render(AgentInbox, { props: { initialThreads: mockThreads } }).body;
    expect(html).toContain('data-testid="open-asks-badge"');
    expect(html).toContain("2 open asks");
  });

  it("renders structured decide ask widget with option choices and recommendation", () => {
    const html = render(AgentInbox, { props: { initialThreads: mockThreads } }).body;
    expect(html).toContain('data-testid="structured-ask-box"');
    expect(html).toContain("Structured decision request");
    expect(html).toContain("Should we use SQLite or JSON Lines for agent coordination bus?");
    expect(html).toContain("SQLite");
    expect(html).toContain("JSON Lines");
    expect(html).toContain("Recommended");
    expect(html).toContain('data-testid="confirm-decision-btn"');
  });

  it("shows no answer form for an ask of the person's own", () => {
    for (const from of ["developer", "human-dev"]) {
      const thread = structuredClone(mockThreads[1]);
      thread.messages[0].from_agent = from;
      const html = render(AgentInbox, { props: { initialThreads: [thread] } }).body;
      expect(html).toContain("Perform verification checklist before release");
      expect(html).toContain("Withdraw ask");
      expect(html).not.toContain('data-testid="structured-ask-box"');
    }
  });

  it("shows the answer form of the newest agent's ask that still waits, and of no ended one", () => {
    const ask = (seq: number, from: string, to: string | null, body: string) => ({
      ...mockThreads[0].messages[0],
      seq,
      from_agent: from,
      to_agent: to,
      body,
    });
    const decide = (question: string) => JSON.stringify({ ask_type: "decide", question, options: ["Yes", "No"] });
    const show = (messages: AgentInboxThread["messages"], open_asks: number[]) => {
      const thread = { ...mockThreads[0], title: "t", messages, latest_msg: messages[messages.length - 1], open_asks };
      const html = render(AgentInbox, { props: { initialThreads: [thread] } }).body;
      return html.split('data-testid="structured-ask-box"')[1]?.split('data-testid="confirm-decision-btn"')[0];
    };
    const older = ask(1, "claude-a", "developer", decide("Older one?"));
    const newer = ask(2, "claude-b", "developer", decide("Newer one?"));

    // The person's own ask, or one agent's question to another, keeps the thread open.
    expect(show([ask(1, "developer", "claude-a", "how far?"), newer], [1])).toBeUndefined();
    expect(show([ask(1, "claude-a", "claude-c", "how far?"), newer], [1])).toBeUndefined();

    expect(show([older, newer], [1, 2])).toContain("Newer one?");
    expect(show([older, newer], [1])).toContain("Older one?");
    expect(show([older, ask(2, "developer", "claude-a", decide("My own?"))], [1, 2])).toContain("Older one?");
  });

  it("renders thread status pills and withdraw trigger button", () => {
    const html = render(AgentInbox, { props: { initialThreads: mockThreads } }).body;
    expect(html).toContain("open");
    expect(html).toContain("answered");
    expect(html).toContain("Withdraw ask");
    expect(html).toContain('data-testid="new-ask-btn"');
    expect(html).toContain('data-testid="decompose-task-btn"');
  });

  it("renders active lanes strip and cross-schema Graft structured ask fields", () => {
    const graftThreads: AgentInboxThread[] = [
      {
        thread_key: "graft-decide-idx",
        title: "Graft Bridge Decision",
        status: "open",
        ask_type: "decide",
        from_agent: "graft-bridge",
        to_agent: "agy-worker-1",
        updated_at_ms: Date.now(),
        latest_msg: {
          seq: 10,
          from_agent: "graft-bridge",
          to_agent: "agy-worker-1",
          kind: "ask",
          body: JSON.stringify({
            ask_type: "decide",
            title: "Select IPC transport from Graft Bridge",
            summary: "Posted from macOS Graft companion form",
            options: ["Unix Socket", "Shared JSON Ring"],
            default_option: 1,
          }),
          branch: "feat/graft-bridge",
          created_at_ms: Date.now(),
          thread_key: "graft-decide-idx",
        },
        messages: [],
      },
    ];
    const html = render(AgentInbox, {
      props: {
        initialThreads: graftThreads,
        initialLanes: [
          {
            agent_id: "agy-worker-1",
            branch: "feat/graft-bridge",
            worktree_path: null,
            sparse_cone: [],
            claimed_files: ["macos/Sources/GraftAppCore/Views/GitPulseBridgeView.swift"],
            claimed_symbols: [],
            updated_at_ms: Date.now(),
          },
        ],
      },
    }).body;
    expect(html).toContain('data-testid="active-lanes-strip"');
    expect(html).toContain("Active worktrees (1):");
    expect(html).toContain("agy-worker-1");
    expect(html).toContain("feat/graft-bridge");
    expect(html).toContain("Select IPC transport from Graft Bridge");
    expect(html).toContain("Posted from macOS Graft companion form");
    expect(html).toContain("Recommended");
  });

  it("renders Linear-style subtask rollup progress on open checklist asks", () => {
    const doOnlyThreads: AgentInboxThread[] = [mockThreads[1]];
    const html = render(AgentInbox, { props: { initialThreads: doOnlyThreads } }).body;
    expect(html).toContain('data-testid="subtask-rollup"');
    expect(html).toContain("0 of 3 subtasks done (0%)");
    expect(html).toContain("Verify schema migrations");
  });

  it("keeps structured ask widget mounted when an open thread receives a follow-up progress note", () => {
    const now = Date.now();
    const askWithFollowUpNote: AgentInboxThread[] = [
      {
        thread_key: "thread-open-with-note",
        title: "Approve Schema Cutover",
        status: "open",
        ask_type: "decide",
        from_agent: "agy-worker-1",
        to_agent: "developer",
        updated_at_ms: now,
        latest_msg: {
          seq: 2,
          from_agent: "agy-worker-1",
          to_agent: "developer",
          kind: "note",
          body: "Still waiting on approval; staging dry-run succeeded.",
          branch: "feat/cutover",
          created_at_ms: now,
          thread_key: "thread-open-with-note",
        },
        messages: [
          {
            seq: 1,
            from_agent: "agy-worker-1",
            to_agent: "developer",
            kind: "ask",
            body: JSON.stringify({
              ask_type: "decide",
              question: "Proceed with zero-downtime cutover?",
              options: ["Proceed now", "Defer to maintenance window"],
              recommendation: "Proceed now",
            }),
            branch: "feat/cutover",
            created_at_ms: now - 5000,
            thread_key: "thread-open-with-note",
          },
          {
            seq: 2,
            from_agent: "agy-worker-1",
            to_agent: "developer",
            kind: "note",
            body: "Still waiting on approval; staging dry-run succeeded.",
            branch: "feat/cutover",
            created_at_ms: now,
            thread_key: "thread-open-with-note",
          },
        ],
      },
    ];

    const html = render(AgentInbox, { props: { initialThreads: askWithFollowUpNote } }).body;
    expect(html).toContain('data-testid="structured-ask-box"');
    expect(html).toContain("Proceed with zero-downtime cutover?");
    expect(html).toContain("Proceed now");
    expect(html).toContain("Still waiting on approval; staging dry-run succeeded.");
  });

  it("renders Open Task when currentAsk.task_id and onopenTask are provided", () => {
    const taskLinked: AgentInboxThread[] = [
      {
        ...mockThreads[0],
        thread_key: "task-gp-42",
        latest_msg: {
          ...mockThreads[0].latest_msg,
          body: JSON.stringify({
            ask_type: "do",
            task_id: "gp-42",
            question: "Implement batch triage",
            steps: ["Step 1"],
          }),
        },
        messages: [
          {
            ...mockThreads[0].messages[0],
            body: JSON.stringify({
              ask_type: "do",
              task_id: "gp-42",
              question: "Implement batch triage",
              steps: ["Step 1"],
            }),
          },
        ],
      },
    ];
    const withHandler = render(AgentInbox, {
      props: { initialThreads: taskLinked, onopenTask: async () => {} },
    }).body;
    expect(withHandler).toContain("Open task");

    const withoutHandler = render(AgentInbox, {
      props: { initialThreads: taskLinked },
    }).body;
    expect(withoutHandler).not.toContain("Open task");
  });

  it("shows only live peers in the strip and counts the rest as not live", () => {
    const now = Date.now();
    const peer = (peer_id: string, liveness: string) => ({
      peer_id,
      provider: "claude",
      surface: "cli",
      worktree_path: "/repo",
      turn_state: "idle",
      auto_wake: false,
      updated_at_ms: now,
      liveness,
    });
    const html = render(AgentInbox, {
      props: {
        initialThreads: mockThreads,
        initialPeers: [
          peer("claude:live-one", "live"),
          peer("claude:live-two", "live"),
          peer("claude:gone-one", "exited"),
          peer("claude:old-one", "resumable"),
          peer("agy:idle-one", "dormant"),
        ],
      },
    }).body;
    const strip = html.slice(html.indexOf('data-testid="active-lanes-strip"'));
    const stripEnd = strip.indexOf("</div>");
    const stripHtml = strip.slice(0, stripEnd);
    expect(stripHtml).toContain("Live peers (2):");
    expect(stripHtml).toContain("claude:live-one");
    expect(stripHtml).not.toContain("claude:gone-one");
    expect(stripHtml).not.toContain("claude:old-one");
    expect(stripHtml).toContain('data-testid="peers-not-live-btn"');
    expect(stripHtml).toContain("3 not live");
  });

  it("counts the peers the backend listing left out as not live and names them in the panel", () => {
    const html = render(AgentInbox, {
      props: {
        initialThreads: mockThreads,
        initialPeers: [
          {
            peer_id: "claude:live-one",
            provider: "claude",
            surface: "cli",
            worktree_path: "/repo",
            turn_state: "idle",
            auto_wake: false,
            updated_at_ms: Date.now(),
            liveness: "live",
          },
        ],
        initialPeersHidden: { exited: 43, dormant: 2, stale_resumable: 152 },
      },
    }).body;
    expect(html).toContain("Live peers (1):");
    expect(html).toContain("197 not live");
  });

  it("says when the backend cut the thread list, and nothing when it is whole", () => {
    const at = (initialThreadTotal?: number) =>
      withoutComments(render(AgentInbox, { props: { initialThreads: mockThreads, initialThreadTotal } }).body);
    expect(at(140)).toContain("Only the newest 3 of 140 threads are loaded");
    expect(at()).not.toContain("threads-cut-note");
    expect(at(3)).not.toContain("threads-cut-note");
  });

  describe("callsign, role and job", () => {
    const labelled = (): AgentInboxThread[] => {
      const threads = structuredClone(mockThreads);
      const first = threads[0].messages[0];
      Object.assign(first, { from_callsign: "amber-otter", from_role: "reviewer", job_id: "T-7" });
      threads[0].latest_msg = first;
      return threads;
    };
    const peers = [
      {
        peer_id: "claude:6f1c2d3e",
        callsign: "brisk-heron",
        role: "implementer",
        job_id: "T-7",
        provider: "claude",
        surface: "cli",
        worktree_path: "/repo",
        turn_state: "idle",
        auto_wake: false,
        updated_at_ms: 2,
        liveness: "live",
      },
      {
        peer_id: "codex:9a8b7c6d",
        callsign: "calm-lynx",
        job_id: "T-8",
        provider: "codex",
        surface: "cli",
        worktree_path: "/repo",
        turn_state: "running",
        auto_wake: false,
        updated_at_ms: 1,
        liveness: "live",
      },
    ];
    /** The markup of one element with this test id, up to `end`. */
    const region = (html: string, testId: string, end: string) => {
      const at = html.indexOf(`data-testid="${testId}"`);
      expect(at, testId).toBeGreaterThan(-1);
      return html.slice(at, html.indexOf(end, at));
    };

    it("names a live peer by its callsign, with its id, role and job at hand", () => {
      const html = render(AgentInbox, { props: { initialThreads: labelled(), initialPeers: peers } }).body;
      const strip = region(html, "active-lanes-strip", "</div>");
      expect(strip).toContain(">brisk-heron<");
      expect(strip).toContain(">implementer<");
      expect(strip).toContain(">T-7<");
      expect(strip).toMatch(/title="claude:6f1c2d3e · /);
      expect(strip).not.toContain(">claude:6f1c2d3e<");
    });

    it("names the sender by callsign on the card, in the header and in the timeline, and prints the id beside it", () => {
      const html = render(AgentInbox, { props: { initialThreads: labelled() } }).body;
      const card = region(html, "thread-card-thread-decide-1", "</button>");
      expect(card).toContain(">amber-otter<");
      expect(card).toContain(">reviewer<");
      expect(card).toContain(">T-7<");
      expect(card).toContain("Sender agent: claude-worker-1");
      // The card is a button: a job filter inside it would be a button in a button.
      expect(card).not.toContain("<button");
      const timeline = html.slice(html.indexOf('aria-label="Message history"'));
      expect(timeline).toContain(">amber-otter<");
      expect(timeline).toMatch(/data-testid="sender-id"[^>]*>claude-worker-1</);
      // A thread whose sender claimed nothing still reads as before, with no second id.
      const plain = region(html, "thread-card-thread-do-2", "</button>");
      expect(plain).toContain(">claude-worker-2<");
      expect(plain).not.toContain("Role this agent claims");
    });

    it("never draws an agent of another host as one here that goes by the same callsign", () => {
      const threads = labelled();
      const first = threads[0].messages[0];
      const id = "remote:2f4c1d0e9a8b7c6d:claude:9";
      Object.assign(first, {
        from_agent: id,
        from_callsign: "brisk-heron",
        remote: { host_id: "2f4c1d0e9a8b7c6d", host_label: "laptop", peer_id: "claude:9", msg_id: "m1", kind: "ask", sent_at_ms: 1 },
      });
      threads[0].from_agent = id;
      const html = render(AgentInbox, { props: { initialThreads: threads, initialPeers: peers } }).body;
      const parts = [
        region(html, "thread-card-thread-decide-1", "</button>"),
        html.slice(html.indexOf('class="agent-route'), html.indexOf('aria-label="Message history"')),
        html.slice(html.indexOf('aria-label="Message history"')),
      ];
      for (const part of parts) {
        expect(part).toContain(">brisk-heron@laptop<");
        expect(part).not.toContain(">brisk-heron<");
        expect(part).toContain("Other host, untrusted");
      }
      // The second thread's sender is an agent here, and is not marked.
      expect(region(html, "thread-card-thread-do-2", "</button>")).not.toContain("other-host-chip");
    });

    it("marks a role as claimed, so `maintainer` does not read as authority", () => {
      const threads = labelled();
      threads[0].messages[0].from_role = "maintainer";
      const html = render(AgentInbox, { props: { initialThreads: threads } }).body;
      expect(html).toContain('title="Role this agent claims: maintainer"');
    });

    it("never draws an agent that calls itself `developer` as the person", () => {
      const threads = labelled();
      threads[0].messages[0].from_callsign = "developer";
      const html = render(AgentInbox, { props: { initialThreads: threads } }).body;
      const timeline = html.slice(html.indexOf('aria-label="Message history"'), html.indexOf("reply-composer"));
      expect(timeline).not.toMatch(/timeline-message[^"]* developer/);
      expect(timeline).not.toContain(">Developer<");
      expect(timeline).toMatch(/data-testid="sender-id"[^>]*>claude-worker-1</);
    });

    it("offers the job filter only when something carries a job", () => {
      expect(render(AgentInbox, { props: { initialThreads: mockThreads } }).body).not.toContain('data-testid="job-filter"');
      const html = render(AgentInbox, { props: { initialThreads: labelled(), initialPeers: peers } }).body;
      const select = region(html, "job-filter", "</select>");
      expect(html).toMatch(/<select[^>]*aria-label="Filter by job"/);
      expect(withoutComments(select).match(/<option[^>]*>[^<]*/g)?.map((o) => o.replace(/^[^>]*>/, ""))).toEqual(["All jobs", "T-7", "T-8"]);
    });

    it("shows the filtered job on a thread that spans jobs, not its newest one", () => {
      const threads = labelled();
      const newer = { ...threads[0].messages[0], seq: 9, kind: "note", body: "next", job_id: "T-8" };
      threads[0].messages.push(newer);
      threads[0].latest_msg = newer;
      const card = (initialJobFilter?: string) =>
        region(render(AgentInbox, { props: { initialThreads: threads, initialJobFilter } }).body, "thread-card-thread-decide-1", "</button>");
      expect(card()).toContain('title="Job: T-8"');
      expect(card("T-7")).toContain('title="Job: T-7"');
      expect(card("T-7")).not.toContain("T-8");
    });

    it("filters threads and peers by the chosen job, and says so when nothing matches", () => {
      const html = render(AgentInbox, { props: { initialThreads: labelled(), initialPeers: peers, initialJobFilter: "T-7" } }).body;
      expect(html).toContain('data-testid="thread-card-thread-decide-1"');
      expect(html).not.toContain('data-testid="thread-card-thread-do-2"');
      const strip = region(html, "active-lanes-strip", "</div>");
      expect(strip).toContain("Live peers on T-7 (1):");
      expect(strip).not.toContain("calm-lynx");

      const none = render(AgentInbox, { props: { initialThreads: labelled(), initialPeers: peers, initialJobFilter: "T-99" } }).body;
      expect(none).toContain("No threads on job T-99");
      // The filter that hides everything is still there to be cleared.
      expect(region(none, "job-filter", "</select>")).toContain("T-99");
    });
  });

  it("selects threads with checkboxes, not switches", () => {
    const html = render(AgentInbox, {
      props: { initialThreads: mockThreads, initialSelectedKeys: ["thread-decide-1"] },
    }).body;
    const row = html.slice(html.indexOf('data-testid="thread-select-thread-decide-1"'));
    const rowControl = row.slice(0, row.indexOf("</span>"));
    expect(rowControl).toContain('type="checkbox"');
    expect(rowControl).not.toContain('role="switch"');
    expect(html).toContain('data-testid="thread-select-all"');
    // One of the visible threads is selected: the select-all box is mixed.
    const all = html.slice(html.indexOf('data-testid="thread-select-all"') - 200);
    expect(all.slice(0, 400)).toMatch(/indeterminate/);
  });

  it("renders Vespin-inspired thread selection checkboxes, select-visible action, and Kick Off Agent bar", () => {
    const html = render(AgentInbox, {
      props: {
        initialThreads: mockThreads,
        initialSelectedKeys: ["thread-decide-1", "thread-do-2"],
      },
    }).body;
    expect(html).toContain('data-testid="thread-select-thread-decide-1"');
    expect(html).toContain('data-testid="inbox-batch-toolbar"');
    expect(html).toContain('data-testid="thread-select-all"');
    expect(html).toContain('data-testid="batch-clear-btn"');
    expect(html).toContain('data-testid="batch-withdraw-btn"');
    expect(html).toContain('data-testid="batch-resolve-btn"');
    expect(html).toContain('data-testid="kickoff-agent-bar"');
    expect(html).toContain('data-testid="kickoff-agent-btn"');
    expect(html).toContain("Kick off agent");
    expect(html).toContain("Claude");
    expect(html).toContain("Antigravity");
    expect(html).toContain("Codex");
  });

  it("renders Phone · Graft Mobile badge and 1-click Run session / Apply subtasks buttons for mobile threads", () => {
    const mobileKickoffThread: AgentInboxThread = {
      thread_key: "kickoff-claude-1",
      title: "Run Claude Managed Session",
      status: "open",
      ask_type: "do",
      from_agent: "graft-mobile",
      to_agent: "claude",
      updated_at_ms: Date.now(),
      latest_msg: {
        seq: 10,
        from_agent: "graft-mobile",
        to_agent: "claude",
        kind: "ask",
        body: JSON.stringify({
          ask_type: "do",
          kind: "kickoff",
          provider: "claude",
          mode: "managed",
          title: "Run Claude Managed Session",
          prompt: "Audit mobile bridge state",
          question:
            "[KICKOFF provider=claude mode=managed session=mobile-claude-1] Run Claude Managed Session\nAudit mobile bridge state",
        }),
        branch: "feat/mobile",
        created_at_ms: Date.now(),
        thread_key: "kickoff-claude-1",
      },
      messages: [
        {
          seq: 10,
          from_agent: "graft-mobile",
          to_agent: "claude",
          kind: "ask",
          body: JSON.stringify({
            ask_type: "do",
            kind: "kickoff",
            provider: "claude",
            mode: "managed",
            title: "Run Claude Managed Session",
            prompt: "Audit mobile bridge state",
            question:
              "[KICKOFF provider=claude mode=managed session=mobile-claude-1] Run Claude Managed Session\nAudit mobile bridge state",
          }),
          branch: "feat/mobile",
          created_at_ms: Date.now(),
          thread_key: "kickoff-claude-1",
        },
      ],
    };

    const kickoffHtml = render(AgentInbox, {
      props: { initialThreads: [mobileKickoffThread] },
    }).body;
    expect(kickoffHtml).toContain("Phone · Graft Mobile");
    expect(kickoffHtml).toContain('data-testid="mobile-origin-badge"');
    expect(kickoffHtml).toContain('data-testid="mobile-launch-session-btn"');
    expect(kickoffHtml).toContain("Run session");

    const mobileBreakdownThread: AgentInboxThread = {
      ...mobileKickoffThread,
      thread_key: "decompose-mobile-1",
      title: "Decompose Mobile UI",
      latest_msg: {
        ...mobileKickoffThread.latest_msg,
        thread_key: "decompose-mobile-1",
        body: JSON.stringify({
          ask_type: "do",
          kind: "decompose",
          title: "Decompose Mobile UI",
          question: "[TASK BREAKDOWN] Decompose Mobile UI\n1. Wire protocol\n2. Android view",
          steps: ["Wire protocol", "Android view"],
        }),
      },
      messages: [
        {
          ...mobileKickoffThread.messages[0],
          thread_key: "decompose-mobile-1",
          body: JSON.stringify({
            ask_type: "do",
            kind: "decompose",
            title: "Decompose Mobile UI",
            question: "[TASK BREAKDOWN] Decompose Mobile UI\n1. Wire protocol\n2. Android view",
            steps: ["Wire protocol", "Android view"],
          }),
        },
      ],
    };

    const breakdownHtml = render(AgentInbox, {
      props: { initialThreads: [mobileBreakdownThread] },
    }).body;
    expect(breakdownHtml).toContain("Phone · Graft Mobile");
    expect(breakdownHtml).toContain('data-testid="mobile-apply-subtasks-btn"');
    expect(breakdownHtml).toContain("Apply subtasks");

    const agentThreadWithMobileReply: AgentInboxThread = {
      ...mockThreads[0],
      status: "answered",
      latest_msg: {
        seq: 11,
        from_agent: "graft-mobile",
        to_agent: "claude-worker-1",
        kind: "reply",
        body: "Selected option: Option A",
        branch: "feat/auth",
        created_at_ms: Date.now(),
        thread_key: mockThreads[0].thread_key,
      },
      messages: [
        ...mockThreads[0].messages,
        {
          seq: 11,
          from_agent: "graft-mobile",
          to_agent: "claude-worker-1",
          kind: "reply",
          body: "Selected option: Option A",
          branch: "feat/auth",
          created_at_ms: Date.now(),
          thread_key: mockThreads[0].thread_key,
        },
      ],
    };
    const replyHtml = render(AgentInbox, {
      props: { initialThreads: [agentThreadWithMobileReply] },
    }).body;
    expect(replyHtml).toContain('data-testid="timeline-mobile-origin-badge"');
    expect(replyHtml).toContain("Selected option: Option A");
  });
});

