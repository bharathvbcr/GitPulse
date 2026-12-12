import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import * as platform from "../platform";
import * as sessionLedger from "../terminal/sessionLedger";
import type { SessionLedgerOffer } from "../terminal/sessionLedger";
import type { TerminalIncident } from "../terminal/incident";
import {
  dismissTerminalLedgerRow,
  loadTerminalIncidents,
  refreshTerminalIncidents,
  reopenAllTerminalLedgerOffers,
  reopenTerminalLedgerOffer,
  resetTerminalIncidentsForTests,
  setTerminalIncidentsForTest,
  subscribeTerminalIncidents,
  terminalIncidentsStore,
  watchTerminalIncidents,
} from "./terminalIncidents";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
vi.mock("../platform", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../platform")>();
  return { ...actual, isTauri: vi.fn(() => true) };
});
vi.mock("../terminal/sessionLedger", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../terminal/sessionLedger")>();
  return {
    ...actual,
    subscribeSessionLedger: vi.fn(() => vi.fn()),
    reopenSessionLedgerOffer: vi.fn(),
    reopenAllSessionLedgerOffers: vi.fn(),
    dismissSessionLedgerRow: vi.fn(),
  };
});

const rawIncident = (id: string, at_ms = 1_000_000): TerminalIncident => ({
  id,
  signal: "SIGKILL",
  at_ms,
  session_ids: ["term-1"],
  sender: { pid: 4242, name: "pkill" },
  sender_note: "",
});

const sampleOffer = (row_id = "row-1"): SessionLedgerOffer => ({
  row_id,
  terminal_id: "term-1",
  launcher: "claude",
  native_id: "native-1",
  repo_path: "/work/repo",
  start_dir: null,
  cwd: "/work/repo",
  mode: "edit",
  started_at: 1000,
  ended_at: 2000,
  end_state: "exited_signal",
  signal: "SIGKILL",
  resumable: true,
  reason: null,
  last_error: null,
});

afterEach(() => {
  resetTerminalIncidentsForTests();
  vi.mocked(platform.isTauri).mockReturnValue(true);
  vi.mocked(invoke).mockReset();
  vi.mocked(listen).mockReset();
  vi.mocked(sessionLedger.subscribeSessionLedger).mockReset().mockReturnValue(vi.fn());
  vi.mocked(sessionLedger.reopenSessionLedgerOffer).mockReset();
  vi.mocked(sessionLedger.reopenAllSessionLedgerOffers).mockReset();
  vi.mocked(sessionLedger.dismissSessionLedgerRow).mockReset();
});

describe("terminalIncidents store and actions", () => {
  it("loads recorded incidents and drops malformed rows", async () => {
    vi.mocked(invoke).mockResolvedValueOnce([
      rawIncident("inc-1", 500),
      { bogus: true },
      rawIncident("inc-2", 900),
    ]);
    const rows = await loadTerminalIncidents();
    expect(invoke).toHaveBeenCalledWith("cmd_terminal_incidents");
    expect(rows.map((r) => r.id)).toEqual(["inc-1", "inc-2"]);
  });

  it("watchTerminalIncidents is a no-op outside Tauri and forwards valid events in Tauri", async () => {
    vi.mocked(platform.isTauri).mockReturnValueOnce(false);
    const onIncident = vi.fn();
    const stopNonTauri = await watchTerminalIncidents(onIncident);
    stopNonTauri();
    expect(listen).not.toHaveBeenCalled();

    let handler: ((event: { payload: unknown }) => void) | null = null;
    const unlisten = vi.fn();
    vi.mocked(listen).mockImplementationOnce(async (_ev, cb) => {
      handler = cb as (event: { payload: unknown }) => void;
      return unlisten;
    });

    const stop = await watchTerminalIncidents(onIncident);
    handler!({ payload: { invalid: true } });
    expect(onIncident).not.toHaveBeenCalled();
    const inc = rawIncident("live-1", 2000);
    handler!({ payload: inc });
    expect(onIncident).toHaveBeenCalledWith(inc);
    stop();
    expect(unlisten).toHaveBeenCalledTimes(1);
  });

  it("refreshTerminalIncidents handles non-Tauri, success, and error paths", async () => {
    vi.mocked(platform.isTauri).mockReturnValueOnce(false);
    const nonTauri = await refreshTerminalIncidents();
    expect(nonTauri).toEqual([]);
    expect(get(terminalIncidentsStore).loaded).toBe(true);

    setTerminalIncidentsForTest({ incidents: [rawIncident("old", 100)], loadError: "stale" });
    vi.mocked(invoke).mockResolvedValueOnce([rawIncident("new", 500)]);
    const merged = await refreshTerminalIncidents();
    expect(merged.map((i) => i.id)).toEqual(["new", "old"]);
    expect(get(terminalIncidentsStore).loadError).toBeNull();

    vi.mocked(invoke).mockRejectedValueOnce(new Error("ipc timeout"));
    const afterErr = await refreshTerminalIncidents();
    expect(afterErr.map((i) => i.id)).toEqual(["new", "old"]);
    expect(get(terminalIncidentsStore).loadError).toContain("ipc timeout");
  });

  it("subscribeTerminalIncidents handles non-Tauri mode and ref-counting", () => {
    vi.mocked(platform.isTauri).mockReturnValue(false);
    const unsubLedger = vi.fn();
    vi.mocked(sessionLedger.subscribeSessionLedger).mockReturnValueOnce(unsubLedger);

    const stop1 = subscribeTerminalIncidents();
    const stop2 = subscribeTerminalIncidents();
    expect(sessionLedger.subscribeSessionLedger).toHaveBeenCalledTimes(1);
    expect(get(terminalIncidentsStore).loaded).toBe(true);

    stop1();
    stop1(); // idempotent second call
    expect(unsubLedger).not.toHaveBeenCalled();

    stop2();
    expect(unsubLedger).toHaveBeenCalledTimes(1);
  });

  it("subscribeTerminalIncidents wires live events, initial read, and stale-epoch cleanup", async () => {
    let eventHandler: ((event: { payload: unknown }) => void) | null = null;
    const unlisten = vi.fn();
    vi.mocked(listen).mockImplementationOnce(async (_ev, cb) => {
      eventHandler = cb as (event: { payload: unknown }) => void;
      return unlisten;
    });
    let resolveLoad!: (rows: unknown[]) => void;
    vi.mocked(invoke).mockImplementationOnce(
      () => new Promise<unknown[]>((resolve) => { resolveLoad = resolve; }),
    );

    const stop = subscribeTerminalIncidents();
    await vi.waitFor(() => expect(eventHandler).not.toBeNull());

    // Live incident arrives while initial load is in flight and survives it.
    eventHandler!({ payload: rawIncident("live-first", 2000) });
    expect(get(terminalIncidentsStore).incidents.map((i) => i.id)).toEqual(["live-first"]);

    resolveLoad([rawIncident("disk-older", 1000)]);
    await vi.waitFor(() => expect(get(terminalIncidentsStore).loaded).toBe(true));
    expect(get(terminalIncidentsStore).incidents.map((i) => i.id)).toEqual(["live-first", "disk-older"]);

    stop();
    expect(unlisten).toHaveBeenCalledTimes(1);

    // Late event after unsubscribe is ignored (epoch mismatch).
    eventHandler!({ payload: rawIncident("late", 3000) });
    expect(get(terminalIncidentsStore).incidents.map((i) => i.id)).toEqual(["live-first", "disk-older"]);
  });

  it("subscribeTerminalIncidents records watch and load failures and cleans up late listeners", async () => {
    // Watch rejects + load rejects.
    vi.mocked(listen).mockRejectedValueOnce(new Error("watch denied"));
    vi.mocked(invoke).mockRejectedValueOnce(new Error("read failed"));

    const stopErr = subscribeTerminalIncidents();
    await vi.waitFor(() => expect(get(terminalIncidentsStore).loaded).toBe(true));
    expect(get(terminalIncidentsStore).loadError).toBeTruthy();
    stopErr();

    // Unsubscribe before watch/load settle -> late unlisten is invoked immediately and stale results are dropped.
    resetTerminalIncidentsForTests();
    let resolveWatch!: (fn: () => void) => void;
    let resolveLoad!: (rows: unknown[]) => void;
    vi.mocked(listen).mockImplementationOnce(
      () => new Promise<() => void>((resolve) => { resolveWatch = resolve; }),
    );
    vi.mocked(invoke).mockImplementationOnce(
      () => new Promise<unknown[]>((resolve) => { resolveLoad = resolve; }),
    );

    const stopEarly = subscribeTerminalIncidents();
    stopEarly();

    const lateUnlisten = vi.fn();
    resolveWatch(lateUnlisten);
    resolveLoad([rawIncident("dropped", 500)]);
    await vi.waitFor(() => expect(lateUnlisten).toHaveBeenCalledTimes(1));
    expect(get(terminalIncidentsStore).incidents).toEqual([]);
    expect(get(terminalIncidentsStore).loaded).toBe(false);

    // Late rejections after unsubscribe are also ignored.
    let rejectWatch!: (err: Error) => void;
    let rejectLoad!: (err: Error) => void;
    vi.mocked(listen).mockImplementationOnce(
      () => new Promise<() => void>((_res, rej) => { rejectWatch = rej; }),
    );
    vi.mocked(invoke).mockImplementationOnce(
      () => new Promise<unknown[]>((_res, rej) => { rejectLoad = rej; }),
    );
    const stopEarlyErr = subscribeTerminalIncidents();
    stopEarlyErr();
    rejectWatch(new Error("late watch"));
    rejectLoad(new Error("late load"));
    await Promise.resolve();
    await Promise.resolve();
    expect(get(terminalIncidentsStore).loadError).toBeNull();
  });

  it("reopenTerminalLedgerOffer tracks in-flight state, records errors, and clears on success", async () => {
    const offer = sampleOffer("row-a");
    vi.mocked(sessionLedger.reopenSessionLedgerOffer).mockResolvedValueOnce({
      reopened: false,
      offer,
      error: "cwd missing",
    });

    const failRes = await reopenTerminalLedgerOffer(offer);
    expect(failRes.reopened).toBe(false);
    expect(get(terminalIncidentsStore).reopeningRowId).toBeNull();
    expect(get(terminalIncidentsStore).ledgerRowErrors["row-a"]).toBe("cwd missing");

    vi.mocked(sessionLedger.reopenSessionLedgerOffer).mockResolvedValueOnce({
      reopened: true,
      offer,
      error: null,
    });
    const okRes = await reopenTerminalLedgerOffer(offer);
    expect(okRes.reopened).toBe(true);
    expect(get(terminalIncidentsStore).ledgerRowErrors["row-a"]).toBeUndefined();
  });

  it("reopenAllTerminalLedgerOffers handles re-entrancy, success, single/multi failure, and exceptions", async () => {
    const offer1 = sampleOffer("row-1");
    const offer2 = sampleOffer("row-2");

    // Re-entrancy guard when already reopening.
    setTerminalIncidentsForTest({ reopeningAll: true });
    expect(await reopenAllTerminalLedgerOffers([offer1])).toEqual({
      reopened: 0,
      failed: 0,
      skipped: 0,
      results: [],
    });
    setTerminalIncidentsForTest({ reopeningAll: false, ledgerRowErrors: { "row-1": "old err" } });

    // Full success clears row error and reopenAllError.
    vi.mocked(sessionLedger.reopenAllSessionLedgerOffers).mockResolvedValueOnce({
      reopened: 1,
      failed: 0,
      skipped: 0,
      results: [{ reopened: true, offer: offer1, error: null }],
    });
    await reopenAllTerminalLedgerOffers([offer1]);
    expect(get(terminalIncidentsStore).reopeningAll).toBe(false);
    expect(get(terminalIncidentsStore).reopenAllError).toBeNull();
    expect(get(terminalIncidentsStore).ledgerRowErrors["row-1"]).toBeUndefined();

    // Single failure surfaces first error directly.
    vi.mocked(sessionLedger.reopenAllSessionLedgerOffers).mockResolvedValueOnce({
      reopened: 0,
      failed: 1,
      skipped: 0,
      results: [{ reopened: false, offer: offer1, error: "worktree gone" }],
    });
    await reopenAllTerminalLedgerOffers();
    expect(get(terminalIncidentsStore).reopenAllError).toBe("worktree gone");
    expect(get(terminalIncidentsStore).ledgerRowErrors["row-1"]).toBe("worktree gone");

    // Multiple failures summarize count and first error.
    vi.mocked(sessionLedger.reopenAllSessionLedgerOffers).mockResolvedValueOnce({
      reopened: 0,
      failed: 2,
      skipped: 0,
      results: [
        { reopened: false, offer: offer1, error: "err 1" },
        { reopened: false, offer: offer2, error: "err 2" },
      ],
    });
    await reopenAllTerminalLedgerOffers([offer1, offer2]);
    expect(get(terminalIncidentsStore).reopenAllError).toBe("Couldn't reopen 2 sessions: err 1");

    // Thrown exception is caught and surfaced in reopenAllError.
    vi.mocked(sessionLedger.reopenAllSessionLedgerOffers).mockRejectedValueOnce(new Error("boom"));
    const caught = await reopenAllTerminalLedgerOffers([offer1]);
    expect(caught.failed).toBe(1);
    expect(get(terminalIncidentsStore).reopeningAll).toBe(false);
    expect(get(terminalIncidentsStore).reopenAllError).toContain("boom");
  });

  it("dismissTerminalLedgerRow clears existing errors and records dismissal failures", async () => {
    setTerminalIncidentsForTest({ ledgerRowErrors: { "row-x": "prior error" } });
    vi.mocked(sessionLedger.dismissSessionLedgerRow).mockResolvedValueOnce({
      offers: [],
      reopenable_count: 0,
      unreadable_count: 0,
    });
    await dismissTerminalLedgerRow("row-x");
    expect(get(terminalIncidentsStore).ledgerRowErrors["row-x"]).toBeUndefined();

    // Dismissing a row without a prior error that fails records the failure message.
    vi.mocked(sessionLedger.dismissSessionLedgerRow).mockRejectedValueOnce(new Error("disk locked"));
    await dismissTerminalLedgerRow("row-y");
    expect(get(terminalIncidentsStore).ledgerRowErrors["row-y"]).toContain("disk locked");
  });
});
