// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { build, normalizePath } from "vite";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import type * as Reduce from "./reduce";
import type { MaviEntry, ThreadState } from "./types";

/**
 * A replay against Svelte's client runtime. Vitest resolves the server build,
 * where `$state` is a plain object, so `store.test.ts` cannot see a write that
 * misses the proxy the page reads. Here the real store and reducer are bundled
 * for the browser, with only the host stubbed, and an effect stands in for the page.
 */
const HERE = normalizePath(dirname(fileURLToPath(import.meta.url)));
const ROOT = join(HERE, "..", "..", "..");
mkdirSync(join(ROOT, "tmp"), { recursive: true });
const work = mkdtempSync(join(ROOT, "tmp", "mavi-replay-"));
afterAll(() => rmSync(work, { recursive: true, force: true }));

interface Host {
  onEntries: (id: string, entries: MaviEntry[]) => void;
  onStatus: (summary: unknown) => void;
  events: (id: string, after: number) => Promise<{ entries: MaviEntry[]; summary: unknown }>;
  started: number;
}

interface Bundle {
  host: Host;
  newStore: () => typeof import("./store.svelte").maviStore;
  /** Records what the page would show, each time an effect sees it change. */
  watch: <T>(read: () => T) => { seen: T[]; stop: () => void };
  flushSync: () => void;
  reduce: typeof Reduce;
}

const ENTRY = `
    import { flushSync } from "svelte";
    import { maviStore } from "${HERE}/store.svelte.ts";
    import * as reduce from "${HERE}/reduce.ts";
    import { host } from "${HERE}/client.ts";
    export { flushSync, host, reduce };
    export const newStore = () => new maviStore.constructor();
    export const watch = (read) => {
      const seen = [];
      const stop = $effect.root(() => { $effect(() => { seen.push(read()); }); });
      flushSync();
      return { seen, stop };
    };`;

/** What stands in for the modules that reach the host, by file name in this folder. */
const STUBS: Record<string, string> = {
  "client.ts": `
    export const MAVI_MODES = [];
    export const host = {};
    export const onMaviEvents = async (handler) => { host.onEntries = handler; };
    export const onMaviStatus = async (handler) => { host.onStatus = handler; };
    export const maviClient = {
      list: async () => [],
      start: async (request) => ({ id: "s" + ++host.started, target: { kind: "local", root: request.repoPath }, mode: request.mode, phase: "ready", last_activity_ms: 1, touched: [] }),
      events: (id, after) => host.events(id, after),
      send: async () => 1,
      stop: async () => {},
    };`,
  "childTabs.svelte.ts": `export const childTabs = { forget() {} }; export const closeThreadChildren = async () => {};`,
};

let page: Bundle;

beforeAll(async () => {
  const entry = join(work, "entry.svelte.js");
  writeFileSync(entry, ENTRY);
  await build({
    root: ROOT,
    configFile: false,
    logLevel: "error",
    resolve: { conditions: ["browser"] },
    plugins: [
      {
        name: "stub-host",
        enforce: "pre",
        load: (id) => (dirname(id) === HERE ? STUBS[basename(id)] : undefined),
      },
      svelte({ configFile: false }),
    ],
    build: { outDir: work, emptyOutDir: false, minify: false, lib: { entry, formats: ["es"], fileName: () => "page.mjs" } },
  });
  page = (await import(/* @vite-ignore */ pathToFileURL(join(work, "page.mjs")).href)) as Bundle;
}, 60_000);

const j = (value: unknown) => JSON.stringify(value);
const entries = (lines: unknown[], from = 1): MaviEntry[] => lines.map((l, i) => ({ seq: from + i, line: j(l), at_ms: 1 }));
const say = (text: string, turn: number) => ({ type: "mavi_user", text, turn });
const stream = (event: unknown) => ({ type: "stream_event", event });
const HALF_STREAMED = [
  say("go", 1),
  stream({ type: "message_start", message: { id: "m1" } }),
  stream({ type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }),
  stream({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "hello " } }),
];
const WORLD = stream({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "world" } });
const summary = (id: string, extra = {}) => ({ id, mode: "ask", phase: "ready", last_activity_ms: 1, touched: [], ...extra });
const texts = (thread: ThreadState | undefined) => (thread?.items ?? []).map((i) => ("text" in i ? i.text : i.kind));
const start = { target: { kind: "local", repoPath: "/repo" }, mode: "ask", firstMessage: "go" } as const;

beforeEach(() => {
  page.host.started = 0;
  page.host.events = async (id) => ({ entries: [], summary: summary(id) });
});

/** Starts a thread whose first replay is `lines`. */
async function opened(lines: unknown[]) {
  const store = page.newStore();
  await store.init();
  page.host.events = async (id) => ({ entries: entries(lines), summary: summary(id) });
  const key = await store.create(start);
  return { store, key };
}

describe("a replay on the page", () => {
  it("goes on with a message the replay left half streamed, and the page sees it", async () => {
    const { store, key } = await opened(HALF_STREAMED);
    const { seen, stop } = page.watch(() => texts(store.timelines[key]).at(-1));
    page.host.onEntries("s1", entries([WORLD], 5));
    page.flushSync();
    // The whole block then finishes the same item instead of adding another.
    page.host.onEntries("s1", entries([{ type: "assistant", message: { id: "m1", content: [{ type: "text", text: "hello world." }] } }], 6));
    page.flushSync();
    expect(seen).toEqual(["hello ", "hello world", "hello world."]);
    expect(store.timelines[key]!.items).toHaveLength(2);
    stop();
  });

  it("shows a late result for a tool call the replay left running", async () => {
    const call = { type: "assistant", message: { id: "m1", content: [{ type: "tool_use", id: "t1", name: "Read", input: { file_path: "/repo/a" } }] } };
    const { store, key } = await opened([say("go", 1), call]);
    const { seen, stop } = page.watch(() => {
      const tool = store.timelines[key]!.items[1]!;
      return tool.kind === "tool" ? tool.status : null;
    });
    page.host.onEntries("s1", entries([{ type: "user", message: { content: [{ type: "tool_result", tool_use_id: "t1", content: "ok" }] } }], 3));
    page.flushSync();
    expect(seen).toEqual(["running", "ok"]);
    stop();
  });

  it("carries a turn's cost and waiting summary over to the lines after it", async () => {
    const { store, key } = await opened([
      say("go", 1),
      { type: "result", subtype: "success", total_cost_usd: 3 },
      say("more", 2),
      { type: "system", subtype: "post_turn_summary", status_category: "review_ready" },
    ]);
    page.host.onEntries("s1", entries([{ type: "result", subtype: "success", total_cost_usd: 5 }], 5));
    expect(store.timelines[key]!.items.at(-1)).toMatchObject({ costUsd: 2, summary: { category: "review_ready" } });
    const ids = store.timelines[key]!.items.map((i) => i.id);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("numbers a new session's turns after a replayed one's, keeping the items on screen", async () => {
    const { store, key } = await opened([say("one", 1), say("two", 2)]);
    const shown = store.timelines[key]!;
    const first = shown.items[0];
    page.host.onStatus(summary("s1", { phase: "ended" }));
    // No conversation was saved: the new session follows this one, and its replay stops mid message.
    page.host.events = async (id, after) => {
      expect(after).toBe(0);
      return { entries: entries(HALF_STREAMED), summary: summary(id) };
    };
    await store.resume(key);
    const { seen, stop } = page.watch(() => texts(store.timelines[key]).at(-1));
    page.host.onEntries("s2", entries([WORLD, say("four", 2)], 5));
    page.flushSync();
    expect(seen).toEqual(["hello ", "four"]);
    expect(texts(store.timelines[key])).toEqual(["one", "two", "Started a new agent for this thread.", "go", "hello world", "four"]);
    expect(store.timelines[key]!.items.filter((i) => i.kind === "user").map((i) => i.turn)).toEqual([1, 2, 3, 4]);
    expect(store.timelines[key]).toBe(shown);
    expect(store.timelines[key]!.items[0]).toBe(first);
    stop();
  });

  it("applies lines that arrive during the replay after it, once each", async () => {
    const store = page.newStore();
    await store.init();
    page.host.events = async (id) => {
      // Overlaps the replay by one line, then goes on past it.
      page.host.onEntries(id, entries([HALF_STREAMED[3], WORLD], 4));
      return { entries: entries(HALF_STREAMED), summary: summary(id) };
    };
    const key = await store.create(start);
    expect(texts(store.timelines[key])).toEqual(["go", "hello world"]);
  });

  it("keeps a thread whose replay failed following live, with the reason beside it", async () => {
    const store = page.newStore();
    await store.init();
    page.host.events = async () => {
      page.host.onEntries("s1", entries(HALF_STREAMED));
      throw new Error("no such session");
    };
    const key = await store.create(start);
    expect(store.replayErrors[key]).toBe("no such session");
    page.host.onEntries("s1", entries([WORLD], 5));
    expect(texts(store.timelines[key])).toEqual(["go", "hello world"]);
  });

  it("keeps what a replay brought when something after it fails", async () => {
    const store = page.newStore();
    await store.init();
    // A summary that cannot be read throws once the lines are in.
    page.host.events = async () => ({ entries: entries(HALF_STREAMED), summary: null });
    const key = await store.create(start);
    page.host.onEntries("s1", entries([WORLD], 5));
    expect(texts(store.timelines[key])).toEqual(["go", "hello world"]);
  });

  it("brings nothing back for a thread forgotten during its replay", async () => {
    const store = page.newStore();
    await store.init();
    page.host.events = async (id) => {
      const key = store.records[0]!.key;
      page.host.onEntries(id, entries([say("late", 1)]));
      store.forget(key);
      return { entries: entries(HALF_STREAMED), summary: summary(id) };
    };
    // The first message has nowhere to go once its thread is gone.
    const key = await store.create(start);
    expect(store.records).toEqual([]);
    expect(store.timelines[key]).toBeUndefined();
  });

  it("caps a replay as the same lines applied one at a time, and goes on past it", async () => {
    const { MAX_ITEMS, applyAll, applyLine, emptyThread } = page.reduce;
    const lines = Array.from({ length: MAX_ITEMS + 50 }, (_, i) => say(`m${i}`, i + 1));
    const { store, key } = await opened(lines);
    const expected = applyAll(emptyThread(), entries(lines));
    expect(expected.items.length).toBeLessThan(MAX_ITEMS);
    expect(store.timelines[key]).toEqual(expected);
    const next = entries([say("next", MAX_ITEMS + 51)], MAX_ITEMS + 51);
    page.host.onEntries("s1", next);
    applyLine(expected, next[0]!.line, next[0]!.seq, 1);
    expect(store.timelines[key]).toEqual(expected);
  });
});
