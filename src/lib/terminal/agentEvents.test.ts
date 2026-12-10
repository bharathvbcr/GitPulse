import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  consumePendingChildSpawns,
  createAgentEventBus,
  installChildSpawnListener,
  pendingChildSpawns,
  resetPendingChildSpawnsForTests,
  type TerminalAgentMetaPayload,
  type TerminalAgentTouchedFilePayload,
  type TerminalChildClosedPayload,
  type TerminalChildSpawnedPayload,
  type TerminalOpenFileRequestPayload,
} from "./agentEvents";
import type { EventListen } from "./ptyBus";

function makeHarness() {
  const listeners = new Map<string, (event: { payload: unknown }) => void>();
  let unlistenCount = 0;
  const listenFn: EventListen = async (event, handler) => {
    listeners.set(event, handler as (event: { payload: unknown }) => void);
    return () => {
      unlistenCount += 1;
      listeners.delete(event);
    };
  };
  return {
    listenFn,
    emit(event: string, payload: unknown) {
      listeners.get(event)?.({ payload });
    },
    has(event: string) {
      return listeners.has(event);
    },
    get unlistenCount() {
      return unlistenCount;
    },
  };
}

describe("agentEvents", () => {
  it("routes validated terminal-agent-touched-file events for both repo edits and plan artifacts", async () => {
    const harness = makeHarness();
    const bus = createAgentEventBus(harness.listenFn);
    const touched: TerminalAgentTouchedFilePayload[] = [];
    const children: TerminalChildSpawnedPayload[] = [];
    const opened: TerminalOpenFileRequestPayload[] = [];

    const unsub = bus.subscribePanelEvents({
      onChildSpawned: (p) => children.push(p),
      onOpenFile: (p) => opened.push(p),
      onTouchedFile: (p) => touched.push(p),
    });

    await Promise.resolve();
    expect(harness.has("terminal-agent-touched-file")).toBe(true);

    // Valid repo edit.
    harness.emit("terminal-agent-touched-file", {
      id: "term-1",
      repo_path: "/Users/dev/repo",
      path: "src/lib/app.ts",
      artifact: false,
    });
    // Valid Antigravity plan artifact edit.
    harness.emit("terminal-agent-touched-file", {
      id: "term-2",
      repo_path: "/Users/dev/repo",
      path: "implementation_plan.md",
      artifact: true,
    });
    // Adversarial / malformed payloads are dropped fail-closed.
    harness.emit("terminal-agent-touched-file", null);
    harness.emit("terminal-agent-touched-file", {
      id: "",
      repo_path: "/Users/dev/repo",
      path: "src/lib/app.ts",
      artifact: false,
    });
    harness.emit("terminal-agent-touched-file", {
      id: "term-1",
      repo_path: "/Users/dev/repo",
      path: "../outside.ts",
      artifact: false,
    });
    harness.emit("terminal-agent-touched-file", {
      id: "term-1",
      repo_path: "/Users/dev/repo",
      path: "/etc/passwd",
      artifact: false,
    });

    expect(touched).toEqual([
      {
        id: "term-1",
        repo_path: "/Users/dev/repo",
        path: "src/lib/app.ts",
        artifact: false,
      },
      {
        id: "term-2",
        repo_path: "/Users/dev/repo",
        path: "implementation_plan.md",
        artifact: true,
      },
    ]);

    unsub();
    expect(harness.has("terminal-agent-touched-file")).toBe(false);
  });

  it("replays buffered terminal-agent-meta to late subscribers and forgets on exit", async () => {
    const harness = makeHarness();
    const bus = createAgentEventBus(harness.listenFn);
    const earlyUnsub = bus.subscribePanelEvents({});
    await Promise.resolve();

    harness.emit("terminal-agent-meta", {
      id: "term-42",
      agent: "agy",
      conversation_id: "ec33ebf9-0cba-4100-8142-c61503f6c587",
      artifact_dir: "/Users/dev/.gemini/antigravity/brain/ec33ebf9",
    });

    const received: TerminalAgentMetaPayload[] = [];
    const subUnsub = bus.subscribeAgentMeta("term-42", (meta) => received.push(meta));
    await Promise.resolve();

    expect(received).toEqual([
      {
        id: "term-42",
        agent: "agy",
        conversation_id: "ec33ebf9-0cba-4100-8142-c61503f6c587",
        artifact_dir: "/Users/dev/.gemini/antigravity/brain/ec33ebf9",
      },
    ]);

    bus.forgetAgentMeta("term-42");
    subUnsub();
    earlyUnsub();
  });

  it("routes validated terminal-child-closed payloads and drops malformed events", async () => {
    const harness = makeHarness();
    const bus = createAgentEventBus(harness.listenFn);
    const closed: TerminalChildClosedPayload[] = [];

    const unsub = bus.subscribePanelEvents({
      onChildClosed: (p) => closed.push(p),
    });

    await Promise.resolve();
    expect(harness.has("terminal-child-closed")).toBe(true);

    harness.emit("terminal-child-closed", {
      id: "term-100-child",
      parent_session_id: "term-100-parent",
      repo_path: "/Users/dev/repo",
    });
    harness.emit("terminal-child-closed", null);
    harness.emit("terminal-child-closed", {
      id: "",
      parent_session_id: "term-100-parent",
      repo_path: "/Users/dev/repo",
    });
    harness.emit("terminal-child-closed", {
      id: "term-100-child",
      parent_session_id: "",
      repo_path: "/Users/dev/repo",
    });
    harness.emit("terminal-child-closed", {
      id: "term-100-child",
      parent_session_id: "term-100-parent",
      repo_path: "",
    });

    expect(closed).toEqual([
      {
        id: "term-100-child",
        parent_session_id: "term-100-parent",
        repo_path: "/Users/dev/repo",
      },
    ]);

    unsub();
    expect(harness.has("terminal-child-closed")).toBe(false);
  });
});

describe("dispatchTouchedFile", () => {
  it("routes a valid outside event to panel subscribers and refuses an invalid one", async () => {
    const { createAgentEventBus } = await import("./agentEvents");
    const bus = createAgentEventBus(() => Promise.resolve(() => {}));
    const seen: string[] = [];
    const stop = bus.subscribePanelEvents({ onTouchedFile: (p) => seen.push(`${p.repo_path}:${p.path}`) });
    expect(bus.dispatchTouchedFile({ id: "mavi:k", repo_path: "/r", path: "src/a.ts", artifact: false })).toBe(true);
    expect(bus.dispatchTouchedFile({ id: "mavi:k", repo_path: "/r", path: "../etc/passwd", artifact: false })).toBe(false);
    expect(bus.dispatchTouchedFile({ id: "mavi:k", repo_path: "relative", path: "a", artifact: false })).toBe(false);
    stop();
    expect(seen).toEqual(["/r:src/a.ts"]);
  });
});

describe("pendingChildSpawns boot listener", () => {
  it("carries the split-grid sequence of a child and drops one that is not a positive integer", async () => {
    resetPendingChildSpawnsForTests();
    const harness = makeHarness();
    const stop = await installChildSpawnListener(harness.listenFn);
    const base = { parent_session_id: "p1", repo_path: "/repo/s", cwd: "/repo/s", shell: "/bin/zsh", launcher: "shell", split: true };
    harness.emit("terminal-child-spawned", { ...base, id: "s1", split_grid_seq: 3 });
    harness.emit("terminal-child-spawned", { ...base, id: "s2", split_grid_seq: -1 });
    harness.emit("terminal-child-spawned", { ...base, id: "s3", split_grid_seq: "4" });
    harness.emit("terminal-child-spawned", { ...base, id: "s4" });
    harness.emit("terminal-child-spawned", { ...base, id: "s5", split_grid_seq: 1.5 });
    harness.emit("terminal-child-spawned", { ...base, id: "s6", split_grid_seq: 0 });
    const spawned = consumePendingChildSpawns("/repo/s", { caseInsensitive: false });
    expect(spawned.map((item) => [item.id, item.split_grid_seq])).toEqual([
      ["s1", 3],
      ["s2", undefined],
      ["s3", undefined],
      ["s4", undefined],
      ["s5", undefined],
      ["s6", undefined],
    ]);
    stop();
  });

  it("buffers pre-mount child spawns per repo, deduplicates, prunes closes, and drains once", async () => {
    resetPendingChildSpawnsForTests();
    const harness = makeHarness();
    const stop = await installChildSpawnListener(harness.listenFn);

    harness.emit("terminal-child-spawned", {
      id: "c1",
      parent_session_id: "p1",
      repo_path: "/repo/a",
      cwd: "/repo/a",
      shell: "/bin/zsh",
      launcher: "agy",
      name: "worker-1",
      split: true,
    });
    harness.emit("terminal-child-spawned", {
      id: "c1",
      parent_session_id: "p1",
      repo_path: "/repo/a",
      cwd: "/repo/a",
      shell: "/bin/zsh",
      launcher: "agy",
      name: "worker-1-updated",
      split: true,
    });
    harness.emit("terminal-child-spawned", {
      id: "c2",
      parent_session_id: "p2",
      repo_path: "/repo/b",
      cwd: "/repo/b",
      shell: "/bin/zsh",
      launcher: "claude",
      split: false,
    });
    harness.emit("terminal-child-spawned", {
      id: "c3",
      parent_session_id: "p1",
      repo_path: "/repo/a",
      cwd: "/repo/a",
      shell: "/bin/zsh",
      launcher: "agy",
      split: false,
    });
    harness.emit("terminal-child-closed", {
      id: "c3",
      parent_session_id: "p1",
      repo_path: "/repo/a",
    });

    const consumedA = consumePendingChildSpawns("/repo/a/", { caseInsensitive: false });
    expect(consumedA.map((item) => [item.id, item.name])).toEqual([["c1", "worker-1-updated"]]);
    expect(consumePendingChildSpawns("/repo/a", { caseInsensitive: false })).toEqual([]);
    expect(get(pendingChildSpawns).map((item) => item.id)).toEqual(["c2"]);

    stop();
    resetPendingChildSpawnsForTests();
  });
});

describe("terminal-supervision-event routing", () => {
  it("validates and routes live supervision events while rejecting malformed payloads", async () => {
    const { createAgentEventBus, validSupervisionEvent } = await import("./agentEvents");
    const harness = makeHarness();
    const bus = createAgentEventBus(harness.listenFn);
    const seen: unknown[] = [];
    const unsub = bus.subscribePanelEvents({
      onSupervisionEvent: (payload) => seen.push(payload),
    });
    await Promise.resolve();
    expect(harness.has("terminal-supervision-event")).toBe(true);

    harness.emit("terminal-supervision-event", {
      seq: 7,
      ts_ms: 1_700_000_000_000,
      kind: "command_result",
      repo_path: "/repo/gitpulse",
      parent_session_id: "term-parent",
      child_session_id: "term-child",
      launcher: "shell",
      title: "worker",
      child_alias: "tests",
      command: "cargo test",
      origin: "orchestrator",
      gate_verdict: { decision: "allow", checked: true },
      duration_ms: 420,
      exit_code: 0,
      outcome: "ok",
    });
    harness.emit("terminal-supervision-event", { kind: "unknown", repo_path: "/r", parent_session_id: "p", child_session_id: "c" });
    harness.emit("terminal-supervision-event", null);

    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({
      seq: 7,
      kind: "command_result",
      parent_session_id: "term-parent",
      child_session_id: "term-child",
      command: "cargo test",
      gate_verdict: { decision: "allow", checked: true, notice: null },
      duration_ms: 420,
      exit_code: 0,
    });
    expect(validSupervisionEvent({ kind: "spawn", repo_path: "", parent_session_id: "p", child_session_id: "c" })).toBeNull();
    unsub();
    expect(harness.has("terminal-supervision-event")).toBe(false);
  });
});
