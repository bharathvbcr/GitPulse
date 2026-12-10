import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import AttentionInbox from "./AttentionInbox.svelte";
import { githubSyncStore } from "../stores/githubSyncStore";

const source = readFileSync(new URL("./AttentionInbox.svelte", import.meta.url), "utf8");

describe("AttentionInbox", () => {
  it("compiles", () => {
    const { warnings } = compile(source, { generate: "client", filename: "AttentionInbox.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("keeps open rows to title, relative time, and one primary action", () => {
    expect(source).not.toContain("Activity inbox");
    expect(source).not.toContain("Agent requests, run outcomes");
    expect(source).not.toContain("Task {item.task_id}");
    expect(source).toContain("formatRelativeTime");
    expect(source).toContain(">Open<");
    expect(source).not.toContain("Mark read");
    expect(source).not.toContain("Snooze 1h");
  });

  it("lets every row be dismissed, and a dismissed row restored", () => {
    expect(source).toContain('aria-label="Dismiss notification"');
    expect(source).toContain('setDismissed(item, "dismiss")');
    expect(source).toContain('setDismissed(item, "restore")');
    // Both row shapes carry the control: a notice this build cannot read is still one the reader can clear.
    expect(source.match(/\{@render dismissControl\(item\)\}/g)).toHaveLength(2);
    expect(source).toContain("withAttentionUpdate(result, updated, filter)");
    expect(source).toContain("onchange?.()");
  });

  it("stacks loaded notices instead of listing every row", () => {
    const style = source.slice(source.indexOf("<style>"));
    expect(source).toContain("notificationPile");
    expect(source).toContain("items.slice(0, pile.shown)");
    expect(source).toContain('data-testid="notification-pile"');
    expect(source).toContain('aria-expanded={expanded}');
    expect(source).toContain('aria-hidden="true"');
    expect(style).toContain(".peek{position:absolute");
    expect(style).not.toContain("border-top");
    expect(style).not.toMatch(/background(?:-color)?:\s*rgb\(var\(--c-(?:bg|surface|surface-hover)\)\)/);
  });

  it("renders the Inbox header alongside the current Waylode badge Logo inside aria-hidden", () => {
    const { body } = render(AttentionInbox, {
      props: { scope: { kind: "global" }, onopen: async () => {} },
    });
    expect(body).toContain("<strong>Inbox</strong>");
    expect(body).toContain("M23.8 9.0A10.5 10.5 0 1 0 26.5 16.0H21.0L16.2 11.6L11.4 18.8");
    expect(body).toMatch(/id="wl-[a-z0-9]+-badge"/);
    expect(body).toMatch(/<span[^>]*aria-hidden="true"[^>]*>[\s\S]*?<svg[^>]*aria-label="Waylode"/);
  });

  it("surfaces unread inbound GitHub sync proposals and delivery conflicts", () => {
    githubSyncStore.reset();
    githubSyncStore.seedForPreview(
      [
        {
          id: "sync-142",
          revision: 2,
          task_id: "task-142",
          repo_slug: "acme/waylode",
          issue_number: 142,
          issue_url: "https://github.com/acme/waylode/issues/142",
          outbound_opt_in: false,
          last_seen: { title: "OAuth", body: "", state: "open", labels: [] },
          pending_proposal: {
            observed_at: 1700000100,
            remote: { title: "OAuth", body: "", state: "closed", labels: [] },
            remote_digest: "d1",
            changed_fields: ["state"],
            locked_skipped: [],
            applicable_fields: ["state"],
            conflicting_fields: [],
            conflicts: {},
          },
          last_dismissed_digest: null,
          created_at: 1700000000,
          updated_at: 1700000100,
        },
      ],
      [
        {
          id: "ob-129",
          revision: 2,
          sync_id: "sync-129",
          task_id: "task-129",
          op: "update_issue",
          repo_slug: "acme/waylode",
          issue_number: 129,
          state: "conflict",
          confirmed: true,
          outbound_opt_in: true,
          idempotency_key: "idem-129",
          payload_digest: "d2",
          payload: {
            op: "update_issue",
            task_id: "task-129",
            repo_slug: "acme/waylode",
            issue_number: 129,
            fields: ["title"],
            title: "CLI export",
            body: "",
            state: "open",
            labels: [],
          },
          attempts: 1,
          max_attempts: 5,
          next_attempt_at: 1700000000,
          last_preflight_at: null,
          delivered_at: null,
          last_error: null,
          conflict: {
            detected_at: 1700000100,
            fields: ["title"],
            details: {},
            remote: { title: "Remote", body: "", state: "open", labels: [] },
          },
          created_at: 1700000000,
          updated_at: 1700000100,
        },
      ],
      "acme/waylode",
    );

    const { body } = render(AttentionInbox, {
      props: { scope: { kind: "global" }, onopen: async () => {} },
    });
    expect(body).toContain('data-testid="inbox-sync-alerts"');
    expect(body).toContain("GitHub #142 has remote updates");
    expect(body).toContain("GitHub sync conflict on #129");
    githubSyncStore.reset();
  });
});
