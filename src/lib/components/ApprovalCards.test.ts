import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import ApprovalCards from "./ApprovalCards.svelte";
import { vendorDisplayName, type ApprovalTicketSummary } from "../desktop/agentGuards";

const source = readFileSync(new URL("./ApprovalCards.svelte", import.meta.url), "utf8");

const SAMPLE_TICKETS: ApprovalTicketSummary[] = [
  {
    ticket_id: "tkt-claude-1",
    host_id: "host-local",
    session_id: "sess-claude-001",
    vendor: "claude",
    dedup_key: "sess-claude-001:aaa",
    tool_name: "Bash",
    tool_summary: "git push --force-with-lease origin feat/guards",
    cwd: "/work/waylode/wt-claude",
    input_sha256: "aaa",
    canonical_input: "{}",
    waiter_count: 1,
    issued_at: 1700000000,
    expires_at: 1700001740,
  },
  {
    ticket_id: "tkt-codex-2",
    host_id: "host-local",
    session_id: "sess-codex-002",
    vendor: "codex",
    dedup_key: "sess-codex-002:bbb",
    tool_name: "shell_command",
    tool_summary: "terraform apply -auto-approve",
    cwd: "/work/waylode/wt-codex",
    input_sha256: "bbb",
    canonical_input: "{}",
    waiter_count: 1,
    issued_at: 1700000005,
    expires_at: 1700001745,
  },
  {
    ticket_id: "tkt-cursor-3",
    host_id: "host-local",
    session_id: "sess-cursor-003",
    vendor: "cursor",
    dedup_key: "sess-cursor-003:ccc",
    tool_name: "StrReplace",
    tool_summary: "/work/waylode/wt-cursor/src/auth.ts",
    cwd: "/work/waylode/wt-cursor",
    input_sha256: "ccc",
    canonical_input: "{}",
    waiter_count: 1,
    issued_at: 1700000010,
    expires_at: 1700001750,
  },
  {
    ticket_id: "tkt-agy-4",
    host_id: "host-local",
    session_id: "sess-agy-004",
    vendor: "antigravity",
    dedup_key: "sess-agy-004:ddd",
    tool_name: "run_command",
    tool_summary: "docker compose up -d",
    cwd: "/work/waylode/wt-agy",
    input_sha256: "ddd",
    canonical_input: "{}",
    waiter_count: 1,
    issued_at: 1700000015,
    expires_at: 1700001755,
  },
];

describe("ApprovalCards", () => {
  it("compiles cleanly without Svelte warnings", () => {
    const { warnings } = compile(source, {
      generate: "client",
      filename: "ApprovalCards.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("renders unified Allow once and Deny cards for Claude Code, Codex, Cursor, and Antigravity", () => {
    const { body } = render(ApprovalCards, {
      props: { active: true, initialTickets: SAMPLE_TICKETS },
    });

    expect(body).toContain("Pending approvals");
    expect(body).toContain('data-testid="approval-cards-count"');
    expect(body).toContain("Claude Code");
    expect(body).toContain("Codex");
    expect(body).toContain("Cursor");
    expect(body).toContain("Antigravity");

    for (const ticket of SAMPLE_TICKETS) {
      expect(body).toContain(`data-testid="approval-card-${ticket.ticket_id}"`);
      expect(body).toContain(`data-testid="approval-allow-${ticket.ticket_id}"`);
      expect(body).toContain(`data-testid="approval-deny-${ticket.ticket_id}"`);
      expect(body).toContain(ticket.tool_name);
      expect(body).toContain(ticket.tool_summary);
      expect(body).toContain(ticket.cwd);
    }

    expect(body).toContain("Allow once");
    expect(body).toContain("Deny");
  });

  it("renders nothing when there are no pending tickets", () => {
    const { body } = render(ApprovalCards, {
      props: { active: true, initialTickets: [] },
    });
    expect(body).not.toContain('data-testid="approval-cards"');
  });

  it("maps vendor identifiers to human-readable display names", () => {
    expect(vendorDisplayName("claude")).toBe("Claude Code");
    expect(vendorDisplayName("codex")).toBe("Codex");
    expect(vendorDisplayName("cursor")).toBe("Cursor");
    expect(vendorDisplayName("antigravity")).toBe("Antigravity");
    expect(vendorDisplayName("agy")).toBe("Antigravity");
    expect(vendorDisplayName("grok")).toBe("Grok");
  });
});
