// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** `#12` in a conversation is the pull request of the thread's repository, whichever one is open. */
import { readFileSync } from "node:fs";
import { beforeAll, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { notePullRequests } from "../../github/pullRequestReads";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadState } from "../../mavi/types";
import AgentInbox from "../AgentInbox.svelte";
import MaviTimeline from "./MaviTimeline.svelte";

const url = "https://github.com/acme/app/pull/12";

beforeAll(() => {
  notePullRequests("/repo/app", {
    available: true, owner: "acme", repo: "app", workflow_runs: [], releases: [], cli_present: true, host: "github.com",
    html_url: "", issues: [], issues_truncated: false,
    pull_requests: [{
      number: 12, title: "Search", state: "OPEN", head_ref: "feat", base_ref: "main", url, is_draft: false,
      ci_status: "success", created_at: "", updated_at: "", review_decision: "", first_review_at: "",
    }],
  });
});

function timeline(root: string | null, items: unknown[], messageStyle: "bubbles" | "editorial" = "bubbles") {
  const thread = { ...emptyThread(), items } as ThreadState;
  return render(MaviTimeline, {
    props: { thread, root, working: false, messageStyle, onAnswer: vi.fn(), onShowTurn: vi.fn(), onOpenFile: vi.fn() },
  }).body;
}

const user = { kind: "user", id: "u", turn: 1, text: "Look at #12 & <b>#99</b>", at: 1 };

describe("pull requests named in a Manvi thread", () => {
  it("links them in both message styles, and keeps the rest as text", () => {
    for (const style of ["bubbles", "editorial"] as const) {
      const html = timeline("/repo/app", [user], style);
      expect(html.match(/data-tip-pr="12"/g)).toHaveLength(1);
      expect(html).toContain('data-tip-pr-repo="/repo/app"');
      expect(html).toContain(`href="${url}"`);
      expect(html).toContain("&lt;b>#99&lt;/b>");
    }
  });

  it("links none for a thread on another machine or in a repository nobody has read", () => {
    expect(timeline(null, [user])).not.toContain("data-tip-pr");
    expect(timeline("/repo/other", [user])).not.toContain("data-tip-pr");
  });

  it("links a notice, and leaves text that is still arriving alone", () => {
    expect(timeline("/repo/app", [{ kind: "notice", id: "n", tone: "info", text: "Merged #12", at: 1 }])).toContain('data-tip-pr="12"');
    const streaming = { kind: "assistant", id: "a", turn: 1, text: "On #12", final: false, streaming: true, at: 1 };
    const html = timeline("/repo/app", [streaming]);
    expect(html).toContain("On #12");
    expect(html).not.toContain("data-tip-pr");
  });

  it("gives rendered messages and the summary the thread's own checkout", () => {
    const read = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");
    expect(read("./MaviTimeline.svelte")).toContain("<MarkdownBody source={row.item.text} repoPath={root}");
    expect(read("./MaviTimeline.svelte")).toMatch(/<MaviSessionSummary\s+summary=\{workSummary\}\s+\{root\}/);
    expect(read("./MaviSessionSummary.svelte")).toContain("<MarkdownBody source={summary.text} repoPath={root}");
  });
});

describe("pull requests named in an ask", () => {
  const message = {
    id: "m1", thread_key: "t", from_agent: "claude", to_agent: null, kind: "ask", created_at_ms: 1,
    body: JSON.stringify({ ask_type: "answer", question: "Ship #12?", summary: "Checks on #12 passed" }),
  };
  const thread = {
    thread_key: "t", title: "Ship", status: "open", ask_type: "answer", latest_msg: message, messages: [message],
    from_agent: "claude", to_agent: null, updated_at_ms: 1,
  };
  const inbox = (repoPath: string) =>
    render(AgentInbox, { props: { repoPath, initialThreads: [thread], focusThreadKey: "t" } as never }).body;

  it("links them to the inbox's repository, outside every other control", () => {
    const html = inbox("/repo/app");
    // The question, its summary, and the question again in the history.
    expect(html.match(/data-tip-pr="12"/g)).toHaveLength(3);
    for (const button of html.match(/<button[\s\S]*?<\/button>/g) ?? []) expect(button).not.toContain("data-tip-pr");
    expect(inbox("/repo/other")).not.toContain("data-tip-pr");
  });
});
