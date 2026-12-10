import { describe, it, expect, vi } from "vitest";
import { IpcError } from "../../ipc/invoke";
import { get } from "svelte/store";
import {
  createHarnessStore,
  deriveGovernanceSummary,
  promptSafe,
  unconfirmedEndpoint,
  verdictDetail,
  verdictLabel,
  type AiStatus,
  type HarnessStatus,
  type PolicyVerdict,
} from "../harnessStore";
import type { Grant, GrantView } from "../../grants/types";
import { MAX_AGENT_ACTIONS } from "../../agents/activity";
import type { CatchUp } from "../../ingest/types";
import {
  ledgerStatus,
  type LedgerEvent,
  type LedgerStatus,
} from "../../ledger/types";

function verdict(overrides: Partial<PolicyVerdict>): PolicyVerdict {
  return {
    status: "allowed",
    checked: true,
    target: "git commit -m x",
    rule: "",
    severity: "",
    reason: "",
    demoted: "",
    task_id: "",
    grant_id: "",
    granted_by: "",
    widened: "",
    degraded: [],
    detail: "",
    detail_code: "",
    ...overrides,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (err: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const caughtUp = (recorded = 0): CatchUp => ({
  recorded,
  transcripts: 0,
  skipped_lines: 0,
  reflog_entries: 0,
  refused_outside_corpus: 0,
  truncated: false,
  error: "",
});

const recording = (repoPath: string): LedgerStatus =>
  ledgerStatus({
    recording: true,
    path: `${repoPath}/.devcouncil/ledger.sqlite`,
    dropped: 0,
    error: "",
    error_code: "",
  });

function ledgerEvent(
  repoPath: string,
  id: number,
  ulid: string,
  label: string,
): LedgerEvent {
  return {
    id,
    ulid,
    ts_utc: `2026-09-01T12:00:${String(id % 60).padStart(2, "0")}Z`,
    schema_version: 1,
    repo_path: repoPath,
    worktree_path: null,
    actor_kind: "agent",
    actor_id: null,
    session_id: null,
    task_id: null,
    action: "git.commit",
    object: label,
    argv_json: null,
    outcome: "ok",
    verdict_json: null,
    before_ref: null,
    after_ref: null,
    duration_ms: null,
    detail_json: null,
  };
}

function ledgerInvoke(
  ledgers: Map<string, LedgerEvent[]>,
  tailCalls: Array<{ repoPath: string; cursor: number }> = [],
) {
  return (async (cmd: string, args?: Record<string, unknown>) => {
    const repoPath = String(args?.repoPath ?? "");
    if (cmd === "cmd_catch_up") return caughtUp();
    if (cmd === "cmd_ledger_status") return recording(repoPath);
    if (cmd === "cmd_ledger_tail") {
      const cursor = Number(args?.cursor ?? 0);
      const limit = Number(args?.limit ?? 200);
      tailCalls.push({ repoPath, cursor });
      const after = (ledgers.get(repoPath) ?? []).filter(
        (event) => event.id > cursor,
      );
      // `newest` is `ledger::tail_newest`: the last `limit` rows, oldest first.
      return args?.newest === true
        ? after.slice(-limit)
        : after.slice(0, limit);
    }
    throw new Error(`unexpected ${cmd}`);
  }) as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
}

describe("ledger sync cost", () => {
  it("reads a long history's newest window in one request, not by paging all of it", async () => {
    // Each request runs `git worktree list` in the backend. Draining a
    // 29,573-row ledger 200 rows at a time was ~148 of them at launch.
    const repo = "/repos/long";
    const row = (id: number) => ({
      ...ledgerEvent(
        repo,
        id,
        `01L${String(id).padStart(23, "0")}`,
        `row ${id}`,
      ),
      ts_utc: new Date(Date.UTC(2026, 8, 1) + id * 1000).toISOString(),
    });
    const rows = Array.from({ length: 1000 }, (_, i) => row(i + 1));
    const calls: Array<{ repoPath: string; cursor: number }> = [];
    const store = createHarnessStore({
      invoke: ledgerInvoke(new Map([[repo, rows]]), calls),
    });

    await store.catchUp(repo);
    expect(calls).toEqual([{ repoPath: repo, cursor: 0 }]);
    expect(get(store).ledgerCursor).toBe(1000);
    const labels = get(store).actions.map((action) => action.label);
    expect(labels).toHaveLength(MAX_AGENT_ACTIONS);
    expect(labels.at(0)).toBe(`row ${1000 - MAX_AGENT_ACTIONS + 1}`);
    expect(labels.at(-1)).toBe("row 1000");

    rows.push(row(1001));
    await store.catchUp(repo);
    expect(calls.at(-1)).toEqual({ repoPath: repo, cursor: 1000 });
    expect(get(store).actions.at(-1)?.label).toBe("row 1001");
  });

  it("folds a burst of append announcements into one more sync, and loses none of the rows", async () => {
    // A catch-up announces every replayed row. One sync per announcement was
    // two backend git processes per row.
    const repo = "/repos/burst";
    const rows = [ledgerEvent(repo, 1, `01B${"1".padStart(23, "0")}`, "row 1")];
    const calls: Array<{ repoPath: string; cursor: number }> = [];
    const backend = ledgerInvoke(new Map([[repo, rows]]), calls);
    // Both ledger commands authenticate the repository in the backend.
    let authenticated = 0;
    const invoke = (<T>(cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_ledger_status" || cmd === "cmd_ledger_tail")
        authenticated += 1;
      return backend<T>(cmd, args);
    }) as typeof backend;
    const store = createHarnessStore({ invoke });
    store.activateRepository(repo);

    const first = store.syncLedger(repo);
    for (let id = 2; id <= 11; id += 1) {
      rows.push(
        ledgerEvent(
          repo,
          id,
          `01B${String(id).padStart(23, "0")}`,
          `row ${id}`,
        ),
      );
      void store.syncLedger(repo);
    }
    const last = store.syncLedger(repo);
    await Promise.all([first, last]);

    expect(authenticated).toBe(4); // two syncs, a status and a tail each
    expect(get(store).ledgerCursor).toBe(11);
    expect(get(store).actions.map((action) => action.label)).toContain(
      "row 11",
    );

    await store.syncLedger(repo);
    expect(authenticated).toBe(6); // a later request, after the burst, still runs
  });
});

const harnessOk = {
  available: true,
  binary: "manvi",
  protocol: 1,
  posture: "host",
  ops: [],
  error: "",
  error_code: "",
} as HarnessStatus;

function aiWith(model: string, harness: HarnessStatus = harnessOk): AiStatus {
  return {
    harness,
    endpoints: [],
    selected: { base_url: "http://x", model },
    model_info: null,
    model_detail: "",
    ready: true,
    detail: "",
    manvi: { state: "not_installed", detail: "", selection: null },
  } as unknown as AiStatus;
}

describe("probe token staleness", () => {
  it("ignores a late resolution from an older overlapping probe", async () => {
    const calls: Array<{ cmd: string; d: ReturnType<typeof deferred<never>> }> =
      [];
    const store = createHarnessStore({
      invoke: (async (cmd: string) => {
        const d = deferred<never>();
        calls.push({ cmd, d });
        return d.promise;
      }) as never,
    });

    const first = store.refreshAi();
    const second = store.refreshAi();
    // Two probes in flight.
    expect(calls.filter((c) => c.cmd === "cmd_ai_status")).toHaveLength(2);
    // The NEWER one resolves first and must stick.
    calls[1].d.resolve(aiWith("new-model") as never);
    await second;
    expect(get(store).ai?.selected?.model).toBe("new-model");
    expect(get(store).isProbing).toBe(false);

    // The stale one resolves late; it must not overwrite or re-enter probing.
    calls[0].d.resolve(aiWith("stale-model") as never);
    await first;
    expect(get(store).ai?.selected?.model).toBe("new-model");
    expect(get(store).isProbing).toBe(false);
  });

  it("a stale error resolution does not clobber fresh state", async () => {
    const calls: Array<{ cmd: string; d: ReturnType<typeof deferred<never>> }> =
      [];
    const store = createHarnessStore({
      invoke: (async (cmd: string) => {
        const d = deferred<never>();
        calls.push({ cmd, d });
        return d.promise;
      }) as never,
    });

    const first = store.refreshAi();
    const second = store.refreshAi();
    calls[1].d.resolve(aiWith("fresh") as never);
    await second;

    calls[0].d.reject(new Error("boom") as never);
    await first;
    expect(get(store).ai?.selected?.model).toBe("fresh");
    expect(get(store).error).toBeNull();
  });

  it("reconnect's sidecar handshake cannot be overwritten by a stale refresh", async () => {
    const calls: Array<{ cmd: string; d: ReturnType<typeof deferred<never>> }> =
      [];
    const store = createHarnessStore({
      invoke: (async (cmd: string) => {
        const d = deferred<never>();
        calls.push({ cmd, d });
        return d.promise;
      }) as never,
    });
    const flush = async () => {
      for (let i = 0; i < 25; i += 1) await Promise.resolve();
    };

    const staleRefresh = store.refresh();
    const reconnect = store.reconnect();
    // refresh() is still waiting on its sidecar handshake, so only two
    // commands are in flight so far.
    expect(calls.map((c) => c.cmd)).toEqual([
      "cmd_harness_status",
      "cmd_harness_reconnect",
    ]);

    // Reconnect finishes its handshake, which chains into its own AI probe.
    calls[1].d.resolve({ ...harnessOk, posture: "reconnected" } as never);
    await flush();
    expect(calls.map((c) => c.cmd)).toEqual([
      "cmd_harness_status",
      "cmd_harness_reconnect",
      "cmd_ai_status",
    ]);
    // The probe payload carries the restarted sidecar's status, as the real
    // command does.
    calls[2].d.resolve(
      aiWith("reconnected-model", {
        ...harnessOk,
        posture: "reconnected",
      }) as never,
    );
    await reconnect;
    expect(get(store).harness?.posture).toBe("reconnected");
    expect(get(store).ai?.selected?.model).toBe("reconnected-model");

    // The pre-reconnect handshake fails late — ignored wholesale.
    calls[0].d.reject(new Error("late failure") as never);
    await staleRefresh;
    expect(get(store).harness?.posture).toBe("reconnected");
    expect(get(store).error).toBeNull();
  });
});

describe("harness error retention", () => {
  it("keeps a sidecar connection error when a later AI probe reports a clean nested harness", async () => {
    const store = createHarnessStore({
      invoke: (async (cmd: string) => {
        if (cmd === "cmd_harness_status") {
          return {
            ...harnessOk,
            available: false,
            error: "sidecar not running",
            error_code: "not_installed",
          };
        }
        if (cmd === "cmd_ai_status") {
          return aiWith("m", { ...harnessOk, error: "", error_code: "" });
        }
        throw new Error(`unexpected ${cmd}`);
      }) as never,
    });
    await store.refresh();
    expect(get(store).harness?.error).toBe("sidecar not running");
    expect(get(store).harness?.error_code).toBe("not_installed");
    expect(get(store).ai?.selected?.model).toBe("m");
  });

  it("does not keep a stale connected state when status and AI revalidation both reject", async () => {
    let failing = false;
    const store = createHarnessStore({
      invoke: (async (cmd: string) => {
        if (failing) {
          throw new Error(
            cmd +
              " transport unavailable; Authorization: Bearer opaque-status-secret",
          );
        }
        if (cmd === "cmd_harness_status") return harnessOk;
        if (cmd === "cmd_ai_status") return aiWith("m");
        throw new Error("unexpected " + cmd);
      }) as never,
    });

    await store.refresh();
    expect(get(store).harness?.available).toBe(true);

    failing = true;
    await store.refresh();

    expect(get(store).harness?.available).toBe(false);
    expect(get(store).harness?.error).toContain("transport unavailable");
    expect(get(store).harness?.error).toContain(
      "Authorization: Bearer <redacted>",
    );
    expect(get(store).harness?.error).not.toContain("opaque-status-secret");
    expect(get(store).error).toContain("transport unavailable");
  });

  it("never stores a JavaScript runtime fault as the Manvi status reason", async () => {
    const raw = "Cannot read properties of undefined (reading 'invoke')";
    const store = createHarnessStore({
      invoke: (async () => {
        throw new TypeError(raw);
      }) as never,
    });

    await store.refresh();

    expect(get(store).harness?.available).toBe(false);
    expect(get(store).harness?.error).toBe("Something went wrong inside Waylode. Details are in Diagnostics.");
    expect(get(store).error).toBe("Something went wrong inside Waylode. Details are in Diagnostics.");
    expect(JSON.stringify(get(store))).not.toContain("reading 'invoke'");
  });
});

describe("repository-scoped ledger projection", () => {
  const repoA = "/repos/A";
  const repoB = "/repos/B";

  it("keeps independent cursors and identities for equal row ids in different repositories", async () => {
    const calls: Array<{ repoPath: string; cursor: number }> = [];
    const ledgers = new Map([
      [
        repoA,
        [
          ledgerEvent(repoA, 5, "01A00000000000000000000005", "A five"),
          ledgerEvent(repoA, 100, "01A00000000000000000000100", "A hundred"),
        ],
      ],
      [repoB, [ledgerEvent(repoB, 5, "01B00000000000000000000005", "B five")]],
    ]);
    const store = createHarnessStore({ invoke: ledgerInvoke(ledgers, calls) });

    await store.catchUp(repoA);
    const aFiveIdentity = get(store).actions[0].identity;
    expect(get(store).ledgerCursor).toBe(100);

    await store.catchUp(repoB);
    const bState = get(store);
    expect(bState.ledgerCursor).toBe(5);
    expect(bState.ledger?.path).toBe(`${repoB}/.devcouncil/ledger.sqlite`);
    expect(bState.actions.map((action) => action.label)).toEqual(["B five"]);
    expect(calls).toContainEqual({ repoPath: repoB, cursor: 0 });
    expect(bState.actions[0].identity).not.toBe(aFiveIdentity);

    store.activateRepository(repoA);
    expect(get(store).ledgerCursor).toBe(100);
    expect(get(store).ledger?.path).toBe(`${repoA}/.devcouncil/ledger.sqlite`);
    expect(get(store).actions.map((action) => action.label)).toEqual([
      "A five",
      "A hundred",
    ]);
  });

  it("clears only the visible journal without replaying durable rows on the next sync", async () => {
    const calls: Array<{ repoPath: string; cursor: number }> = [];
    const ledgers = new Map([
      [repoA, [ledgerEvent(repoA, 9, "01A00000000000000000000009", "durable")]],
    ]);
    const store = createHarnessStore({ invoke: ledgerInvoke(ledgers, calls) });

    await store.catchUp(repoA);
    expect(get(store).ledgerCursor).toBe(9);
    store.clearActions();
    expect(get(store).actions).toEqual([]);

    await store.syncLedger(repoA);

    expect(get(store).actions).toEqual([]);
    expect(get(store).ledgerCursor).toBe(9);
    expect(calls.at(-1)).toEqual({ repoPath: repoA, cursor: 9 });
  });

  it("updates an inactive repository bucket without leaking a late event into the active journal", async () => {
    const aStatus = deferred<LedgerStatus>();
    const aTail = deferred<LedgerEvent[]>();
    const store = createHarnessStore({
      invoke: (async (cmd: string, args?: Record<string, unknown>) => {
        const path = String(args?.repoPath ?? "");
        if (cmd === "cmd_catch_up") return caughtUp();
        if (cmd === "cmd_ledger_status") {
          return path === repoA ? aStatus.promise : recording(path);
        }
        if (cmd === "cmd_ledger_tail") {
          return path === repoA
            ? aTail.promise
            : [ledgerEvent(repoB, 5, "01B00000000000000000000005", "B active")];
        }
        throw new Error(`unexpected ${cmd}`);
      }) as never,
    });

    await store.catchUp(repoB);
    const lateA = store.syncLedger(repoA);
    aStatus.resolve(recording(repoA));
    await Promise.resolve();
    aTail.resolve([
      ledgerEvent(repoA, 7, "01A00000000000000000000007", "A late"),
    ]);
    await lateA;

    expect(get(store).actions.map((action) => action.label)).toEqual([
      "B active",
    ]);
    store.activateRepository(repoA);
    expect(get(store).actions.map((action) => action.label)).toEqual([
      "A late",
    ]);
  });

  it("rejects rapid A/B/A catch-up responses that arrive out of order", async () => {
    const pending: Array<{
      repoPath: string;
      response: ReturnType<typeof deferred<CatchUp>>;
    }> = [];
    const ledgers = new Map([
      [
        repoA,
        [ledgerEvent(repoA, 10, "01A00000000000000000000010", "A fresh")],
      ],
      [repoB, [ledgerEvent(repoB, 3, "01B00000000000000000000003", "B stale")]],
    ]);
    const store = createHarnessStore({
      invoke: (async (cmd: string, args?: Record<string, unknown>) => {
        const repoPath = String(args?.repoPath ?? "");
        if (cmd === "cmd_catch_up") {
          const response = deferred<CatchUp>();
          pending.push({ repoPath, response });
          return response.promise;
        }
        if (cmd === "cmd_ledger_status") return recording(repoPath);
        if (cmd === "cmd_ledger_tail") {
          const cursor = Number(args?.cursor ?? 0);
          return (ledgers.get(repoPath) ?? []).filter(
            (event) => event.id > cursor,
          );
        }
        throw new Error(`unexpected ${cmd}`);
      }) as never,
    });

    const firstA = store.catchUp(repoA);
    const middleB = store.catchUp(repoB);
    const secondA = store.catchUp(repoA);
    expect(pending.map((call) => call.repoPath)).toEqual([repoA, repoB, repoA]);

    pending[2].response.resolve(caughtUp(30));
    await secondA;
    expect(get(store).catchUp?.recorded).toBe(30);
    expect(get(store).actions.map((action) => action.label)).toEqual([
      "A fresh",
    ]);

    pending[1].response.resolve(caughtUp(20));
    await middleB;
    pending[0].response.resolve(caughtUp(10));
    await firstA;

    expect(get(store).catchUp?.recorded).toBe(30);
    expect(get(store).ledgerCursor).toBe(10);
    expect(get(store).actions.map((action) => action.label)).toEqual([
      "A fresh",
    ]);
  });

  it("keeps catch-up metadata when its own append notification starts a ledger sync", async () => {
    const catchUpResponse = deferred<CatchUp>();
    const ledgers = new Map([
      [
        repoA,
        [ledgerEvent(repoA, 4, "01A00000000000000000000004", "caught up")],
      ],
    ]);
    const invokeLedger = ledgerInvoke(ledgers);
    const store = createHarnessStore({
      invoke: (async (cmd: string, args?: Record<string, unknown>) => {
        if (cmd === "cmd_catch_up") return catchUpResponse.promise;
        return invokeLedger(cmd, args);
      }) as never,
    });

    const catchingUp = store.catchUp(repoA);
    await store.syncLedger(repoA);
    catchUpResponse.resolve(caughtUp(4));
    await catchingUp;

    expect(get(store).catchUp?.recorded).toBe(4);
    expect(get(store).ledgerCursor).toBe(4);
    expect(get(store).actions.map((action) => action.label)).toEqual([
      "caught up",
    ]);
  });

  it("does not collide an ephemeral action with a durable row using the same numeric id", async () => {
    const ledgers = new Map<string, LedgerEvent[]>();
    const store = createHarnessStore({ invoke: ledgerInvoke(ledgers) });
    await store.catchUp(repoA);
    store.recordAction({ kind: "commit", label: "ephemeral", ok: true }, 1);
    const ephemeralId = get(store).actions[0].id;
    ledgers.set(repoA, [
      ledgerEvent(repoA, ephemeralId, "01A0000000000000000000000E", "durable"),
    ]);

    await store.syncLedger(repoA);

    const state = get(store);
    expect(state.actions.map((action) => action.label).sort()).toEqual([
      "durable",
      "ephemeral",
    ]);
    expect(new Set(state.actions.map((action) => action.identity)).size).toBe(
      2,
    );
  });

  it("uses one bucket for normalized spellings of the active canonical path", () => {
    const store = createHarnessStore({ invoke: ledgerInvoke(new Map()) });
    store.activateRepository(`${repoA}/`);
    store.recordAction({ kind: "commit", label: "canonical", ok: true }, 1);

    store.activateRepository(repoA);

    expect(get(store).actions.map((action) => action.label)).toEqual([
      "canonical",
    ]);
  });

  it("does not republish the journal when the active repository is already that key", () => {
    const store = createHarnessStore({ invoke: ledgerInvoke(new Map()) });
    store.activateRepository(repoA);
    store.recordAction({ kind: "commit", label: "once", ok: true }, 1);

    let publishes = 0;
    const stop = store.subscribe(() => {
      publishes += 1;
    });
    store.activateRepository(repoA);
    store.activateRepository(`${repoA}/`);
    expect(publishes).toBe(1);

    store.activateRepository(repoB);
    expect(get(store).actions).toEqual([]);
    expect(publishes).toBe(2);

    store.activateRepository(repoA);
    expect(get(store).actions.map((action) => action.label)).toEqual(["once"]);
    expect(publishes).toBe(3);
    stop();
  });

  it("does not republish when clearing an already-unscoped journal", () => {
    const store = createHarnessStore({ invoke: ledgerInvoke(new Map()) });
    let publishes = 0;
    const stop = store.subscribe(() => {
      publishes += 1;
    });
    store.activateRepository(null);
    store.activateRepository("");
    expect(publishes).toBe(1);
    stop();
  });

  it("adopts the backend canonical bucket when an append notification uses a symlink spelling", async () => {
    const canonical = "/real/repository";
    const alias = "/linked/repository";
    let exposeEvent = false;
    const store = createHarnessStore({
      invoke: (async (cmd: string, args?: Record<string, unknown>) => {
        if (cmd === "cmd_catch_up") return caughtUp();
        if (cmd === "cmd_ledger_status") return recording(canonical);
        if (cmd === "cmd_ledger_tail") {
          const cursor = Number(args?.cursor ?? 0);
          return exposeEvent && cursor < 8
            ? [
                ledgerEvent(
                  canonical,
                  8,
                  "01C00000000000000000000008",
                  "canonical event",
                ),
              ]
            : [];
        }
        throw new Error(`unexpected ${cmd}`);
      }) as never,
    });

    await store.catchUp(canonical);
    exposeEvent = true;
    await store.syncLedger(alias);

    expect(get(store).actions.map((action) => action.label)).toEqual([
      "canonical event",
    ]);
    store.activateRepository(alias);
    expect(get(store).ledgerCursor).toBe(8);
    store.activateRepository(canonical);
    expect(get(store).ledgerCursor).toBe(8);
  });

  it("projects main and linked worktree addresses through one family bucket without duplicates", async () => {
    const main = "/repos/project";
    const linked = "/repos/project-worktrees/task";
    const row = {
      ...ledgerEvent(main, 12, "01F00000000000000000000012", "linked edit"),
      worktree_path: linked,
    };
    const tailCalls: Array<{ repoPath: string; cursor: number }> = [];
    const store = createHarnessStore({
      invoke: (async (cmd: string, args?: Record<string, unknown>) => {
        const repoPath = String(args?.repoPath ?? "");
        if (cmd === "cmd_catch_up") return caughtUp();
        if (cmd === "cmd_ledger_status") return recording(main);
        if (cmd === "cmd_ledger_tail") {
          const cursor = Number(args?.cursor ?? 0);
          tailCalls.push({ repoPath, cursor });
          return cursor < row.id ? [row] : [];
        }
        throw new Error(`unexpected ${cmd}`);
      }) as never,
    });

    await store.catchUp(linked);
    expect(get(store).actions.map((action) => action.label)).toEqual([
      "linked edit",
    ]);
    expect(get(store).ledgerCursor).toBe(12);

    // A main-checkout notification tails from the shared cursor, rather than
    // replaying the linked row into a second frontend bucket.
    await store.syncLedger(main);
    expect(get(store).actions.map((action) => action.label)).toEqual([
      "linked edit",
    ]);
    expect(tailCalls).toContainEqual({ repoPath: main, cursor: 12 });

    store.activateRepository(linked);
    expect(get(store).actions).toHaveLength(1);
    store.activateRepository(main);
    expect(get(store).actions).toHaveLength(1);
  });

  it("does not let an older alias sync invalidate a newer canonical sync", async () => {
    const canonical = "/real/repository";
    const alias = "/linked/repository";
    const aliasStatus = deferred<LedgerStatus>();
    const canonicalStatus = deferred<LedgerStatus>();
    const newestTail = deferred<LedgerEvent[]>();
    let tailCalls = 0;
    const store = createHarnessStore({
      invoke: (async (cmd: string, args?: Record<string, unknown>) => {
        const repoPath = String(args?.repoPath ?? "");
        if (cmd === "cmd_ledger_status") {
          return repoPath === alias
            ? aliasStatus.promise
            : canonicalStatus.promise;
        }
        if (cmd === "cmd_ledger_tail") {
          tailCalls += 1;
          return tailCalls === 1 ? newestTail.promise : [];
        }
        throw new Error(`unexpected ${cmd}`);
      }) as never,
    });
    store.activateRepository(canonical);

    const olderAlias = store.syncLedger(alias);
    const newerCanonical = store.syncLedger(canonical);
    canonicalStatus.resolve(recording(canonical));
    await Promise.resolve();
    aliasStatus.resolve(recording(canonical));
    await Promise.resolve();
    newestTail.resolve([
      ledgerEvent(canonical, 9, "01C00000000000000000000009", "newest event"),
    ]);
    await Promise.all([olderAlias, newerCanonical]);

    expect(tailCalls).toBe(1);
    expect(get(store).ledgerCursor).toBe(9);
    expect(get(store).actions.map((action) => action.label)).toEqual([
      "newest event",
    ]);
  });

  it("retains catch-up metadata when a concurrent sync canonicalizes its repository alias", async () => {
    const canonical = "/real/repository";
    const alias = "/linked/repository";
    const catchUpResponse = deferred<CatchUp>();
    const store = createHarnessStore({
      invoke: (async (cmd: string) => {
        if (cmd === "cmd_catch_up") return catchUpResponse.promise;
        if (cmd === "cmd_ledger_status") return recording(canonical);
        if (cmd === "cmd_ledger_tail") return [];
        throw new Error(`unexpected ${cmd}`);
      }) as never,
    });

    const catchingUp = store.catchUp(alias);
    await store.syncLedger(alias);
    catchUpResponse.resolve(caughtUp(11));
    await catchingUp;

    expect(get(store).catchUp?.recorded).toBe(11);
    store.activateRepository(canonical);
    expect(get(store).catchUp?.recorded).toBe(11);
    store.activateRepository(alias);
    expect(get(store).catchUp?.recorded).toBe(11);
  });

  it("keeps the newest catch-up when canonical and alias runs merge", async () => {
    const canonical = "/real/repository";
    const alias = "/linked/repository";
    const pending = new Map<string, ReturnType<typeof deferred<CatchUp>>>();
    const store = createHarnessStore({
      invoke: (async (cmd: string, args?: Record<string, unknown>) => {
        const repoPath = String(args?.repoPath ?? "");
        if (cmd === "cmd_catch_up") {
          const response = deferred<CatchUp>();
          pending.set(repoPath, response);
          return response.promise;
        }
        if (cmd === "cmd_ledger_status") return recording(canonical);
        if (cmd === "cmd_ledger_tail") return [];
        throw new Error(`unexpected ${cmd}`);
      }) as never,
    });

    const olderCanonical = store.catchUp(canonical);
    const newerAlias = store.catchUp(alias);
    pending.get(alias)!.resolve(caughtUp(22));
    await newerAlias;
    pending.get(canonical)!.resolve(caughtUp(11));
    await olderCanonical;

    expect(get(store).catchUp?.recorded).toBe(22);
    store.activateRepository(canonical);
    expect(get(store).catchUp?.recorded).toBe(22);
  });

  it("files a late ephemeral action under the repository that initiated it", () => {
    const store = createHarnessStore({ invoke: ledgerInvoke(new Map()) });
    store.activateRepository(repoB);

    store.recordAction({
      repoPath: repoA,
      kind: "commit",
      label: "late A mutation",
      ok: true,
    });

    expect(get(store).actions).toEqual([]);
    store.activateRepository(repoA);
    expect(get(store).actions.map((action) => action.label)).toEqual([
      "late A mutation",
    ]);
  });

  it("keeps a late A verdict out of B while retaining it for A", () => {
    const store = createHarnessStore({ invoke: ledgerInvoke(new Map()) });
    const verdictA = verdict({ target: "A first" });
    const verdictB = verdict({ target: "B current" });
    const lateVerdictA = verdict({ target: "A late" });

    store.activateRepository(repoA);
    store.recordVerdict(verdictA, repoA);
    store.activateRepository(repoB);
    store.recordVerdict(verdictB, repoB);
    store.recordVerdict(lateVerdictA, repoA);

    expect(get(store).lastVerdict?.target).toBe("B current");
    store.activateRepository(repoA);
    expect(get(store).lastVerdict?.target).toBe("A late");
  });

  it("refuses a backend row whose stored repository identity crosses buckets", async () => {
    const ledgers = new Map([
      [
        repoA,
        [ledgerEvent(repoB, 9, "01B00000000000000000000009", "wrong repo")],
      ],
    ]);
    const store = createHarnessStore({ invoke: ledgerInvoke(ledgers) });

    await store.catchUp(repoA);

    expect(get(store).actions).toEqual([]);
    expect(get(store).ledgerCursor).toBe(9);
    expect(get(store).ledger?.recording).toBe(false);
    expect(get(store).ledger?.error_code).toBe("repository_mismatch");
  });
});

describe("policy verdict rendering", () => {
  it("never labels an unchecked action the same as an allowed one", () => {
    const allowed = verdict({ status: "allowed" });
    const unchecked = verdict({
      status: "unchecked",
      checked: false,
      detail: "no `manvi` binary on PATH",
      detail_code: "not_installed",
    });

    expect(verdictLabel(allowed)).not.toBe(verdictLabel(unchecked));
    expect(verdictLabel(unchecked)).toContain("not checked");
    expect(verdictDetail(unchecked)).toContain("no `manvi` binary");
  });

  it("distinguishes a demoted allow from a clean one", () => {
    const demoted = verdict({
      status: "demoted",
      rule: "command.not_allowed",
      severity: "soft",
      demoted: "serve.posture=host: allowlist not enforced",
    });
    expect(verdictLabel(demoted)).not.toBe(
      verdictLabel(verdict({ status: "allowed" })),
    );
    expect(verdictDetail(demoted)).toContain("allowlist not enforced");
  });

  it("names the rule that blocked an action", () => {
    const blocked = verdict({
      status: "blocked",
      rule: "command.force_push",
      severity: "hard",
      reason: "Force pushes are not allowed.",
    });
    expect(verdictLabel(blocked)).toContain("blocked");
    expect(verdictDetail(blocked)).toBe(
      "command.force_push: Force pushes are not allowed.",
    );
  });
});

describe("AI endpoint consent", () => {
  const unconfirmed = () =>
    new IpcError(
      "ai_endpoint_unconfirmed",
      "Confirm where to send this: Ollama on 127.0.0.1:11434 serving gemma. Nothing has been sent.",
      {
        base_url: "http://127.0.0.1:11434/v1",
        model: "gemma",
        runtime: "Ollama",
        host: "127.0.0.1",
        port: 11434,
        label: "Ollama on 127.0.0.1:11434",
      },
    );

  /** A backend that refuses to send until it is given a selection. */
  function backend() {
    const sends: Array<Record<string, unknown>> = [];
    const invokeFn = (async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_ai_status") return { ready: true };
      if (cmd !== "cmd_ai_generate_commit_message")
        throw new Error(`unexpected ${cmd}`);
      if (!args?.baseUrl) throw unconfirmed();
      sends.push(args);
      return { text: "feat: x" };
    }) as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
    return { invokeFn, sends };
  }

  it("asks with the runtime and port, and sends nothing until the user says yes", async () => {
    const { invokeFn, sends } = backend();
    const asked: Array<{ title: string; message?: string }> = [];
    const answer = deferred<boolean>();
    const store = createHarnessStore({
      invoke: invokeFn,
      confirm: (options) => {
        asked.push(options);
        return answer.promise;
      },
    });

    const pending = store.generateCommitMessage("/repo");
    await vi.waitFor(() => expect(asked).toHaveLength(1));
    expect(asked[0].message).toContain("Ollama on 127.0.0.1:11434");
    expect(asked[0].message).toContain("Nothing has been sent yet");
    expect(sends).toEqual([]);
    expect(get(store).preferred).toBeNull();

    answer.resolve(true);
    await expect(pending).resolves.toEqual({ text: "feat: x" });
    expect(sends).toEqual([
      {
        repoPath: "/repo",
        baseUrl: "http://127.0.0.1:11434/v1",
        model: "gemma",
      },
    ]);
    // Persisted through the preferred-selection path, so the next call asks nothing.
    expect(get(store).preferred).toEqual({
      base_url: "http://127.0.0.1:11434/v1",
      model: "gemma",
    });
    await store.generateCommitMessage("/repo");
    expect(asked).toHaveLength(1);
    expect(sends).toHaveLength(2);
  });

  it("declining sends nothing and keeps nothing", async () => {
    const { invokeFn, sends } = backend();
    const store = createHarnessStore({
      invoke: invokeFn,
      confirm: async () => false,
    });
    await expect(store.generateCommitMessage("/repo")).rejects.toMatchObject({
      kind: "ai_endpoint_unconfirmed",
    });
    expect(sends).toEqual([]);
    expect(get(store).preferred).toBeNull();
  });

  it("reads only the typed kind, never a look-alike message", () => {
    expect(unconfirmedEndpoint(unconfirmed())?.label).toBe(
      "Ollama on 127.0.0.1:11434",
    );
    expect(
      unconfirmedEndpoint(new Error("Confirm where to send this: x")),
    ).toBeNull();
    const detail = { base_url: "u", model: "m", label: "l" };
    expect(
      unconfirmedEndpoint(new IpcError("unclassified", "m", detail)),
    ).toBeNull();
    expect(
      unconfirmedEndpoint(
        new IpcError("ai_endpoint_unconfirmed", "m", {
          ...detail,
          base_url: "",
        }),
      ),
    ).toBeNull();
  });
});

describe("AI endpoint consent, shared and stale", () => {
  const detail = (extra: Record<string, unknown> = {}) => ({
    base_url: "http://127.0.0.1:8080/v1",
    model: "m",
    runtime: "llama.cpp",
    host: "127.0.0.1",
    port: 8080,
    label: "llama.cpp on 127.0.0.1:8080",
    ...extra,
  });

  it("concurrent refused actions share one dialog and all send after one yes", async () => {
    const sends: Array<Record<string, unknown>> = [];
    const invokeFn = (async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_ai_status") return { ready: true };
      if (!args?.baseUrl)
        throw new IpcError("ai_endpoint_unconfirmed", "confirm", detail());
      sends.push(args);
      return { text: "ok" };
    }) as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
    const answer = deferred<boolean>();
    let asked = 0;
    const store = createHarnessStore({
      invoke: invokeFn,
      confirm: () => {
        asked += 1;
        return answer.promise;
      },
    });
    const a = store.generateCommitMessage("/a");
    const b = store.suggestBranchName("/b");
    await vi.waitFor(() => expect(asked).toBe(1));
    answer.resolve(true);
    await Promise.all([a, b]);
    expect(asked).toBe(1);
    expect(sends).toHaveLength(2);
  });

  it("a stale selection is dropped without a prompt about a server that is gone", async () => {
    const invokeFn = (async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_ai_status") return { ready: true };
      if (args?.baseUrl)
        throw new IpcError(
          "ai_endpoint_unconfirmed",
          "stale",
          detail({ stale: true }),
        );
      return { text: "ok" };
    }) as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
    let asked = 0;
    const store = createHarnessStore({
      invoke: invokeFn,
      confirm: async () => {
        asked += 1;
        return true;
      },
    });
    await store.selectModel({
      base_url: "http://127.0.0.1:8080/v1",
      model: "old",
    });
    await expect(store.generateCommitMessage("/repo")).rejects.toMatchObject({
      kind: "ai_endpoint_unconfirmed",
    });
    expect(asked).toBe(0);
    expect(get(store).preferred).toBeNull();
  });

  it("promptSafe strips controls, bidi and zero-width characters and bounds the length", () => {
    expect(promptSafe("a\nb‮c​d⁦e\u0000f")).toBe("a bcde f");
    const long = promptSafe("m".repeat(1_000_000));
    expect(Array.from(long)).toHaveLength(121);
    expect(long.endsWith("…")).toBe(true);
  });

  it("catchUp omits force by default and forwards force=true on manual refresh", async () => {
    const calls: Array<{ repoPath: unknown; force: unknown }> = [];
    const store = createHarnessStore({
      invoke: (async (cmd: string, args?: Record<string, unknown>) => {
        if (cmd === "cmd_catch_up") {
          calls.push({ repoPath: args?.repoPath, force: args?.force });
          return caughtUp();
        }
        if (cmd === "cmd_ledger_status") {
          return recording(String(args?.repoPath ?? ""));
        }
        if (cmd === "cmd_ledger_tail") return [];
        throw new Error(`unexpected ${cmd}`);
      }) as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>,
    });

    await store.catchUp("/repos/alpha");
    await store.catchUp("/repos/alpha", { force: true });

    expect(calls).toEqual([
      { repoPath: "/repos/alpha", force: undefined },
      { repoPath: "/repos/alpha", force: true },
    ]);
  });
});

describe("governance summary and centralized grant polling", () => {
  const NOW = Date.parse("2026-12-09T12:00:00Z");

  function makeGrant(over: Partial<Grant> = {}): Grant {
    return {
      id: "g-1",
      grantor: { authority: "human", id: "op" },
      reason: "urgent hotfix",
      scope: { task_id: "t-1", rules: ["plan-scope"], paths: ["src/a.ts"], once: false },
      issued_at: "2026-12-09T11:00:00Z",
      expires_at: "2026-12-09T13:00:00Z",
      consumed: false,
      ...over,
    };
  }

  function makeHarness(posture: string): HarnessStatus {
    return {
      available: true,
      binary: "/usr/local/bin/manvi",
      protocol: 1,
      posture,
      ops: ["policy.check"],
      error: "",
      error_code: "",
    };
  }

  it("reports strict when posture is strict/devcouncil with clean verdict and no active grants", () => {
    for (const posture of ["strict", "devcouncil"]) {
      const summary = deriveGovernanceSummary({
        harness: makeHarness(posture),
        lastVerdict: verdict({ status: "allowed" }),
        grants: { available: true, path: "/repo/.devcouncil/grants.jsonl", grants: [], error: "" },
        grantsLoadError: null,
        grantClock: NOW,
      });
      expect(summary.strict).toBe(true);
      expect(summary.hasWarning).toBe(false);
      expect(summary.reasons).toEqual([]);
      expect(summary.summary).toBe("");
      expect(summary.postureBadge).toBe("Strict");
      expect(summary.tone).toBe("ok");
      expect(summary.activeGrantCount).toBe(0);
      expect(summary.refusedLedgerError).toBeNull();
    }
  });

  it("reports non-strict with human-readable reasons for relaxed postures (host, dev, yolo)", () => {
    const host = deriveGovernanceSummary({
      harness: makeHarness("host"),
      lastVerdict: verdict({ status: "allowed" }),
      grants: null,
      grantsLoadError: null,
      grantClock: NOW,
    });
    expect(host.strict).toBe(false);
    expect(host.hasWarning).toBe(true);
    expect(host.postureBadge).toBe("Host");
    expect(host.tone).toBe("warn");
    expect(host.summary).toContain("host checks");

    const yolo = deriveGovernanceSummary({
      harness: makeHarness("yolo"),
      lastVerdict: verdict({ status: "allowed" }),
      grants: null,
      grantsLoadError: null,
      grantClock: NOW,
    });
    expect(yolo.strict).toBe(false);
    expect(yolo.postureBadge).toBe("YOLO");
    expect(yolo.tone).toBe("danger");
    expect(yolo.summary).toContain("yolo checks");
  });

  it("never renders degraded, demoted, active-grant, or refused-ledger runs as strict", () => {
    const degraded = deriveGovernanceSummary({
      harness: makeHarness("strict"),
      lastVerdict: verdict({ status: "degraded", degraded: ["secrets-scan", "git-hooks"] }),
      grants: null,
      grantsLoadError: null,
      grantClock: NOW,
    });
    expect(degraded.strict).toBe(false);
    expect(degraded.degradedChecks).toEqual(["secrets-scan", "git-hooks"]);
    expect(degraded.summary).toContain("2 checks couldn't run");

    const demoted = deriveGovernanceSummary({
      harness: makeHarness("strict"),
      lastVerdict: verdict({ status: "demoted", demoted: "no active task" }),
      grants: null,
      grantsLoadError: null,
      grantClock: NOW,
    });
    expect(demoted.strict).toBe(false);
    expect(demoted.demoted).toBe("no active task");
    expect(demoted.summary).toContain("demoted: no active task");

    const withGrant = deriveGovernanceSummary({
      harness: makeHarness("strict"),
      lastVerdict: verdict({ status: "allowed" }),
      grants: {
        available: true,
        path: "/repo/.devcouncil/grants.jsonl",
        grants: [
          makeGrant({ id: "active-1" }),
          makeGrant({ id: "expired-1", expires_at: "2026-12-09T11:30:00Z" }),
          makeGrant({ id: "used-1", consumed: true }),
        ],
        error: "",
      },
      grantsLoadError: null,
      grantClock: NOW,
    });
    expect(withGrant.strict).toBe(false);
    expect(withGrant.activeGrantCount).toBe(1);
    expect(withGrant.totalGrantCount).toBe(3);
    expect(withGrant.summary).toContain("1 active override");

    const refused = deriveGovernanceSummary({
      harness: makeHarness("strict"),
      lastVerdict: verdict({ status: "allowed" }),
      grants: {
        available: true,
        path: "/repo/.devcouncil/grants.jsonl",
        grants: [],
        error: "line 3: invalid signature",
      },
      grantsLoadError: null,
      grantClock: NOW,
    });
    expect(refused.strict).toBe(false);
    expect(refused.refusedLedgerError).toBe("line 3: invalid signature");
    expect(refused.summary).toContain("grant ledger has refused entries");
  });

  it("rejects stale repo A grant responses after switching to repo B and polls only the active repo", async () => {
    vi.useFakeTimers();
    try {
      const repoA = "/work/repo-a";
      const repoB = "/work/repo-b";
      const pendingA = deferred<GrantView>();
      const pendingB = deferred<GrantView>();
      const grantCalls: string[] = [];

      const store = createHarnessStore({
        now: () => NOW,
        grantScheduler: {
          setInterval: (cb, ms) => globalThis.setInterval(cb, ms),
          clearInterval: (h) => globalThis.clearInterval(h as ReturnType<typeof globalThis.setInterval>),
        },
        invoke: (async (cmd: string, args?: Record<string, unknown>) => {
          if (cmd !== "cmd_grants_view") throw new Error(`unexpected ${cmd}`);
          const repo = String(args?.repoPath ?? "");
          grantCalls.push(repo);
          if (repo === repoA && grantCalls.filter((r) => r === repoA).length === 1) {
            return pendingA.promise;
          }
          if (repo === repoB && grantCalls.filter((r) => r === repoB).length === 1) {
            return pendingB.promise;
          }
          return { available: true, path: `${repo}/.devcouncil/grants.jsonl`, grants: [], error: "" };
        }) as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>,
      });

      store.activateRepository(repoA);
      expect(get(store).grantsLoading).toBe(true);
      expect(get(store).grants).toBeNull();

      // Switch to repo B before repo A responds.
      store.activateRepository(repoB);
      expect(get(store).grantsLoading).toBe(true);
      expect(get(store).grants).toBeNull();

      // Late response from repo A must NOT leak into repo B's projection.
      pendingA.resolve({
        available: true,
        path: `${repoA}/.devcouncil/grants.jsonl`,
        grants: [makeGrant({ id: "a-only" })],
        error: "",
      });
      await Promise.resolve();
      expect(get(store).grants).toBeNull();

      // Repo B resolves cleanly.
      pendingB.resolve({
        available: true,
        path: `${repoB}/.devcouncil/grants.jsonl`,
        grants: [makeGrant({ id: "b-only" })],
        error: "",
      });
      await vi.waitFor(() => expect(get(store).grants?.grants[0]?.id).toBe("b-only"));
      expect(get(store).grantsLoading).toBe(false);

      // Polling ticks every 10s for repo B only.
      const beforeTicks = grantCalls.length;
      vi.advanceTimersByTime(10_000);
      await vi.waitFor(() => expect(grantCalls.length).toBe(beforeTicks + 1));
      expect(grantCalls.at(-1)).toBe(repoB);

      // Deactivating stops polling.
      store.activateRepository(null);
      const afterDeactivate = grantCalls.length;
      vi.advanceTimersByTime(30_000);
      expect(grantCalls.length).toBe(afterDeactivate);

      store.disposeGrantsTimer();
    } finally {
      vi.useRealTimers();
    }
  });
});
