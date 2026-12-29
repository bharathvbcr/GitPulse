// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile } from "svelte/compiler";
import { afterEach, describe, expect, it, vi } from "vitest";
import { markMainReady, resetMainReadyForTest } from "./bootReady";
import { deferUntilMainReadyIdle, resetPostReadyForTests } from "./postReady";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const read = (...segments: string[]) => readFileSync(join(ROOT, ...segments), "utf8");

describe("deferUntilMainReadyIdle", () => {
  afterEach(() => {
    resetMainReadyForTest();
    resetPostReadyForTests();
  });

  it("invokes zero widget IPCs before markMainReady() and runs them after ready + idle", async () => {
    resetMainReadyForTest();
    const calls: string[] = [];
    const idleQueue: Array<() => void> = [];
    const scheduleIdle = (cb: () => void) => {
      idleQueue.push(cb);
      return () => {
        const idx = idleQueue.indexOf(cb);
        if (idx >= 0) idleQueue.splice(idx, 1);
      };
    };

    const cancels = [
      deferUntilMainReadyIdle(() => calls.push("cmd_spend_summary"), { scheduleIdle }),
      deferUntilMainReadyIdle(() => calls.push("startHostLoad"), { scheduleIdle }),
      deferUntilMainReadyIdle(() => calls.push("loadSessionAlerts"), { scheduleIdle }),
      deferUntilMainReadyIdle(() => calls.push("adoptDetachedSessions"), { scheduleIdle }),
    ];

    // Flush microtasks before markMainReady: nothing may run or even schedule idle work.
    await Promise.resolve();
    await Promise.resolve();
    expect(calls).toEqual([]);
    expect(idleQueue).toHaveLength(0);

    // Release cmd_main_ready barrier: idle callbacks are queued, still not executed eagerly.
    markMainReady();
    await Promise.resolve();
    await Promise.resolve();
    expect(calls).toEqual([]);
    expect(idleQueue).toHaveLength(4);

    // Idle flush runs all deferred widget startups.
    while (idleQueue.length > 0) {
      idleQueue.shift()!();
    }
    expect(calls).toEqual([
      "cmd_spend_summary",
      "startHostLoad",
      "loadSessionAlerts",
      "adoptDetachedSessions",
    ]);

    for (const cancel of cancels) cancel();
  });

  it("cancels pending widget work cleanly if unmounted before markMainReady()", async () => {
    resetMainReadyForTest();
    const fn = vi.fn();
    const idleQueue: Array<() => void> = [];
    const cancel = deferUntilMainReadyIdle(fn, {
      scheduleIdle: (cb) => {
        idleQueue.push(cb);
        return () => {};
      },
    });

    cancel();
    markMainReady();
    await Promise.resolve();
    await Promise.resolve();
    for (const cb of idleQueue) cb();

    expect(fn).not.toHaveBeenCalled();
  });
});

describe("shell widget readiness gating before cmd_main_ready", () => {
  it("gates LiveSpendHud spendApi.summary behind main-ready idle barrier", () => {
    const src = read("src", "lib", "components", "LiveSpendHud.svelte");
    const { warnings } = compile(src, { generate: "client", filename: "LiveSpendHud.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);

    expect(src).toContain('from "../boot/bootReady"');
    expect(src).toContain('from "../boot/postReady"');
    expect(src).toContain("isMainReady()");
    expect(src).toContain("deferUntilMainReadyIdle(");
    // Must not unconditionally invoke refreshSpend(repo) in $effect without checking isMainReady().
    const effectBlock = src.slice(src.indexOf("$effect("), src.indexOf("const maviSummaries"));
    expect(effectBlock).toContain("isMainReady()");
    expect(effectBlock).toContain("deferUntilMainReadyIdle(");
  });

  it("gates StatusBar startHostLoad and startResourceBudgets behind deferUntilMainReadyIdle", () => {
    const src = read("src", "lib", "components", "StatusBar.svelte");
    const { warnings } = compile(src, { generate: "client", filename: "StatusBar.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);

    expect(src).toContain('from "../boot/postReady"');
    const mountStart = src.indexOf("onMount(");
    const mountEnd = src.indexOf("let watchLabel", mountStart);
    const mountBlock = src.slice(mountStart, mountEnd);
    const gatePos = mountBlock.indexOf("deferUntilMainReadyIdle(");
    const hostLoadPos = mountBlock.indexOf("startHostLoad()");
    const budgetPos = mountBlock.indexOf("startResourceBudgets()");
    expect(gatePos).toBeGreaterThan(-1);
    expect(hostLoadPos).toBeGreaterThan(gatePos);
    expect(budgetPos).toBeGreaterThan(gatePos);
  });

  it("gates MaviBridge bootCoordinator.ensureNotificationConfig, maviStore.initMetadata, and childTabs.start behind deferUntilMainReadyIdle", () => {
    const src = read("src", "lib", "components", "mavi", "MaviBridge.svelte");
    const { warnings } = compile(src, { generate: "client", filename: "MaviBridge.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);

    expect(src).toContain('from "../../boot/postReady"');
    const firstMountStart = src.indexOf("onMount(");
    const firstMountEnd = src.indexOf("// Files a Manvi agent changes", firstMountStart);
    const firstMount = src.slice(firstMountStart, firstMountEnd);
    const gate1 = firstMount.indexOf("deferUntilMainReadyIdle(");
    expect(gate1).toBeGreaterThan(-1);
    expect(firstMount.indexOf("bootCoordinator")).toBeGreaterThan(gate1);
    expect(firstMount.indexOf("ensureNotificationConfig()")).toBeGreaterThan(gate1);
    expect(firstMount.indexOf("initMetadata()")).toBeGreaterThan(gate1);
    expect(firstMount).not.toContain("loadSessionAlerts()");
    expect(firstMount).not.toContain("getNotificationSettings()");

    const childMountStart = src.indexOf("// A terminal tab the agent started");
    const childMountEnd = src.indexOf("function onScreen", childMountStart);
    const childMount = src.slice(childMountStart, childMountEnd);
    const gate2 = childMount.indexOf("deferUntilMainReadyIdle(");
    expect(gate2).toBeGreaterThan(-1);
    expect(childMount.indexOf("childTabs.start()")).toBeGreaterThan(gate2);
  });

  it("gates SessionNotificationBridge adoptDetachedSessions, bindAttention, and listener setup behind whenMainReady and deferUntilMainReadyIdle", () => {
    const src = read("src", "lib", "components", "SessionNotificationBridge.svelte");
    const { warnings } = compile(src, {
      generate: "client",
      filename: "SessionNotificationBridge.svelte",
    });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);

    expect(src).toContain('from "../boot/bootReady"');
    expect(src).toContain('from "../boot/postReady"');
    const mountStart = src.indexOf("onMount(");
    const mountBlock = src.slice(mountStart);
    const readyPos = mountBlock.indexOf("whenMainReady()");
    const idlePos = mountBlock.indexOf("deferUntilMainReadyIdle(");
    expect(readyPos).toBeGreaterThan(-1);
    expect(idlePos).toBeGreaterThan(-1);
    expect(mountBlock.indexOf('listen<string>("gitpulse-session-notification-open"')).toBeGreaterThan(readyPos);
    expect(mountBlock.indexOf("adoptDetachedSessions(")).toBeGreaterThan(idlePos);
    expect(mountBlock.indexOf("bindAttention(")).toBeGreaterThan(idlePos);
  });

  it("keeps core boot listeners attached before invoking cmd_main_ready in App.svelte", () => {
    const app = read("src", "App.svelte");
    const allSettledPos = app.indexOf("waitForBootListeners(),");
    const mainReadyPos = app.indexOf('invoke<WakePayload>("cmd_main_ready")');
    expect(allSettledPos).toBeGreaterThan(-1);
    expect(mainReadyPos).toBeGreaterThan(allSettledPos);
  });
});
