// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { toastStore } from "./toastStore";
import { diagnostics } from "../diagnostics/diagnostics";
import { hostLoadStatusFixture } from "../../../harness/hostLoadFixture";
import { installWallpaperMotion, PULSE_EXPIRY_MS, wallpaperMotionState, type MotionSources } from "../ui/appearance/wallpaperMotion";
import {
  admitAnyway,
  DEFAULT_IDLE,
  DEFAULT_LEASES,
  DEFAULT_THRESHOLDS,
  thresholdsAreDefault,
  ensureHostLoadSettings,
  fetchHostLoadHistory,
  hostLoadSettings,
  DEFAULT_HOST_LOAD_SETTINGS,
  updateHostLoadSettings,
  HOST_LOAD_PULSE_EVENT,
  PROFILE_RETRY_BASE_MS,
  PROFILE_RETRY_CAP_MS,
  hostLoadPulse,
  hostLoadTicks,
  hostLoadHistory,
  hostPressure,
  loadIdleReport,
  loadLeaseStatus,
  parkSession,
  pulseOf,
  hostRoomOf,
  hostMetricsOf,
  MAX_HOST_LOAD_HISTORY,
  publishHostLoadPulseForTests,
  refreshHostLoad,
  resetHostLoadForTests,
  retainHostLoadHistory,
  resourceProfile,
  saveHostLoadSettings,
  startHostLoad,
  terminateOrphan,
  type HostLoadPulse,
  type HostLoadStatus,
  type ResourceProfile,
} from "./hostLoadStore";

let tauri = true;

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("../platform", () => ({ isTauri: () => tauri }));

const calmGovernor: HostLoadStatus["governor"] = {
  verdict: {
    admit: true,
    shed: { background: false, reactive: false, cause: null },
    reason: "healthy",
    tier: "clear",
    binding: null,
    sensor: "fresh",
    age_ms: 500,
    message: "memory pressure normal (kernel level 1)",
    warnings: [],
  },
  refusing_for_s: null,
  notice: false,
  largest_foreign: null,
  override_remaining_s: null,
};

const calmPulse: HostLoadPulse["governor"] = {
  admit: true,
  shed_background: false,
  shed_reactive: false,
  binding: null,
  refusing_for_s: null,
  notice: false,
  overridden: false,
  largest_foreign: null,
};

/**
 * The latest settings save. A save also rereads the status (the profile is part
 * of it), so the save is not always the last call made.
 */
function lastSave(): unknown[] | undefined {
  return vi
    .mocked(invoke)
    .mock.calls.filter(([cmd]) => cmd === "cmd_host_load_settings_save")
    .at(-1);
}

function status(over: Partial<HostLoadStatus> = {}): HostLoadStatus {
  return {
    platform: "governed",
    role: "writer",
    sensor: { state: "fresh", age_ms: 500, level: "warn", enabled: true, reason: null },
    pressure: "warn",
    governor: calmGovernor,
    profile: {
      tier: "roomy",
      basis: "memory",
      memory_bytes: 32 * 2 ** 30,
      logical_cores: 10,
      budgets: { gpu_contexts: 8, gpu_hide_grace_ms: 300_000, graph_cache_repositories: 6 },
    },
    snapshot_path: "/x/host-load.v1",
    writer: { pid: 1, start_us: 2, version: "1.5.0", path: "/a/gitpulse" },
    writer_is_self: true,
    snapshot: null,
    procs: null,
    tick: { ticks: 1, overruns: 0, missed: 0, last_us: 1, max_us: 1, cpu_ns: 1 },
    problems: [],
    previous_boot: null,
    ...over,
  };
}

beforeEach(() => {
  tauri = true;
  delete (globalThis as unknown as { window?: unknown }).window;
  vi.mocked(invoke).mockReset();
  vi.mocked(listen).mockClear();
  resetHostLoadForTests();
});

afterEach(() => {
  delete (globalThis as unknown as { window?: unknown }).window;
});

describe("hostLoadStore", () => {
  it("is unavailable until something has been read — never a guessed normal", () => {
    expect(get(hostPressure)).toBe("unavailable");
    expect(get(hostLoadPulse)).toBeNull();
  });

  it("listens for the sampler's pulse once and seeds it from the status", async () => {
    vi.mocked(invoke).mockResolvedValue(status());
    startHostLoad();
    startHostLoad();
    expect(listen).toHaveBeenCalledTimes(1);
    expect(vi.mocked(listen).mock.calls[0][0]).toBe(HOST_LOAD_PULSE_EVENT);
    await vi.waitFor(() => expect(get(hostPressure)).toBe("warn"));
    expect(invoke).toHaveBeenCalledWith("cmd_host_load_status");

    const handler = vi.mocked(listen).mock.calls[0][1] as (e: { payload: HostLoadPulse }) => void;
    let ticks = 0;
    let seeded = true;
    const stopTicks = hostLoadTicks.subscribe((value) => { if (value && !seeded) ticks += 1; });
    seeded = false;
    const critical = { payload: { ...pulseOf(status()), pressure: "critical", level: "critical" } };
    handler(critical as never);
    expect(get(hostPressure)).toBe("critical");
    // What counts pulses hears each delivered event, the same reading or not.
    handler(critical as never);
    expect(ticks).toBe(2);
    stopTicks();
  });

  it("rereads the status on a pulse when the startup read failed, so the profile is not left unknown", async () => {
    vi.mocked(invoke).mockRejectedValueOnce(new Error("backend not ready")).mockResolvedValue(status());
    startHostLoad();
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(listen).toHaveBeenCalledTimes(1));
    // Let the rejected startup read settle, as the two seconds before the first pulse do.
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(get(resourceProfile), "nothing has been read yet").toBeNull();
    // The sampler's first pulse comes a tick (two seconds) after start-up.
    vi.useFakeTimers({ toFake: ["Date"] });
    try {
      vi.setSystemTime(Date.now() + PROFILE_RETRY_BASE_MS);

      const handler = vi.mocked(listen).mock.calls[0][1] as (e: { payload: HostLoadPulse }) => void;
      handler({ payload: pulseOf(status()) } as never);
      await vi.waitFor(() => expect(get(resourceProfile)?.tier).toBe("roomy"));
      expect(invoke).toHaveBeenCalledTimes(2);

      // Once a status is held, pulses do not each cost a read.
      handler({ payload: pulseOf(status()) } as never);
      handler({ payload: pulseOf(status()) } as never);
      expect(invoke).toHaveBeenCalledTimes(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("derives the pulse from a status exactly as the backend does", () => {
    const stale = status({
      sensor: { state: "stale_old", age_ms: 400_000, level: "critical", enabled: true, reason: null },
      pressure: "unavailable",
    });
    expect(pulseOf(stale)).toEqual({
      state: "stale_old",
      pressure: "unavailable",
      level: "critical",
      age_ms: 400_000,
      enabled: true,
      compressor_thrash: false,
      role: "writer",
      governor: calmPulse,
      // No snapshot: the host-room readings are unknown, not assumed.
      power: null,
      thermal: null,
      load_per_core: null,
      cpu_pct: null,
      gpu_pct: null,
      mem_used_bytes: null,
      mem_total_bytes: null,
      swap_used_bytes: null,
      thermal_temp_c: null,
      disk_free_bytes: null,
      disk_total_bytes: null,
      disk_write_rate: null,
      disk_fill_rate: null,
    });
    expect(pulseOf(status({ sensor: { ...stale.sensor, enabled: null } })).enabled).toBe(false);
  });

  it("reads host room only from readings that exist, as sysload::room_of does", () => {
    const unread = { status: "unavailable" as const, value: "not_yet" as const };
    const host = {
      load: { status: "value" as const, value: [6, 4, 2] as [number, number, number] },
      cores: { status: "value" as const, value: { logical: 8, levels: 1, perf0: 8, perf1: 0 } },
      power: { status: "value" as const, value: "ac" as const },
      thermal: { status: "value" as const, value: "fair" as const },
    };
    const sample = (over: object) =>
      ({ pressure: unread, swap_used: unread, swap_total: unread, compressor: unread, compressed_bytes: unread, memsize: unread, open_files: unread, max_files: unread, free_disk: unread, ...host, ...over }) as never;
    expect(hostRoomOf(undefined)).toEqual({ power: null, thermal: null, load_per_core: null });
    expect(hostRoomOf(sample({}))).toEqual({ power: "ac", thermal: "fair", load_per_core: 0.75 });
    expect(hostRoomOf(sample({ cores: { status: "value", value: { logical: 0, levels: 0, perf0: 0, perf1: 0 } } })).load_per_core).toBeNull();
    expect(hostRoomOf(sample({ load: unread, power: unread, thermal: unread }))).toEqual({ power: null, thermal: null, load_per_core: null });
  });

  it("sends the orphan's identity under the names the command takes, then rereads", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) =>
      cmd === "cmd_host_load_terminate_orphan" ? "Sent SIGTERM" : status(),
    );
    await expect(terminateOrphan(4242, 1_791_000_000_000_000)).resolves.toBe("Sent SIGTERM");
    expect(invoke).toHaveBeenCalledWith("cmd_host_load_terminate_orphan", {
      pid: 4242,
      startUs: 1_791_000_000_000_000,
    });
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith("cmd_host_load_status"));
  });

  it("saves the kill switch and returns what was stored", async () => {
    const stored = { enabled: false, govern_launches: true, hook_mode: "enforce" as const, leases: DEFAULT_LEASES, idle: DEFAULT_IDLE, thresholds: DEFAULT_THRESHOLDS, profile: "auto" as const, supervisor: "advise" as const, supervisor_terminate: false };
    vi.mocked(invoke).mockResolvedValue(stored);
    await expect(saveHostLoadSettings(stored)).resolves.toEqual(stored);
    expect(invoke).toHaveBeenCalledWith("cmd_host_load_settings_save", { settings: stored });
  });

  it("saves one row's change on top of the latest settings, not a stale copy", async () => {
    const first = { enabled: true, govern_launches: true, hook_mode: "enforce" as const, leases: DEFAULT_LEASES, idle: DEFAULT_IDLE, thresholds: DEFAULT_THRESHOLDS, profile: "auto" as const, supervisor: "act" as const, supervisor_terminate: false };
    vi.mocked(invoke).mockResolvedValueOnce(first);
    await ensureHostLoadSettings();
    // A row saves a new swap rule; the store takes what the backend returns.
    const swap = { mode: "shed" as const, elevated_at: 0.4, severe_at: 0.9 };
    vi.mocked(invoke).mockImplementationOnce(async (_cmd, args) => (args as { settings: unknown }).settings);
    await updateHostLoadSettings({ leases: DEFAULT_LEASES, idle: DEFAULT_IDLE, thresholds: { ...DEFAULT_THRESHOLDS, swap } });
    // A toggle elsewhere carries only its own change: the swap edit survives.
    vi.mocked(invoke).mockImplementationOnce(async (_cmd, args) => (args as { settings: unknown }).settings);
    await updateHostLoadSettings({ govern_launches: false });
    expect(lastSave()).toEqual(["cmd_host_load_settings_save", {
      settings: { enabled: true, govern_launches: false, hook_mode: "enforce", leases: DEFAULT_LEASES, idle: DEFAULT_IDLE, thresholds: { ...DEFAULT_THRESHOLDS, swap }, profile: "auto", supervisor: "act", supervisor_terminate: false },
    }]);
    expect(get(hostLoadSettings)?.thresholds.swap).toEqual(swap);
  });

  it("saves the end-at-the-cap opt-in on top of the latest settings, and defaults to off", async () => {
    expect(DEFAULT_HOST_LOAD_SETTINGS.supervisor_terminate).toBe(false);
    const first = { ...DEFAULT_HOST_LOAD_SETTINGS };
    vi.mocked(invoke).mockResolvedValueOnce(first);
    await ensureHostLoadSettings();
    vi.mocked(invoke).mockImplementationOnce(async (_cmd, args) => (args as { settings: unknown }).settings);
    await updateHostLoadSettings({ supervisor_terminate: true });
    expect(lastSave()).toEqual(["cmd_host_load_settings_save", {
      settings: { ...first, supervisor_terminate: true },
    }]);
    expect(get(hostLoadSettings)?.supervisor_terminate).toBe(true);
    expect(get(hostLoadSettings)?.supervisor).toBe("act");
  });

  it("saves the command gate's mode on top of the latest settings, and defaults to enforcing", async () => {
    expect(DEFAULT_HOST_LOAD_SETTINGS.hook_mode).toBe("enforce");
    const first = { enabled: true, govern_launches: false, hook_mode: "enforce" as const, leases: DEFAULT_LEASES, idle: DEFAULT_IDLE, thresholds: DEFAULT_THRESHOLDS, profile: "auto" as const, supervisor: "act" as const, supervisor_terminate: false };
    vi.mocked(invoke).mockResolvedValueOnce(first);
    await ensureHostLoadSettings();
    vi.mocked(invoke).mockImplementationOnce(async (_cmd, args) => (args as { settings: unknown }).settings);
    await updateHostLoadSettings({ hook_mode: "advise" });
    expect(lastSave()).toEqual(["cmd_host_load_settings_save", {
      settings: { ...first, hook_mode: "advise" },
    }]);
    expect(get(hostLoadSettings)?.hook_mode).toBe("advise");
  });

  it("reads what is saved before a change made ahead of the first read", async () => {
    const saved = { ...DEFAULT_HOST_LOAD_SETTINGS, enabled: false, profile: "compact" as const };
    vi.mocked(invoke).mockResolvedValueOnce(saved);
    vi.mocked(invoke).mockImplementationOnce(async (_cmd, args) => (args as { settings: unknown }).settings);
    await updateHostLoadSettings({ govern_launches: false });
    expect(lastSave()).toEqual(["cmd_host_load_settings_save", { settings: { ...saved, govern_launches: false } }]);
  });

  it("saves nothing when what is saved cannot be read", async () => {
    vi.mocked(invoke).mockRejectedValueOnce(new Error("tools.json is unreadable"));
    await expect(updateHostLoadSettings({ govern_launches: false })).rejects.toThrow("tools.json is unreadable");
    expect(vi.mocked(invoke).mock.calls.map(([cmd]) => cmd)).toEqual(["cmd_host_load_settings"]);
  });

  it("reads the settings once however many rows ask at the same time", async () => {
    vi.mocked(invoke).mockClear();
    vi.mocked(invoke).mockResolvedValue({ enabled: true, govern_launches: true, hook_mode: "enforce", leases: DEFAULT_LEASES, idle: DEFAULT_IDLE, thresholds: DEFAULT_THRESHOLDS });
    await Promise.all([ensureHostLoadSettings(), ensureHostLoadSettings(), ensureHostLoadSettings()]);
    expect(vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_host_load_settings")).toHaveLength(1);
  });

  it("has no resource profile until a status arrives, then carries the backend's", async () => {
    expect(get(resourceProfile)).toBeNull();
    const derived: ResourceProfile = {
      tier: "compact",
      basis: "memory",
      memory_bytes: 8 * 2 ** 30,
      logical_cores: 8,
      budgets: { gpu_contexts: 2, gpu_hide_grace_ms: 15_000, graph_cache_repositories: 2 },
    };
    vi.mocked(invoke).mockResolvedValue(status({ profile: derived }));
    await refreshHostLoad();
    expect(get(resourceProfile)).toEqual(derived);
  });

  it("rereads the status after the profile is saved, so the page follows without a restart", async () => {
    const roomy: ResourceProfile = {
      tier: "roomy",
      basis: "override",
      memory_bytes: 8 * 2 ** 30,
      logical_cores: 8,
      budgets: { gpu_contexts: 8, gpu_hide_grace_ms: 300_000, graph_cache_repositories: 6 },
    };
    vi.mocked(invoke).mockImplementation(async (cmd: string) =>
      cmd === "cmd_host_load_settings_save"
        ? { ...DEFAULT_HOST_LOAD_SETTINGS, profile: "roomy" }
        : status({ profile: roomy }),
    );
    await saveHostLoadSettings({ ...DEFAULT_HOST_LOAD_SETTINGS, profile: "roomy" });
    await vi.waitFor(() => expect(get(resourceProfile)?.tier).toBe("roomy"));
    expect(invoke).toHaveBeenCalledWith("cmd_host_load_status");
  });

  it("carries the governor's verdict from the status into the pulse", () => {
    const refusing = status({
      governor: {
        ...calmGovernor,
        verdict: {
          ...calmGovernor.verdict,
          admit: false,
          shed: { background: true, reactive: true, cause: null },
          reason: "pressure",
          tier: "severe",
          binding: "compressor_thrash",
        },
        refusing_for_s: 61,
        largest_foreign: 5_000,
        override_remaining_s: 30,
      },
    });
    expect(pulseOf(refusing).governor).toEqual({
      admit: false,
      shed_background: true,
      shed_reactive: true,
      binding: "compressor_thrash",
      refusing_for_s: 61,
      notice: false,
      overridden: true,
      largest_foreign: 5_000,
    });
  });

  it("asks for Admit anyway through the one command and rereads the status", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) =>
      cmd === "cmd_host_load_admit_anyway" ? "admitted" : status(),
    );
    await expect(admitAnyway()).resolves.toBe("admitted");
    expect(invoke).toHaveBeenCalledWith("cmd_host_load_admit_anyway");
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith("cmd_host_load_status"));
    // A No in the native dialog rejects, and the caller sees it.
    vi.mocked(invoke).mockRejectedValueOnce("Not admitted");
    await expect(admitAnyway()).rejects.toBe("Not admitted");
  });

  it("raises the 30-minute notice once per run, with a one-click flip that saves the setting", async () => {
    toastStore.clear();
    vi.mocked(invoke).mockResolvedValue(status());
    startHostLoad();
    await vi.waitFor(() => expect(get(hostPressure)).toBe("warn"));
    const handler = vi.mocked(listen).mock.calls[0][1] as (e: { payload: HostLoadPulse }) => void;
    const refusing = (notice: boolean) =>
      ({
        payload: {
          ...pulseOf(status()),
          governor: { ...calmPulse, admit: false, binding: "memory_pressure", refusing_for_s: 1_800, notice, largest_foreign: 12 * 1024 ** 3 },
        },
      }) as never;
    handler(refusing(false));
    expect(get(toastStore)).toHaveLength(0);
    handler(refusing(true));
    handler(refusing(true));
    const toasts = get(toastStore);
    expect(toasts).toHaveLength(1);
    expect(toasts[0].message).toBe(
      "Refusing agent launches for 30 min under memory pressure; largest foreign footprint 12.0 GB.",
    );
    expect(toasts[0].duration).toBe(0);
    vi.mocked(invoke).mockReset();
    vi.mocked(invoke).mockImplementation(async (cmd: string) =>
      cmd === "cmd_host_load_settings" ? { enabled: true, govern_launches: true } : { enabled: true, govern_launches: false },
    );
    await toasts[0].action!.onClick();
    expect(invoke).toHaveBeenCalledWith("cmd_host_load_settings_save", {
      settings: { enabled: true, govern_launches: false },
    });
    // The run ending re-arms the notice for the next one.
    handler({ payload: { ...pulseOf(status()), governor: calmPulse } } as never);
    handler(refusing(true));
    expect(get(toastStore)).toHaveLength(2);
    toastStore.clear();
  });

  it("listens again on the next call when the first listen was refused, and says so once", async () => {
    const warn = vi.spyOn(diagnostics, "warn");
    vi.mocked(invoke).mockResolvedValue(status());
    vi.mocked(listen).mockRejectedValueOnce(new Error("no event bridge"));
    startHostLoad();
    expect(listen).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => expect(warn).toHaveBeenCalledTimes(1));
    expect(String(warn.mock.calls[0][1])).toContain("no event bridge");

    startHostLoad();
    expect(listen).toHaveBeenCalledTimes(2);
    // The second attach holds: a third call does not listen again.
    await Promise.resolve();
    startHostLoad();
    expect(listen).toHaveBeenCalledTimes(2);
    expect(warn).toHaveBeenCalledTimes(1);
    warn.mockRestore();
  });

  it("shares one status read between concurrent callers", async () => {
    let release!: (value: HostLoadStatus) => void;
    vi.mocked(invoke).mockImplementation(
      () => new Promise<HostLoadStatus>((resolve) => (release = resolve)) as never,
    );
    const first = refreshHostLoad();
    const second = refreshHostLoad();
    expect(invoke).toHaveBeenCalledTimes(1);
    release(status());
    await expect(first).resolves.toEqual(status());
    await expect(second).resolves.toEqual(status());

    // Once it settles the next call reads again.
    vi.mocked(invoke).mockResolvedValue(status());
    await refreshHostLoad();
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it("lets a failed read go, so the next call can succeed", async () => {
    vi.mocked(invoke).mockRejectedValueOnce(new Error("backend down"));
    await expect(refreshHostLoad()).rejects.toThrow("backend down");
    vi.mocked(invoke).mockResolvedValue(status());
    await expect(refreshHostLoad()).resolves.toEqual(status());
  });

  it("rereads after a change instead of joining a read that began before it", async () => {
    const releases: Array<(value: HostLoadStatus) => void> = [];
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_host_load_admit_anyway") return "admitted" as never;
      return (await new Promise<HostLoadStatus>((resolve) => releases.push(resolve))) as never;
    });
    const running = refreshHostLoad();
    await admitAnyway();
    // The read that was running is the only one so far.
    expect(releases).toHaveLength(1);
    releases[0](status({ pressure: "normal" }));
    await running;
    await vi.waitFor(() => expect(releases).toHaveLength(2));
    releases[1](status({ pressure: "critical" }));
    await vi.waitFor(() => expect(get(hostPressure)).toBe("critical"));
  });

  it("propagates a status read failure to the caller", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("backend down"));
    await expect(refreshHostLoad()).rejects.toThrow("backend down");
    expect(get(hostPressure)).toBe("unavailable");
  });

  it("reads build slots and idle sessions from their own commands and parks by terminal session id", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_host_load_leases") return { on: true, holders: [] } as never;
      if (cmd === "cmd_host_load_idle") return { sessions: [], idle: 0 } as never;
      if (cmd === "cmd_host_load_park") return "Parked." as never;
      return undefined as never;
    });
    expect(await loadLeaseStatus()).toMatchObject({ on: true });
    expect(await loadIdleReport()).toMatchObject({ idle: 0 });
    expect(await parkSession("term-1")).toBe("Parked.");
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("cmd_host_load_park", { sessionId: "term-1" });
    // The terminal pill asks for the queue alone: no process-table read.
    await loadLeaseStatus(true);
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("cmd_host_load_leases", { queueOnly: true });
    await loadLeaseStatus();
    expect(vi.mocked(invoke)).toHaveBeenCalledWith("cmd_host_load_leases", { queueOnly: false });
  });

  it("does not swallow a refused park: a No or a changed session rejects", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_host_load_park") throw new Error("not confirmed");
      return undefined as never;
    });
    await expect(parkSession("term-1")).rejects.toThrow("not confirmed");
  });

  it("keeps the automatic disk floors on a round trip that never touched them", async () => {
    // The backend shows the automatic floors as numbers for this computer.
    const shown = { ...DEFAULT_THRESHOLDS, disk: { mode: "refuse" as const, elevated_at: 32, severe_at: 16 } };
    const first = { enabled: true, govern_launches: true, hook_mode: "enforce" as const, thresholds: shown };
    vi.mocked(invoke).mockResolvedValueOnce(first);
    await ensureHostLoadSettings();
    vi.mocked(invoke).mockImplementationOnce(async (_cmd, args) => (args as { settings: unknown }).settings);
    const swap = { mode: "shed" as const, elevated_at: 0.4, severe_at: 0.9 };
    await updateHostLoadSettings({ thresholds: { ...get(hostLoadSettings)!.thresholds, swap } });
    const saved = get(hostLoadSettings)!.thresholds;
    expect(saved.disk_auto).toBe(true);
    expect(saved.disk_guard).toEqual(DEFAULT_THRESHOLDS.disk_guard);
    expect(saved.swap).toEqual(swap);
  });

  it("calls the thresholds default by what is stored, never by the numbers the automatic floors show", () => {
    expect(thresholdsAreDefault(DEFAULT_THRESHOLDS)).toBe(true);
    const shown = { ...DEFAULT_THRESHOLDS, disk: { mode: "refuse" as const, elevated_at: 32, severe_at: 16 } };
    expect(thresholdsAreDefault(shown)).toBe(true);
    expect(thresholdsAreDefault({ ...shown, disk: { ...shown.disk, mode: "shed" } })).toBe(false);
    // The same numbers a person set are theirs, and not the default.
    expect(thresholdsAreDefault({ ...shown, disk_auto: false })).toBe(false);
    expect(thresholdsAreDefault({ ...DEFAULT_THRESHOLDS, disk_auto: false })).toBe(false);
    const guard = { ...DEFAULT_THRESHOLDS.disk_guard, coverage: { mode: "refuse" as const, headroom_gib: 80 } };
    expect(thresholdsAreDefault({ ...shown, disk_guard: guard })).toBe(false);
  });

  it("extracts host metrics only when readings exist and leaves missing fields null", () => {
    const unread = { status: "unavailable" as const, value: "not_yet" as const };
    const value = <T>(v: T) => ({ status: "value" as const, value: v });
    const fullSnap = {
      ...status(),
      snapshot: {
        host: {
          pressure: value("normal"),
          swap_used: value(2 << 30),
          swap_total: value(8 << 30),
          compressor: unread,
          compressed_bytes: value(4 << 30),
          compressor_segments: unread,
          load: value([3.2, 2.8, 2.4]),
          cores: value({ logical: 16, levels: 2, perf0: 6, perf1: 10 }),
          memsize: value(64 * 2 ** 30),
          open_files: unread,
          max_files: unread,
          free_disk: value(200 * 2 ** 30),
          thermal: value("fair"),
          power: value("ac"),
          cpu_usage: value({ total_pct: 41.2, user_pct: 30.1, system_pct: 11.1 }),
          gpu: value({ utilization_pct: 19.5, renderer_pct: 16.0, tiler_pct: 4.0, memory_in_use: 1024, memory_allocated: 2048 }),
          memory: value({ used_bytes: 32 * 2 ** 30, app_bytes: 18 * 2 ** 30, wired_bytes: 6 * 2 ** 30, compressed_bytes: 4 * 2 ** 30, cached_bytes: 10 * 2 ** 30 }),
          total_disk: value(926 * 2 ** 30),
          thermal_temp_c: value(67.8),
        },
        launched_write_rate: value(2_500_000),
        disk_fill_rate: value(64 * 2 ** 20),
        compressor_thrash: false,
      },
    } as never;

    expect(hostMetricsOf(null)).toEqual({
      cpu_pct: null,
      gpu_pct: null,
      mem_used_bytes: null,
      mem_total_bytes: null,
      swap_used_bytes: null,
      thermal_temp_c: null,
      disk_free_bytes: null,
      disk_total_bytes: null,
      disk_write_rate: null,
      disk_fill_rate: null,
    });
    expect(pulseOf(fullSnap)).toMatchObject({
      cpu_pct: 41.2,
      gpu_pct: 19.5,
      mem_used_bytes: 32 * 2 ** 30,
      mem_total_bytes: 64 * 2 ** 30,
      swap_used_bytes: 2 << 30,
      thermal_temp_c: 67.8,
      disk_free_bytes: 200 * 2 ** 30,
      disk_total_bytes: 926 * 2 ** 30,
      disk_write_rate: 2_500_000,
      disk_fill_rate: 64 * 2 ** 20,
    });
  });

  it("skips hostLoadHistory cloning when no consumer is retained and fetches on demand via cmd_host_load_history", async () => {
    let listener: ((event: { payload: HostLoadPulse }) => void) | undefined;
    vi.mocked(listen).mockImplementationOnce(async (_event, cb) => {
      listener = cb as typeof listener;
      return () => {};
    });
    const baseStatus = status({ pressure: "normal" });
    vi.mocked(invoke).mockResolvedValueOnce(baseStatus);

    startHostLoad();
    await vi.waitFor(() => expect(get(hostLoadPulse)).not.toBeNull());

    // With no history consumer open, incoming pulses update hostLoadPulse without touching hostLoadHistory.
    const basePulse = pulseOf(baseStatus);
    listener?.({ payload: { ...basePulse, cpu_pct: 41 } });
    listener?.({ payload: { ...basePulse, cpu_pct: 42 } });
    expect(get(hostLoadPulse)?.cpu_pct).toBe(42);
    expect(get(hostLoadHistory)).toHaveLength(0);

    // Retaining history fetches the Rust ring buffer on demand and streams updates while retained.
    vi.mocked(invoke).mockResolvedValueOnce([
      { ...basePulse, cpu_pct: 10 },
      { ...basePulse, cpu_pct: 20 },
    ]);
    const release = retainHostLoadHistory();
    await vi.waitFor(() => expect(get(hostLoadHistory)).toHaveLength(2));
    expect(invoke).toHaveBeenCalledWith("cmd_host_load_history");
    expect(get(hostLoadHistory).map((p) => p.cpu_pct)).toEqual([10, 20]);

    listener?.({ payload: { ...basePulse, cpu_pct: 30 } });
    expect(get(hostLoadHistory).map((p) => p.cpu_pct)).toEqual([10, 20, 30]);

    // Once released, pulses stop mutating hostLoadHistory again.
    release();
    listener?.({ payload: { ...basePulse, cpu_pct: 40 } });
    expect(get(hostLoadHistory).map((p) => p.cpu_pct)).toEqual([10, 20, 30]);

    // Explicit fetchHostLoadHistory replaces history with the bounded Rust ring.
    vi.mocked(invoke).mockResolvedValueOnce([{ ...basePulse, cpu_pct: 55 }]);
    await fetchHostLoadHistory();
    expect(get(hostLoadHistory).map((p) => p.cpu_pct)).toEqual([55]);
  });

  it("caps hostLoadHistory at MAX_HOST_LOAD_HISTORY and resets cleanly", async () => {
    let listener: ((event: { payload: HostLoadPulse }) => void) | undefined;
    vi.mocked(listen).mockImplementationOnce(async (_event, cb) => {
      listener = cb as typeof listener;
      return () => {};
    });
    vi.mocked(invoke).mockImplementation(async (cmd: string) =>
      cmd === "cmd_host_load_history" ? ([] as never) : (status({ pressure: "normal" }) as never),
    );

    const release = retainHostLoadHistory();
    startHostLoad();
    await vi.waitFor(() => expect(get(hostLoadHistory)).toHaveLength(1));

    // A refresh after history has started does not duplicate the existing ring.
    await refreshHostLoad();
    expect(get(hostLoadHistory)).toHaveLength(1);

    const basePulse = pulseOf(status({ pressure: "normal" }));
    for (let i = 0; i < MAX_HOST_LOAD_HISTORY + 10; i++) {
      listener?.({ payload: { ...basePulse, cpu_pct: i } });
    }
    const hist = get(hostLoadHistory);
    expect(hist).toHaveLength(MAX_HOST_LOAD_HISTORY);
    expect(hist[0].cpu_pct).toBe(10);
    expect(hist[MAX_HOST_LOAD_HISTORY - 1].cpu_pct).toBe(MAX_HOST_LOAD_HISTORY + 9);

    publishHostLoadPulseForTests({ ...basePulse, cpu_pct: 99 });
    expect(get(hostLoadHistory).at(-1)?.cpu_pct).toBe(99);

    release();
    resetHostLoadForTests();
    expect(get(hostLoadHistory)).toHaveLength(0);
  });

  it("gates live scalars on enabled && governing state, pushes null gaps, and deduplicates reader ticks", async () => {
    let listener: ((event: { payload: HostLoadPulse }) => void) | undefined;
    vi.mocked(listen).mockImplementationOnce(async (_event, cb) => {
      listener = cb as typeof listener;
      return () => {};
    });

    const liveStatus = status({
      role: "reader",
      writer_is_self: false,
      sensor: { state: "fresh", age_ms: 400, level: "normal", enabled: true, reason: null },
      snapshot: {
        version: 2,
        seq: 100,
        written: { wall_ms: 1, mono_ns: 1, boot_id: 1 },
        enabled: true,
        platform: "governed",
        cadence_ms: 2000,
        writer: { pid: 1, start_us: 2, version: "1.99.0", path: "/a" },
        compressor_delta: { status: "unavailable", value: "unsupported" },
        compressor_thrash: true,
        processes: { status: "value", value: 1 },
        unreadable_processes: 0,
        claude: { status: "unavailable", value: "unsupported" },
        codex: { status: "unavailable", value: "unsupported" },
        launched_footprint: { status: "unavailable", value: "unsupported" },
        observed_footprint: { status: "unavailable", value: "unsupported" },
        largest_foreign: { status: "unavailable", value: "unsupported" },
        launched_write_rate: { status: "value", value: 512 },
        max_tree_write_rate: { status: "unavailable", value: "unsupported" },
        memguard_present: false,
        memguard_warn: false,
        memguard_pid: 0,
        orphans: 0,
        tick: { ticks: 1, overruns: 0, missed: 0, last_us: 1, max_us: 1, cpu_ns: 1 },
        disk_fill_rate: { status: "value", value: 1024 },
        disk_fill_sustained: { status: "unavailable", value: "not_yet" },
        verdict: { status: "unavailable", value: "not_yet" },
        host: {
          pressure: { status: "value", value: "normal" },
          swap_used: { status: "value", value: 1024 },
          swap_total: { status: "value", value: 4096 },
          compressor: { status: "unavailable", value: "unsupported" },
          compressed_bytes: { status: "unavailable", value: "unsupported" },
          compressor_segments: { status: "unavailable", value: "unsupported" },
          load: { status: "value", value: [1.6, 1.2, 0.8] },
          cores: { status: "value", value: { logical: 8, levels: 1, perf0: 8, perf1: 0 } },
          memsize: { status: "value", value: 16 << 30 },
          open_files: { status: "unavailable", value: "unsupported" },
          max_files: { status: "unavailable", value: "unsupported" },
          free_disk: { status: "value", value: 100 << 30 },
          thermal: { status: "value", value: "nominal" },
          power: { status: "value", value: "ac" },
          cpu_usage: { status: "value", value: { total_pct: 33.3, user_pct: 20.0, system_pct: 13.3 } },
          gpu: { status: "value", value: { utilization_pct: 15.0, renderer_pct: null, tiler_pct: null, memory_in_use: null, memory_allocated: null } },
          memory: { status: "value", value: { used_bytes: 8 << 30, app_bytes: 4 << 30, wired_bytes: 2 << 30, compressed_bytes: 2 << 30, cached_bytes: 1 << 30 } },
          total_disk: { status: "value", value: 500 << 30 },
          thermal_temp_c: { status: "value", value: 58.0 },
        },
      } as never,
    });

    // `pulseOf` exposes metrics only when enabled and state governs (`fresh` | `stale_recent`).
    expect(pulseOf(liveStatus)).toMatchObject({
      cpu_pct: 33.3,
      power: "ac",
      compressor_thrash: true,
      snapshot_seq: 100,
    });
    expect(
      pulseOf({
        ...liveStatus,
        sensor: { ...liveStatus.sensor, state: "stale_recent" },
      }).cpu_pct,
    ).toBe(33.3);

    for (const nonLive of [
      { ...liveStatus, pressure: "critical" as const, sensor: { ...liveStatus.sensor, state: "stale_old" as const } },
      { ...liveStatus, pressure: "warn" as const, sensor: { ...liveStatus.sensor, state: "dead" as const } },
      { ...liveStatus, pressure: "critical" as const, sensor: { ...liveStatus.sensor, enabled: false } },
    ]) {
      expect(pulseOf(nonLive)).toMatchObject({
        pressure: "unavailable",
        compressor_thrash: false,
        power: null,
        thermal: null,
        load_per_core: null,
        cpu_pct: null,
        gpu_pct: null,
        mem_used_bytes: null,
        mem_total_bytes: null,
        thermal_temp_c: null,
        disk_free_bytes: null,
        disk_total_bytes: null,
        snapshot_seq: 100,
      });
    }

    // `hostMetricsOf` also returns nulls when snapshot.enabled === false.
    expect(
      hostMetricsOf({ ...liveStatus.snapshot!, enabled: false }).cpu_pct,
    ).toBeNull();

    // Seed live seq=100 into history while a history consumer is retained.
    vi.mocked(invoke).mockImplementation(async (cmd: string) =>
      cmd === "cmd_host_load_history" ? ([] as never) : (liveStatus as never),
    );
    const releaseHistory = retainHostLoadHistory();
    startHostLoad();
    await vi.waitFor(() => expect(get(hostLoadHistory)).toHaveLength(1));

    // Duplicate reader tick (seq unchanged) must not flat-line history.
    const readerPulse100 = pulseOf(liveStatus);
    listener?.({ payload: { ...readerPulse100, state: "stale_recent", age_ms: 4200 } });
    expect(get(hostLoadHistory)).toHaveLength(1);

    // Advancing seq=101 appends cleanly.
    listener?.({ payload: { ...readerPulse100, snapshot_seq: 101, cpu_pct: 49.5 } });
    expect(get(hostLoadHistory)).toHaveLength(2);
    expect(get(hostLoadHistory)[1].cpu_pct).toBe(49.5);

    // Transition to stale_old (even carrying old numbers & same seq=101) pushes ONE null-metrics gap entry.
    listener?.({
      payload: { ...readerPulse100, snapshot_seq: 101, state: "stale_old", cpu_pct: 49.5 },
    });
    expect(get(hostLoadHistory)).toHaveLength(3);
    expect(get(hostLoadHistory)[2]).toMatchObject({
      state: "stale_old",
      cpu_pct: null,
      gpu_pct: null,
      mem_used_bytes: null,
      thermal_temp_c: null,
      disk_free_bytes: null,
      compressor_thrash: false,
    });
    expect(get(hostLoadPulse)?.cpu_pct).toBeNull();

    // Repeated non-live ticks do not overwrite history with empty gap entries.
    listener?.({ payload: { ...readerPulse100, snapshot_seq: 101, state: "dead", cpu_pct: 49.5 } });
    expect(get(hostLoadHistory)).toHaveLength(3);

    // If a restarted writer reuses seq=101 after the outage, it is NOT dropped.
    listener?.({ payload: { ...readerPulse100, snapshot_seq: 101, cpu_pct: 22.0 } });
    expect(get(hostLoadHistory)).toHaveLength(4);
    expect(get(hostLoadHistory)[3].cpu_pct).toBe(22.0);

    // Non-live event payloads carrying stale pressure must sanitize `pressure` to "unavailable"
    // so `hostPressure` (card 1c) never defers work on dead/disabled data.
    listener?.({
      payload: {
        ...readerPulse100,
        snapshot_seq: 102,
        state: "dead",
        pressure: "critical",
        cpu_pct: 88.0,
      },
    });
    expect(get(hostPressure)).toBe("unavailable");
    expect(get(hostLoadHistory)).toHaveLength(5);

    // Returning live again then transitioning to dead via `refreshHostLoad` (poll seam)
    // must still record one null-metrics gap entry even though polls use `seedOnly = true`.
    listener?.({
      payload: { ...readerPulse100, snapshot_seq: 103, pressure: "normal", cpu_pct: 19.0 },
    });
    expect(get(hostLoadHistory)).toHaveLength(6);
    vi.mocked(invoke).mockResolvedValueOnce({
      ...liveStatus,
      pressure: "critical",
      sensor: { ...liveStatus.sensor, state: "dead", age_ms: 90_000 },
    });
    await refreshHostLoad();
    expect(get(hostLoadHistory)).toHaveLength(7);
    expect(get(hostLoadHistory)[6]).toMatchObject({
      state: "dead",
      pressure: "unavailable",
      cpu_pct: null,
    });
    expect(get(hostPressure)).toBe("unavailable");
    releaseHistory();
  });

  it("carries the memory profile on a save, defaults it to automatic, and rereads the status after", async () => {
    expect(DEFAULT_HOST_LOAD_SETTINGS.profile).toBe("auto");
    const first = { ...DEFAULT_HOST_LOAD_SETTINGS, govern_launches: false };
    vi.mocked(invoke).mockResolvedValueOnce(first);
    await ensureHostLoadSettings();
    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) =>
      cmd === "cmd_host_load_settings_save" ? ((args as { settings: unknown }).settings as never) : (status() as never),
    );
    await updateHostLoadSettings({ profile: "compact" });
    expect(invoke).toHaveBeenCalledWith("cmd_host_load_settings_save", {
      settings: { ...first, profile: "compact" },
    });
    expect(get(hostLoadSettings)?.profile).toBe("compact");
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith("cmd_host_load_status"));
  });

  describe("rereading an unknown or unreadable profile", () => {
    type Handler = (e: { payload: HostLoadPulse }) => void;
    const unreadable = () =>
      status({
        profile: {
          tier: "standard",
          basis: "memory_unreadable",
          memory_bytes: null,
          logical_cores: 10,
          budgets: { gpu_contexts: 4, gpu_hide_grace_ms: 60_000, graph_cache_repositories: 4 },
        },
      });

    /** Fires one pulse per sampler tick (two seconds) for the given span of seconds. */
    async function pulseFor(handler: Handler, seconds: number): Promise<void> {
      for (let at = 0; at < seconds; at += 2) {
        vi.setSystemTime(Date.now() + 2_000);
        handler({ payload: pulseOf(status()) } as never);
        // setImmediate, not setTimeout(0): a 0 ms timeout waits out the clock tick
        // (about 15 ms on Windows), and the 1,800 pulses of an hour then outlast the test timeout.
        await new Promise((resolve) => setImmediate(resolve));
      }
    }

    async function started(): Promise<Handler> {
      startHostLoad();
      await vi.waitFor(() => expect(listen).toHaveBeenCalledTimes(1));
      await new Promise((resolve) => setTimeout(resolve, 0));
      return vi.mocked(listen).mock.calls[0][1] as Handler;
    }

    beforeEach(() => vi.useFakeTimers({ toFake: ["Date"] }));
    afterEach(() => vi.useRealTimers());

    it("keeps rereading while the first status says the memory was unreadable, then stops once it can be read", async () => {
      vi.mocked(invoke).mockResolvedValue(unreadable());
      const handler = await started();
      expect(get(resourceProfile)?.basis).toBe("memory_unreadable");
      expect(invoke).toHaveBeenCalledTimes(1);

      await pulseFor(handler, PROFILE_RETRY_BASE_MS / 1000 + 2);
      expect(vi.mocked(invoke).mock.calls.length, "a reread was made once the backoff had passed").toBeGreaterThan(1);

      vi.mocked(invoke).mockResolvedValue(status());
      await pulseFor(handler, 120);
      expect(get(resourceProfile)?.tier).toBe("roomy");
      const settled = vi.mocked(invoke).mock.calls.length;
      await pulseFor(handler, 600);
      expect(invoke, "a readable profile is not reread by pulses").toHaveBeenCalledTimes(settled);
    });

    /** When each status read was made. */
    let reads: number[] = [];
    function recordReads(answer: () => Promise<HostLoadStatus>): void {
      reads = [];
      vi.mocked(invoke).mockImplementation(async () => {
        reads.push(Date.now());
        return (await answer()) as never;
      });
    }
    function gaps(times: number[]): number[] {
      return times.slice(1).map((at, index) => at - times[index]);
    }

    /** The waits double, level off at the cap, and the rereads never stop: at most one a minute, for good. */
    function expectBackoffThatLevelsOff(): void {
      const times = reads.slice();
      const waits = gaps(times);
      // Never denser than the first wait, however many pulses come.
      expect(Math.min(...waits)).toBeGreaterThanOrEqual(PROFILE_RETRY_BASE_MS);
      // Far fewer reads than the one-per-tick of 1,800 pulses, and a bounded rate at the end.
      expect(times.length).toBeLessThan(80);
      expect(waits.slice(-5).every((wait) => wait >= PROFILE_RETRY_CAP_MS)).toBe(true);
      // Still reading in the last ten minutes: the tier is never left stranded.
      expect(times.filter((at) => at > times[0] + 3_000_000).length).toBeGreaterThanOrEqual(5);
    }

    it("backs off to one reread a minute for an unreadable profile, and does not stop", async () => {
      recordReads(async () => unreadable());
      const handler = await started();
      await pulseFor(handler, 3_600);
      expectBackoffThatLevelsOff();
    });

    it("backs off to one reread a minute for a status read that always fails, and does not stop", async () => {
      recordReads(async () => {
        throw new Error("backend down");
      });
      const handler = await started();
      expect(get(resourceProfile)).toBeNull();
      await pulseFor(handler, 3_600);
      expectBackoffThatLevelsOff();
    });

    it("lets a person's change of setting start the retries over", async () => {
      const saved = { ...DEFAULT_HOST_LOAD_SETTINGS };
      reads = [];
      vi.mocked(invoke).mockImplementation(async (cmd: string) => {
        if (cmd === "cmd_host_load_settings_save") return saved as never;
        reads.push(Date.now());
        return unreadable() as never;
      });
      const handler = await started();
      await pulseFor(handler, 3_600);
      const leveled = reads.length;

      await saveHostLoadSettings(saved);
      await pulseFor(handler, 12);
      // The waits start again from the first one: several reads in twelve seconds,
      // where the leveled-off cadence would allow at most one in a minute.
      expect(reads.length - leveled, "retries resumed after the change").toBeGreaterThanOrEqual(3);
    });
  });

  describe("GPUI bridge event routing", () => {
    it("delivers host-load-pulse events through __WAYLODE_GPUI_BRIDGE__ when isTauri() is false", async () => {
      tauri = false;
      let emitPulse: (env: { event: string; payload: HostLoadPulse }) => void = () => {};
      const bridgeUnlisten = vi.fn();
      const bridgeListen = vi.fn(
        async (event: string, handler: (env: { event: string; payload: HostLoadPulse }) => void) => {
          if (event === HOST_LOAD_PULSE_EVENT) emitPulse = handler;
          return bridgeUnlisten;
        },
      );
      (globalThis as unknown as { window?: Record<string, unknown> }).window = {
        __WAYLODE_GPUI_BRIDGE__: {
          version: "stage2-v1",
          commands: [],
          events: [HOST_LOAD_PULSE_EVENT],
          supportsCommand: () => false,
          supportsEvent: (ev: string) => ev === HOST_LOAD_PULSE_EVENT,
          dispatch: vi.fn(),
          listen: bridgeListen,
        },
      };

      const release = retainHostLoadHistory();
      startHostLoad();
      expect(bridgeListen).toHaveBeenCalledWith(HOST_LOAD_PULSE_EVENT, expect.any(Function));
      expect(listen).not.toHaveBeenCalled();

      emitPulse({
        event: HOST_LOAD_PULSE_EVENT,
        payload: {
          state: "fresh",
          pressure: "warn",
          level: "warn",
          age_ms: 15,
          enabled: true,
          compressor_thrash: false,
          role: "writer",
          governor: calmPulse,
        },
      });

      expect(get(hostPressure)).toBe("warn");
      expect(get(hostLoadPulse)?.pressure).toBe("warn");
      expect(get(hostLoadHistory)).toHaveLength(1);
      release();
    });

    it("falls back to Tauri listen when __WAYLODE_GPUI_BRIDGE__ is absent", () => {
      tauri = true;
      vi.mocked(invoke).mockResolvedValue(status() as never);

      startHostLoad();
      expect(listen).toHaveBeenCalledWith(HOST_LOAD_PULSE_EVENT, expect.any(Function));
    });

    it("does nothing when neither Tauri nor GPUI shell is active", () => {
      tauri = false;
      startHostLoad();
      expect(listen).not.toHaveBeenCalled();
      expect(invoke).not.toHaveBeenCalled();
    });
  });

  describe("idle allocation and notification gating", () => {
    it("skips historyStore array cloning while no history consumer is subscribed and syncs on subscribe", () => {
      const sliceSpy = vi.spyOn(Array.prototype, "slice");
      try {
        for (let i = 0; i < 5; i++) {
          publishHostLoadPulseForTests({
            ...pulseOf(status()),
            cpu_pct: 10 + i,
            snapshot_seq: 100 + i,
          });
        }
        expect(sliceSpy).not.toHaveBeenCalled();

        // First subscriber receives the full buffered history.
        const history = get(hostLoadHistory);
        expect(history).toHaveLength(5);
        expect(history.map((p) => p.cpu_pct)).toEqual([10, 11, 12, 13, 14]);

        // After unsubscribe, subsequent pulses again skip cloning.
        sliceSpy.mockClear();
        publishHostLoadPulseForTests({
          ...pulseOf(status()),
          cpu_pct: 25,
          snapshot_seq: 105,
        });
        expect(sliceSpy).not.toHaveBeenCalled();

        // While subscribed, live pulses update subscribers immediately.
        const seen: number[] = [];
        const unsub = hostLoadHistory.subscribe((items) => seen.push(items.length));
        publishHostLoadPulseForTests({
          ...pulseOf(status()),
          cpu_pct: 30,
          snapshot_seq: 106,
        });
        unsub();
        expect(seen).toEqual([6, 7]);
      } finally {
        sliceSpy.mockRestore();
      }
    });

    it("skips pulseStore notifications when displayed status and governor fields are unchanged", () => {
      const notifications: Array<HostLoadPulse | null> = [];
      const unsub = hostLoadPulse.subscribe((value) => notifications.push(value));
      try {
        const base: HostLoadPulse = {
          ...pulseOf(status()),
          age_ms: 100,
          snapshot_seq: 1,
          cpu_pct: 24,
        };
        publishHostLoadPulseForTests(base);
        // Same displayed status, metrics, and governor — only age_ms and snapshot_seq moved.
        publishHostLoadPulseForTests({ ...base, age_ms: 2100, snapshot_seq: 2 });
        publishHostLoadPulseForTests({ ...base, age_ms: 4100, snapshot_seq: 3 });

        // Initial null + first pulse only; identical pulses did not re-trigger subscribers.
        expect(notifications).toHaveLength(2);

        // Changing a displayed metric or governor field notifies subscribers.
        publishHostLoadPulseForTests({ ...base, cpu_pct: 42, age_ms: 6100, snapshot_seq: 4 });
        expect(notifications).toHaveLength(3);
        publishHostLoadPulseForTests({
          ...base,
          cpu_pct: 42,
          governor: { ...base.governor, admit: false, binding: "swap" },
          age_ms: 8100,
          snapshot_seq: 5,
        });
        expect(notifications).toHaveLength(4);
      } finally {
        unsub();
      }
    });

    it("ticks a counter for every pulse while the display hears one", () => {
      const pulse: HostLoadPulse = { ...pulseOf(status()), cpu_pct: 24 };
      let ticks = 0;
      let shown = 0;
      const stopTicks = hostLoadTicks.subscribe((value) => { if (value) ticks += 1; });
      const stopShown = hostLoadPulse.subscribe((value) => { if (value) shown += 1; });
      try {
        for (let i = 0; i < 3; i += 1) publishHostLoadPulseForTests({ ...pulse });
        expect(ticks).toBe(3);
        expect(shown).toBe(1);
      } finally {
        stopTicks();
        stopShown();
      }
    });

    it("notifies the display when the age it shows for a stale reading grows", () => {
      const pulse: HostLoadPulse = { ...pulseOf(status()), state: "stale_recent", age_ms: 4000 };
      const ages: (number | null)[] = [];
      const stop = hostLoadPulse.subscribe((value) => { if (value) ages.push(value.age_ms); });
      try {
        publishHostLoadPulseForTests(pulse);
        publishHostLoadPulseForTests({ ...pulse, age_ms: 6000 });
        expect(ages).toEqual([4000, 6000]);
      } finally {
        stop();
      }
    });

    it("counts no status read as a pulse, so a sampler that stopped ages out", async () => {
      // A status read returns the stored reading as it was, again and again.
      vi.mocked(invoke).mockResolvedValue(hostLoadStatusFixture());
      let ticks = 0;
      const stopTicks = hostLoadTicks.subscribe((value) => { if (value) ticks += 1; });
      const doc = {
        documentElement: { getAttribute: () => null, removeAttribute() {}, setAttribute() {}, classList: { contains: () => true } },
        visibilityState: "visible",
        defaultView: null,
        addEventListener() {},
        removeEventListener() {},
        querySelector: () => null,
        querySelectorAll: () => [],
      };
      const prefs = writable({ backdrop: "neural", wallpaperMotion: true, reduceMotion: false });
      let time = 1_000;
      const stopMotion = installWallpaperMotion({
        prefs, platform: writable({ native_material: true }), custom: writable({ status: "none" }),
        pulse: hostLoadTicks, startPulse: () => {}, doc, now: () => time,
      } as unknown as MotionSources);
      try {
        publishHostLoadPulseForTests(pulseOf(hostLoadStatusFixture()));
        expect(get(wallpaperMotionState).reason).toBe("settling");
        for (let i = 0; i < 3; i += 1) await refreshHostLoad();
        expect(ticks).toBe(1);
        expect(get(wallpaperMotionState).reason).toBe("settling");
        time += PULSE_EXPIRY_MS + 1;
        await refreshHostLoad();
        prefs.update((value) => ({ ...value }));
        expect(get(wallpaperMotionState).reason).toBe("unknown");
      } finally {
        stopMotion();
        stopTicks();
      }
    });
  });
});
