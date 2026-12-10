import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";

const invokeCalls = vi.hoisted(() => [] as [string, unknown][]);

vi.mock("../../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args?: unknown) => {
    invokeCalls.push([command, args]);
    if (command === "cmd_mavi_list_session_rules") {
      return [
        {
          id: "rule-1",
          tool: "WebFetch",
          scope: "domain_host",
          pattern: "docs.rs",
          label: "WebFetch on docs.rs",
          createdAtMs: 1000,
          hitCount: 2,
        },
      ];
    }
    if (command === "cmd_mavi_revoke_session_rule") {
      return true;
    }
    return null;
  }),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

import { maviStore } from "../../mavi/store.svelte";
import MaviSessionRulesPopover from "./MaviSessionRulesPopover.svelte";

describe("MaviSessionRulesPopover and MaviPane integration", () => {
  beforeEach(() => {
    invokeCalls.length = 0;
    maviStore.sessionRules = {};
  });

  it("renders the active session rules button and count badge in the pane header", () => {
    maviStore.sessionRules["thread-1"] = [
      {
        id: "rule-1",
        tool: "WebFetch",
        scope: "domain_host",
        pattern: "docs.rs",
        label: "WebFetch on docs.rs",
        createdAtMs: 1000,
        hitCount: 3,
      },
    ];
    const { body } = render(MaviSessionRulesPopover, {
      props: {
        threadKey: "thread-1",
        rulesCount: 1,
        disabled: false,
      },
    });
    expect(body).toContain('data-testid="mavi-session-rules-btn"');
    expect(body).toContain('data-testid="mavi-session-rules-count"');
    expect(body).toContain("Session rules (1 active)");
  });

  it("lists and revokes active session rules through maviStore IPC methods", async () => {
    maviStore.records = [
      {
        key: "thread-1",
        title: "Test",
        target: { kind: "local", root: "/repo" },
        mode: "ask",
        model: null,
        conversationId: null,
        sessionId: "sess-1",
        createdAt: 1,
        lastActivityAt: 1,
        seenAt: 1,
        movedToTerminalAt: null,
      },
    ];
    const rules = await maviStore.listSessionRules("thread-1");
    expect(rules).toHaveLength(1);
    expect(rules[0]?.pattern).toBe("docs.rs");
    expect(maviStore.sessionRules["thread-1"]).toHaveLength(1);

    const revoked = await maviStore.revokeSessionRule("thread-1", "rule-1");
    expect(revoked).toBe(true);
    expect(maviStore.sessionRules["thread-1"]).toEqual([]);
    expect(invokeCalls).toEqual([
      ["cmd_mavi_list_session_rules", { id: "sess-1" }],
      ["cmd_mavi_revoke_session_rule", { id: "sess-1", ruleId: "rule-1" }],
    ]);
  });

  it("mounts MaviSessionRulesPopover in MaviPane.svelte and forwards rememberScope", () => {
    const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
    expect(paneSource).toContain("import MaviSessionRulesPopover from \"./MaviSessionRulesPopover.svelte\";");
    expect(paneSource).toContain("<MaviSessionRulesPopover");
    expect(paneSource).toContain("maviStore.answer(record.key, requestId, decision, message, rememberScope)");

    const popoverSource = readFileSync(new URL("./MaviSessionRulesPopover.svelte", import.meta.url), "utf8");
    expect(popoverSource).toContain("maviStore.listSessionRules(threadKey)");
    expect(popoverSource).toContain("maviStore.revokeSessionRule(threadKey, ruleId)");
    expect(popoverSource).toContain("Revoke");
  });
});
