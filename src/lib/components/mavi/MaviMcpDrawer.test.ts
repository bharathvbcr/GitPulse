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

  it("renders connected, failed, and needs-auth servers with strict-mcp-config and read-only mcp-trust.json status", () => {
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
        ],
      }),
    );

    const context: MaviMcpContext = {
      strictMcpConfig: true,
      trustFilePresent: true,
      workspaceServers: [
        { name: "local-db", configFile: ".mcp.json", transport: "stdio", authorized: true },
        { name: "untrusted-tool", configFile: ".mcp.json", transport: "stdio", authorized: false },
      ],
    };

    const html = render(MaviMcpDrawer, {
      props: {
        thread,
        record: makeRecord(false),
        sessionId: "mavi-1",
        running: true,
        initialContext: context,
        onClose: vi.fn(),
        onOpenAuthTerminal: vi.fn(),
        onRestartResume: vi.fn(),
      },
    }).body;

    expect(html).toContain('data-testid="mavi-mcp-drawer"');
    expect(html).toContain('data-testid="mavi-mcp-strict-notice"');
    expect(html).toContain("--strict-mcp-config");
    expect(html).toContain('data-testid="mavi-mcp-server-github"');
    expect(html).toContain('data-testid="mavi-mcp-server-linear"');
    expect(html).toContain('data-testid="mavi-mcp-server-local-db"');
    expect(html).toContain('data-testid="mavi-mcp-error-local-db"');
    expect(html).toContain("auth failed with [REDACTED]");
    expect(html).toContain('data-testid="mavi-mcp-auth-linear"');
    expect(html).toContain("Open auth in terminal");
    expect(html).toContain('data-testid="mavi-mcp-reconnect-local-db"');
    expect(html).toContain('data-testid="mavi-mcp-reload-plugins"');
    expect(html).toContain('data-testid="mavi-mcp-trust-local-db"');
    expect(html).toContain("Authorized");
    expect(html).toContain('data-testid="mavi-mcp-trust-untrusted-tool"');
    expect(html).toContain("Not authorized in mcp-trust.json");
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
    expect(html).not.toContain("Workspace .mcp.json trust");
  });
});
