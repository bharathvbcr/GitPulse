// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviMcpDrawer from "./MaviMcpDrawer.svelte";
import { applyLine, emptyThread } from "../../mavi/reduce";
import type { ThreadRecord } from "../../mavi/threads";
import type { MaviMcpContext } from "../../mavi/types";

const drawerSource = readFileSync(new URL("./MaviMcpDrawer.svelte", import.meta.url), "utf8");

function makeRecord(remote = false): ThreadRecord {
  return {
    key: "t1",
    sessionId: "mavi-1",
    title: "Inspect MCP",
    target: remote ? { kind: "ssh", host: "devbox", dir: "/srv/app" } : { kind: "local", root: "/repo/app" },
    mode: "ask",
    model: null,
    conversationId: "conv-1",
    createdAt: 1,
    lastActivityAt: 1,
    seenAt: 1,
    movedToTerminalAt: null,
  };
}

describe("MaviMcpDrawer", () => {
  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(drawerSource, { generate: "client", filename: "MaviMcpDrawer.svelte" });
    expect(warnings).toEqual([]);
  });

  const thread = emptyThread();
  applyLine(
    thread,
    JSON.stringify({
      type: "system",
      subtype: "init",
      plugins: [{ name: "playwright" }],
      mcp_servers: [
        { name: "github", status: "connected", source: "user" },
        { name: "linear", status: "needs-auth", source: "plugin" },
        { name: "local-db", status: "failed", source: "workspace", error: "auth failed with [REDACTED]" },
        { name: "paused", status: "disabled" },
      ],
    }),
  );
  const show = (context: MaviMcpContext) =>
    render(MaviMcpDrawer, {
      props: {
        thread,
        record: makeRecord(false),
        sessionId: "mavi-1",
        running: true,
        initialContext: context,
        onClose: vi.fn(),
        onOpenShell: vi.fn(),
        onRestart: vi.fn(),
      },
    }).body;
  const button = (html: string, id: string) => html.match(new RegExp(`<button[^>]*data-testid="${id}"[^>]*>`))?.[0] ?? "";

  // The panel no longer says that a server is authorized: Manvi's list goes by
  // a declaration's fingerprint, which a name alone cannot stand in for.
  it("shows what the agent reported, and what the repository declares without judging it", () => {
    const html = show({
      actionsAllowed: true,
      workspaceServers: [{ name: "local-db", configFile: ".mcp.json", transport: "stdio" }],
    });
    for (const name of ["github", "linear", "local-db", "paused"]) {
      expect(html).toContain(`data-testid="mavi-mcp-server-${name}"`);
    }
    expect(html).toContain('data-testid="mavi-mcp-error-local-db"');
    expect(html).toContain("auth failed with [REDACTED]");
    expect(html).toContain('data-testid="mavi-mcp-auth-linear"');
    expect(html).toContain('data-testid="mavi-mcp-declared-local-db"');
    expect(html).not.toMatch(/authorized|trusted/i);
  });

  it("offers reconnecting and reloading only once they are turned on", () => {
    const off = show({ actionsAllowed: false, workspaceServers: [] });
    expect(off).toContain('data-testid="mavi-mcp-actions-off"');
    expect(button(off, "mavi-mcp-reload-plugins")).toContain("disabled");
    expect(button(off, "mavi-mcp-reconnect-local-db")).toContain("disabled");

    const on = show({ actionsAllowed: true, workspaceServers: [] });
    expect(on).not.toContain('data-testid="mavi-mcp-actions-off"');
    expect(button(on, "mavi-mcp-reload-plugins")).not.toContain("disabled");
    expect(button(on, "mavi-mcp-reconnect-local-db")).not.toContain("disabled");
    // One that was turned off stays off.
    expect(button(on, "mavi-mcp-reconnect-paused")).toContain("disabled");
  });

  it("skips local workspace trust scan and shows remote notice on SSH threads", () => {
    const thread = emptyThread();
    applyLine(
      thread,
      JSON.stringify({
        type: "system",
        subtype: "init",
        mcp_servers: [{ name: "remote-mcp", status: "connected" }],
      }),
    );

    const html = render(MaviMcpDrawer, {
      props: {
        thread,
        record: makeRecord(true),
        sessionId: "mavi-1",
        running: true,
        onClose: vi.fn(),
      },
    }).body;

    expect(html).toContain('data-testid="mavi-mcp-remote-notice"');
    expect(html).toContain("Remote SSH thread");
    expect(html).toContain('data-testid="mavi-mcp-server-remote-mcp"');
    expect(html).not.toContain("Declared by this repository");
  });

  it("renders imported MCP servers with opt-in controls gated by actionsAllowed", () => {
    const importedServers = [
      { name: "orca-mcp", source: "orca", command: "npx", args: ["-y", "orca-mcp"], enabled: false },
      { name: "cursor-db", source: "cursor", command: "node", args: ["db.js"], enabled: true },
    ];

    const off = show({ actionsAllowed: false, workspaceServers: [], importedServers });
    expect(off).toContain('data-testid="mavi-mcp-imported-section"');
    expect(off).toContain('data-testid="mavi-mcp-imported-orca-mcp"');
    expect(off).toContain('data-testid="mavi-mcp-imported-cursor-db"');
    expect(button(off, "mavi-mcp-toggle-imported-orca-mcp")).toContain("disabled");
    expect(button(off, "mavi-mcp-toggle-imported-cursor-db")).toContain("disabled");
    expect(off).not.toMatch(/authorized|trusted/i);

    const on = show({ actionsAllowed: true, workspaceServers: [], importedServers });
    expect(button(on, "mavi-mcp-toggle-imported-orca-mcp")).not.toContain("disabled");
    expect(button(on, "mavi-mcp-toggle-imported-cursor-db")).not.toContain("disabled");
    expect(on).toContain("Disabled");
    expect(on).toContain("Enabled");
  });
});
