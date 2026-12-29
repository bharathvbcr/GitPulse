// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { readable } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviMcpStatus from "./MaviMcpStatus.svelte";
import MaviMessageSearch from "./MaviMessageSearch.svelte";
import MaviRail from "./MaviRail.svelte";
import MaviView from "./MaviView.svelte";
import { maviPrefs } from "../../mavi/prefs.svelte";
import { emptyThread } from "../../mavi/reduce";
import { maviStore } from "../../mavi/store.svelte";

vi.mock("../../stores/repoStore", async (original) => ({
  ...(await original<typeof import("../../stores/repoStore")>()),
  currentRepoPath: readable("/repo"),
}));

const read = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");
const offer = (query: string) => render(MaviMessageSearch, { props: { query, onOpenHit: () => {} } }).body;

describe("searching messages from the thread filter", () => {
  it.each(["MaviMessageSearch", "MaviRail", "MaviMcpStatus"])("%s compiles without warnings", (name) => {
    expect(compile(read(`./${name}.svelte`), { generate: "client", filename: `${name}.svelte` }).warnings).toEqual([]);
  });

  it("is offered from two characters on, and runs only when chosen", () => {
    expect(offer("a ")).not.toContain("Search messages");
    const body = offer(" <b> ");
    expect(body).toContain("Search messages for “&lt;b>”");
    expect(body).not.toContain("No messages match");
    // The search has no effect or timer of its own to start it.
    const source = read("./MaviMessageSearch.svelte");
    expect(source).not.toMatch(/\$effect|setTimeout|\{@html/);
  });

  it("keeps one search field: it asks for saved sessions only with their index on, and opening one starts no agent", () => {
    const rail = (on: boolean) => {
      maviStore.conversationIndex = on;
      try {
        return render(MaviRail, { props: { onNew: () => {}, onOpen: () => {}, onOpenHit: () => {} } }).body;
      } finally {
        maviStore.conversationIndex = false;
      }
    };
    // Without the index the field still waits for six threads.
    expect(rail(false)).not.toMatch(/aria-label="Filter threads"|mavi-discovered-sessions/);
    const on = rail(true);
    expect(on.match(/<input/g)).toHaveLength(1);
    expect(on).toContain('data-testid="mavi-discovered-sessions"');
    // The list is closed, so nothing was read for it.
    expect(on).toContain('aria-expanded="false"');
    const search = read("./MaviMessageSearch.svelte");
    expect(search).toContain("if (maviStore.conversationIndex && repoPath) void runSaved(asked, repoPath);");
    for (const source of [search, read("./MaviRail.svelte")]) {
      expect(source).toContain("maviStore.threadForSaved(");
      expect(source).not.toMatch(/\.(adopt|resume|startThread)\(/);
    }
  });

  it("opens a hit's thread with its find field on the words, once", () => {
    const view = read("./MaviView.svelte");
    expect(view).toContain("onOpenHit={openHit}");
    // After the thread is open: opening one closes what the pane showed.
    expect(view).toMatch(/await open\(key\);\s*if \(maviStore\.openKey === key\) maviStore\.pendingFind = \{ key, query \};/);
    expect(read("./MaviPane.svelte")).toMatch(/maviStore\.pendingFind = null;\s*timeline\.openFind\(find\.query\);/);
    expect(read("./MaviTimeline.svelte")).toMatch(/export function openFind\(words\?: string\)[\s\S]{0,120}findQuery = words;/);
  });
});

describe("the MCP server status", () => {
  const servers = [
    { name: "devmap", status: "connected" },
    { name: "notes", status: "failed" },
  ];
  afterEach(() => {
    maviPrefs.showMcpStatus = false;
    maviStore.records = [];
    maviStore.timelines = {};
    maviStore.panes = [{ id: "p1", key: null }];
  });

  it("counts the connected servers, and is not there when none was reported", () => {
    expect(render(MaviMcpStatus, { props: { servers } }).body.split(/<!--[^>]*-->/).join("")).toContain("MCP 1/2");
    expect(render(MaviMcpStatus, { props: { servers: [] } }).body).not.toContain("MCP");
  });

  it("is in the pane header only when the person turned it on", () => {
    maviStore.records = [
      { key: "a", sessionId: null, title: "A", target: { kind: "local", root: "/repo" }, mode: "ask", model: null, conversationId: null, createdAt: 1, lastActivityAt: 1, seenAt: 1, movedToTerminalAt: null },
    ];
    maviStore.timelines = { a: { ...emptyThread(), mcpServers: servers } };
    maviStore.panes = [{ id: "p1", key: "a" }];
    expect(render(MaviView).body).not.toContain("mavi-mcp-status");
    maviPrefs.showMcpStatus = true;
    expect(render(MaviView).body).toContain("mavi-mcp-status");
  });
});
