import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import HostLoadSection from "./HostLoadSection.svelte";
import {
  hostLoadStatusFixture,
  idleReportFixture,
  leaseStatusFixture,
  previousBootFixture,
  procViewFixture,
} from "../../../../harness/hostLoadFixture";
import type { IdleReport, LeaseStatus, Reading } from "../../stores/hostLoadStore";
import { bytes, execLatencyLine } from "../../health/hostLoad";
import { hostLoadStatus, refreshHostLoad, resetHostLoadForTests } from "../../stores/hostLoadStore";
import {
  DEFAULT_MANVI_STEWARD_SETTINGS,
  isMasterStewardEnabled,
  manviSteward,
  refreshManviSteward,
  resolveEffectiveStewardPolicy,
  resetManviStewardForTests,
  saveManviStewardSettings,
  setManviStewardForTest,
} from "../../stores/stewardStore";
import {
  BANNED_UI_TERMS,
  RETIRED_VERB_TERMS,
  VOICE_TERMS,
  findBannedTerms,
} from "../../ui/copy/vocabulary";
import { createAdaptiveTimer, type AdaptiveHost } from "../../runtime/adaptiveTimer";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("../../platform", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../platform")>();
  return { ...actual, isTauri: () => true };
});

afterEach(() => {
  vi.useRealTimers();
  vi.mocked(invoke).mockReset();
  resetHostLoadForTests();
  resetManviStewardForTests();
});

describe("HostLoadSection", () => {
  it("renders Free disk with total when total_disk is present and omits 'of ...' when total_disk is unavailable", async () => {
    const withTotal = hostLoadStatusFixture();
    vi.mocked(invoke).mockResolvedValueOnce(withTotal);
    await refreshHostLoad();

    const fullBody = render(HostLoadSection).body;
    const withTotalDd = fullBody.match(/data-testid="host-load-free-disk">([^<]+)</)?.[1] ?? "";
    expect(withTotalDd).toContain(" of ");
    expect(fullBody).toContain("Measures immediate unallocated space available to Waylode");

    const withoutTotal = hostLoadStatusFixture();
    withoutTotal.snapshot!.host.total_disk = { status: "unavailable", value: "older" };
    vi.mocked(invoke).mockResolvedValueOnce(withoutTotal);
    await refreshHostLoad();

    const olderBody = render(HostLoadSection).body;
    const withoutTotalDd = olderBody.match(/data-testid="host-load-free-disk">([^<]+)</)?.[1] ?? "";
    expect(withoutTotalDd).not.toBe("");
    expect(withoutTotalDd).not.toContain(" of ");
    expect(withoutTotalDd).not.toContain("not published");
  });

  it("renders governor process start-up latency and degrades honestly when probe data is absent", async () => {
    const withLatency = hostLoadStatusFixture();
    vi.mocked(invoke).mockResolvedValueOnce(withLatency);
    await refreshHostLoad();

    const body = render(HostLoadSection).body;
    const line = execLatencyLine(withLatency.governor);
    expect(body).toContain(`data-testid="host-load-exec-latency">${line}<`);
    expect(findBannedTerms(line, BANNED_UI_TERMS)).toEqual([]);
    expect(findBannedTerms(line, RETIRED_VERB_TERMS)).toEqual([]);
    expect(findBannedTerms(line, VOICE_TERMS)).toEqual([]);

    const withoutLatency = hostLoadStatusFixture();
    delete withoutLatency.governor.exec_latency;
    vi.mocked(invoke).mockResolvedValueOnce(withoutLatency);
    await refreshHostLoad();

    const emptyBody = render(HostLoadSection).body;
    const emptyLine = execLatencyLine(withoutLatency.governor);
    expect(emptyLine).toContain("unknown");
    expect(emptyBody).toContain(`data-testid="host-load-exec-latency">${emptyLine}<`);
  });

  it("surfaces Manvi system steward status, active critical slowdown, latest directive, reclaimed storage, and Settings deep link", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(hostLoadStatusFixture());
    await refreshHostLoad();

    setManviStewardForTest({
      settings: DEFAULT_MANVI_STEWARD_SETTINGS,
      effective: resolveEffectiveStewardPolicy(DEFAULT_MANVI_STEWARD_SETTINGS, null, null),
      repo_common_dir: null,
      env_override: null,
      env_forced: null,
      manvi_state: "ready",
      manvi_mode: "cloud",
      manvi_model: "claude-sonnet-4-6",
      manvi_detail: "Claude API via Manvi",
      running: false,
      critical_throttle_active: true,
      throttled_count: 2,
      last_check_ms: 1_763_550_000_000,
      next_check_ms: 1_763_550_180_000,
      history: [
        {
          id: "steward-health-1",
          trigger: "critical_wake",
          ran_at_ms: 1_763_550_000_000,
          outcome: "acted",
          tier: "severe",
          binding: "low_disk",
          manvi_mode: "cloud",
          manvi_model: "claude-sonnet-4-6",
          model_generated: true,
          summary: "Host severe (free disk space); reclaimed eligible caches and messaged sessions.",
          directive: "Pause heavy builds and remove throwaway scratch targets until disk recovers.",
          messaged_sessions: 2,
          messaged_repositories: 1,
          skipped_untrusted_repositories: 0,
          throttled_processes: 2,
          restored_processes: 0,
          reclaimed_bytes: 3 * 1024 * 1024 * 1024,
          cleaned_items: [],
          warnings: [],
        },
      ],
    });

    const body = render(HostLoadSection).body;
    expect(body).toContain('data-testid="host-load-steward"');
    expect(body).toContain('data-testid="host-load-steward-run"');
    expect(body).toContain('data-testid="host-load-steward-configure"');
    expect(body).toContain("Opens Settings → Agents → Manvi system steward.");
    expect(body).toContain("Active (cloud · claude-sonnet-4-6) · checks every 3 min");
    expect(body).toContain("Critical slowdown active · 2 agent worker processes throttled");
    expect(body).toContain(`Reclaimed ${bytes(3 * 1024 * 1024 * 1024)}`);
    expect(body).toContain("Pause heavy builds and remove throwaway scratch targets");

    const stewardHtml = body.slice(body.indexOf('data-testid="host-load-steward"'));
    const visibleStewardText = stewardHtml
      .replace(/<!--[\s\S]*?-->/g, " ")
      .replace(/<[^>]+>/g, " ")
      .replace(/\s+/g, " ")
      .trim();
    expect(findBannedTerms(visibleStewardText, BANNED_UI_TERMS)).toEqual([]);
    expect(findBannedTerms(visibleStewardText, RETIRED_VERB_TERMS)).toEqual([]);
    expect(findBannedTerms(visibleStewardText, VOICE_TERMS)).toEqual([]);
  });

  it("computes machine-wide steward activity accurately across per-repo opt-outs, env overrides, and null-repo refreshes", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(hostLoadStatusFixture());
    await refreshHostLoad();

    // Case 1: Global `enabled = true`, while active repo `/repo/opted-out/.git` has
    // `enabled = false`. Machine-wide Health summary must STILL report `Active (...)`
    // rather than falsely claiming "Switched off in Settings"!
    const globalOnRepoOff = {
      ...DEFAULT_MANVI_STEWARD_SETTINGS,
      enabled: true,
      repositories: {
        "/repo/opted-out/.git": { enabled: false },
      },
    };
    setManviStewardForTest({
      settings: globalOnRepoOff,
      effective: resolveEffectiveStewardPolicy(globalOnRepoOff, "/repo/opted-out/.git", null),
      repo_common_dir: "/repo/opted-out/.git",
      env_override: null,
      env_forced: null,
      manvi_state: "ready",
      manvi_mode: "cloud",
      manvi_model: "claude-sonnet-4-6",
      manvi_detail: "Claude API via Manvi",
      running: false,
      critical_throttle_active: false,
      throttled_count: 0,
      last_check_ms: null,
      next_check_ms: 1_763_550_180_000,
      history: [],
    });
    expect(isMasterStewardEnabled(globalOnRepoOff, null)).toBe(true);
    // A status from a build that predates `env_forced` carries no key at all:
    // that is "no override", not "forced to something".
    const missingKey = (undefined as unknown) as boolean | null;
    expect(isMasterStewardEnabled(globalOnRepoOff, missingKey)).toBe(true);
    expect(isMasterStewardEnabled({ ...globalOnRepoOff, enabled: false }, missingKey)).toBe(false);
    const activeBody = render(HostLoadSection).body;
    expect(activeBody).toContain("Active (cloud · claude-sonnet-4-6) · checks every 3 min");
    expect(activeBody).not.toContain("Switched off in Settings");

    // A key Anthropic refused is not an active model.
    setManviStewardForTest({
      settings: globalOnRepoOff,
      effective: resolveEffectiveStewardPolicy(globalOnRepoOff, "/repo/opted-out/.git", null),
      repo_common_dir: "/repo/opted-out/.git",
      env_override: null,
      env_forced: null,
      manvi_state: "rejected",
      manvi_mode: "cloud",
      manvi_model: "claude-sonnet-4-6",
      manvi_detail: "Anthropic rejected the API key Manvi used.",
      running: false,
      critical_throttle_active: false,
      throttled_count: 0,
      last_check_ms: null,
      next_check_ms: 1_763_550_180_000,
      history: [],
    });
    const rejectedBody = render(HostLoadSection).body;
    expect(rejectedBody).toContain("Anthropic rejected the API key");
    expect(rejectedBody).not.toContain("Active (cloud");

    // Case 2: `GITPULSE_MANVI_STEWARD=0` forces steward off even when a repository override
    // has `enabled = true`. Machine-wide Health summary must report "Switched off in Settings"!
    const repoOnEnvForcedOff = {
      ...DEFAULT_MANVI_STEWARD_SETTINGS,
      enabled: false,
      repositories: {
        "/repo/enabled/.git": { enabled: true },
      },
    };
    const forcedOffEnv = "GITPULSE_MANVI_STEWARD=0 forces the steward off";
    expect(isMasterStewardEnabled(repoOnEnvForcedOff, false)).toBe(false);
    setManviStewardForTest({
      settings: repoOnEnvForcedOff,
      effective: resolveEffectiveStewardPolicy(repoOnEnvForcedOff, null, false),
      repo_common_dir: null,
      env_override: forcedOffEnv,
      env_forced: false,
      manvi_state: "ready",
      manvi_mode: "cloud",
      manvi_model: "claude-sonnet-4-6",
      manvi_detail: "Claude API via Manvi",
      running: false,
      critical_throttle_active: false,
      throttled_count: 0,
      last_check_ms: null,
      next_check_ms: null,
      history: [],
    });
    const forcedOffBody = render(HostLoadSection).body;
    expect(forcedOffBody).toContain("Switched off in Settings");

    // Case 3: `refreshManviSteward(null)` (called by Health) preserves `repo_common_dir`
    // held by Settings, and `saveManviStewardSettings` handles a `null` IPC response safely.
    setManviStewardForTest({
      settings: globalOnRepoOff,
      effective: resolveEffectiveStewardPolicy(globalOnRepoOff, "/repo/opted-out/.git", null),
      repo_common_dir: "/repo/opted-out/.git",
      env_override: null,
      env_forced: null,
      manvi_state: "ready",
      manvi_mode: "cloud",
      manvi_model: "claude-sonnet-4-6",
      manvi_detail: "",
      running: false,
      critical_throttle_active: false,
      throttled_count: 0,
      last_check_ms: null,
      next_check_ms: 1_763_550_180_000,
      history: [],
    });
    vi.mocked(invoke).mockResolvedValueOnce({
      settings: globalOnRepoOff,
      effective: resolveEffectiveStewardPolicy(globalOnRepoOff, null, null),
      repo_common_dir: null,
      env_override: null,
      env_forced: null,
      manvi_state: "ready",
      manvi_mode: "cloud",
      manvi_model: "claude-sonnet-4-6",
      manvi_detail: "",
      running: false,
      critical_throttle_active: false,
      throttled_count: 0,
      last_check_ms: 1_763_550_000_000,
      next_check_ms: 1_763_550_180_000,
      history: [],
    });
    await refreshManviSteward(null);
    expect(get(manviSteward).repo_common_dir).toBe("/repo/opted-out/.git");
    expect(get(manviSteward).effective.enabled).toBe(false);

    // When Settings explicitly closes a repository (`preserveRepoContext: false`),
    // stale `repo_common_dir` and per-repository `effective` overrides must clear.
    vi.mocked(invoke).mockResolvedValueOnce({
      settings: globalOnRepoOff,
      effective: resolveEffectiveStewardPolicy(globalOnRepoOff, null, null),
      repo_common_dir: null,
      env_override: null,
      env_forced: null,
      manvi_state: "ready",
      manvi_mode: "cloud",
      manvi_model: "claude-sonnet-4-6",
      manvi_detail: "",
      running: false,
      critical_throttle_active: false,
      throttled_count: 0,
      last_check_ms: 1_763_550_000_000,
      next_check_ms: 1_763_550_180_000,
      history: [],
    });
    await refreshManviSteward(null, { preserveRepoContext: false });
    expect(get(manviSteward).repo_common_dir).toBeNull();
    expect(get(manviSteward).effective.enabled).toBe(true);

    vi.mocked(invoke).mockResolvedValueOnce(null);
    const saved = await saveManviStewardSettings(
      { ...globalOnRepoOff, interval_secs: 300 },
      "/repo/opted-out",
    );
    expect(saved.settings.interval_secs).toBe(300);
    expect(get(manviSteward).settings.interval_secs).toBe(300);
  });

  it("promotes operational controls above the 6-item headline strip and folds low-level diagnostics into a collapsed disclosure", async () => {
    const val = <T>(value: T): Reading<T> => ({ status: "value", value });
    const status = hostLoadStatusFixture();
    status.governor.verdict.admit = false;
    status.governor.verdict.message = "memory pressure critical";
    status.procs = {
      ...procViewFixture([val(2 << 20), val(0), val(0)]),
      foreign_top: [{ pid: 9001, name: "qemu-system", footprint: 4 * 2 ** 30, session: null }],
    };
    status.previous_boot = previousBootFixture(0);
    vi.mocked(invoke).mockResolvedValueOnce(status);
    await refreshHostLoad();

    const leases = leaseStatusFixture();
    const idle = idleReportFixture();
    const body = render(HostLoadSection, {
      props: { initialLeases: leases, initialIdle: idle },
    }).body;

    // Order: operational summary -> headline strip -> Agent sessions -> collapsed System diagnostics
    const summaryIdx = body.indexOf('data-testid="host-load-summary"');
    const admitIdx = body.indexOf('data-testid="host-load-admit-anyway"');
    const stewardIdx = body.indexOf('data-testid="host-load-steward"');
    const readingsIdx = body.indexOf('data-testid="host-load-readings"');
    const sessionsIdx = body.indexOf('data-testid="host-load-sessions"');
    const diagnosticsIdx = body.indexOf('data-testid="host-load-diagnostics"');

    expect(summaryIdx).toBeGreaterThan(-1);
    expect(admitIdx).toBeGreaterThan(summaryIdx);
    expect(stewardIdx).toBeGreaterThan(admitIdx);
    expect(readingsIdx).toBeGreaterThan(stewardIdx);
    expect(sessionsIdx).toBeGreaterThan(readingsIdx);
    expect(diagnosticsIdx).toBeGreaterThan(sessionsIdx);

    // 6-item headline strip has the 6 headline metrics and excludes low-level readings
    const readingsBlock = body.slice(readingsIdx, body.indexOf("</dl>", readingsIdx));
    for (const label of ["Memory used", "Swap used", "Free disk", "CPU usage", "Agent sessions", "Build slots"]) {
      expect(readingsBlock).toContain(label);
    }
    expect(readingsBlock).not.toContain("Compressor segments");
    expect(readingsBlock).not.toContain("Open files");

    // System diagnostics disclosure is collapsed by default (no `open` attribute)
    const detailsTag = body.slice(body.lastIndexOf("<details", diagnosticsIdx), body.indexOf(">", diagnosticsIdx) + 1);
    expect(detailsTag).not.toMatch(/\bopen\b/);

    // Low-level diagnostics live inside the collapsed disclosure
    const diagnosticsBlock = body.slice(diagnosticsIdx);
    for (const expected of [
      "System diagnostics",
      "GPU",
      "Compressor",
      "Compressor segments",
      "Load (1 / 5 / 15 min)",
      "CPUs",
      "Open files",
      "Thermal · power",
      "Processes",
      "Started by Waylode",
      "Other agent sessions",
      'data-testid="host-load-writer"',
      status.snapshot_path!,
      "Replay-verified; no real memory-pressure event has been observed by this sensor yet.",
      'data-testid="host-load-memguard"',
      "qemu-system",
      'data-testid="host-load-lease-misses"',
      'data-testid="host-load-lease-unleased"',
      'data-testid="host-load-previous-boot"',
      'data-testid="host-load-sampler"',
    ]) {
      expect(diagnosticsBlock).toContain(expected);
    }

    // Actionable exception tables are hidden when empty
    expect(body).not.toContain('data-testid="host-load-orphans"');
    expect(body).not.toContain('data-testid="host-load-leases"');
  });

  it("merges procs.sessions, procs.trees, and idle.sessions into one Agent sessions table with Park, Checking idle state, unmatched trees, and truncated/empty states", async () => {
    const val = <T>(value: T): Reading<T> => ({ status: "value", value });
    const status = hostLoadStatusFixture();
    status.procs = {
      ...procViewFixture([val(4 << 20), val(0), val(0)], true),
      trees: [
        {
          tree: "session:term-1",
          run_id: null,
          session_id: "term-1",
          members: 5,
          unreadable_members: 0,
          footprint: val(600 << 20),
          write_rate: val(4 << 20),
          cpu_rate: val(0),
        },
        {
          tree: "run:task-42",
          run_id: "task-42",
          session_id: null,
          members: 2,
          unreadable_members: 0,
          footprint: val(200 << 20),
          write_rate: val(0),
          cpu_rate: val(0),
        },
      ],
    };
    vi.mocked(invoke).mockResolvedValueOnce(status);
    await refreshHostLoad();

    const idle: IdleReport = {
      ...idleReportFixture(),
      idle: 1,
      sessions: [
        {
          terminal_session: "term-1",
          kind: "claude",
          pid: 1201,
          start_us: 1_760_000_000_001_201,
          cwd: "/Users/fixture/code/alpha",
          footprint: val(600 << 20),
          activity: { state: "idle", since_ms: 4_000_000, why: "waiting for input" },
          park_blocked: null,
        },
      ],
    };

    const body = render(HostLoadSection, {
      props: { initialLeases: leaseStatusFixture(), initialIdle: idle },
    }).body;

    expect(body).toContain('data-testid="host-load-park"');
    expect(body).toContain("5 processes");
    expect(body).toContain("Checking idle state");
    expect(body).toContain("More sessions are running than one scan describes");
    expect(body).toContain('data-testid="host-load-unmatched-trees"');
    expect(body).toContain("task task-42");

    // Empty session state omits the table and unmatched trees sub-list
    const emptyStatus = hostLoadStatusFixture();
    emptyStatus.procs = { ...procViewFixture([val(0), val(0), val(0)]), sessions: [], trees: [] };
    vi.mocked(invoke).mockResolvedValueOnce(emptyStatus);
    await refreshHostLoad();
    const emptyBody = render(HostLoadSection, {
      props: { initialLeases: leaseStatusFixture(), initialIdle: idleReportFixture() },
    }).body;
    expect(emptyBody).not.toContain('data-testid="host-load-park"');
    expect(emptyBody).not.toContain('data-testid="host-load-unmatched-trees"');
  });

  it("surfaces all active warnings and non-empty exception tables above the collapsed System diagnostics disclosure", async () => {
    const val = <T>(value: T): Reading<T> => ({ status: "value", value });
    const status = hostLoadStatusFixture();
    status.sensor.state = "stale_old";
    status.sensor.age_ms = 65_000;
    status.problems = ["trace: 2 reading(s) dropped"];
    status.procs = {
      ...procViewFixture([val(0), val(0), val(0)]),
      memguard: {
        present: true,
        pid: 888,
        start_us: 1,
        exec: "/usr/local/bin/memguard",
        flags: [],
        log_path: val("/tmp/memguard.log"),
        heartbeat_age_s: val(120),
        heartbeat_interval_s: 10,
        warn: true,
        warnings: ["memguard heartbeat is stale"],
      },
      orphans: [
        {
          pid: 7777,
          start_us: 99,
          name: "cargo",
          exec: "/usr/bin/cargo",
          cwd: "/repo/wt",
          checkout: "/repo/wt",
          age_s: 300,
          cpu_ratio: 0.9,
          footprint: val(512 << 20),
        },
      ],
    };
    vi.mocked(invoke).mockResolvedValueOnce(status);
    await refreshHostLoad();

    setManviStewardForTest({
      settings: DEFAULT_MANVI_STEWARD_SETTINGS,
      effective: resolveEffectiveStewardPolicy(DEFAULT_MANVI_STEWARD_SETTINGS, null, null),
      repo_common_dir: null,
      env_override: null,
      env_forced: null,
      manvi_state: "ready",
      manvi_mode: "cloud",
      manvi_model: "claude-sonnet-4-6",
      manvi_detail: "",
      running: false,
      critical_throttle_active: true,
      throttled_count: 1,
      last_check_ms: null,
      next_check_ms: null,
      history: [],
    });

    const leases: LeaseStatus = {
      ...leaseStatusFixture(),
      error: "permission denied",
      overflow: {
        slot: 99,
        pid: 4444,
        record: {
          pid: 4444,
          start_us: 1,
          session_key: "sess-1",
          priority: "terminal",
          terminal_session: "term-1",
          run_id: null,
          cwd: "/repo/a",
          label: "cargo test",
          enqueued_mono_ns: 4_000_000_000_000,
          granted_mono_ns: 4_100_000_000_000,
          tier_at_grant: "clear",
          verdict_unavailable_reason: null,
          overflow: true,
        },
      },
      holders: [
        {
          slot: 1,
          pid: 3333,
          record: {
            pid: 3333,
            start_us: 1,
            session_key: "sess-1",
            priority: "terminal",
            terminal_session: "term-1",
            run_id: null,
            cwd: "/repo/a",
            label: "cargo build",
            enqueued_mono_ns: 4_000_000_000_000,
            granted_mono_ns: 4_100_000_000_000,
            tier_at_grant: "clear",
            verdict_unavailable_reason: null,
            overflow: false,
          },
        },
      ],
    };
    const idle: IdleReport = {
      ...idleReportFixture(),
      error: "activity scan failed",
    };

    const body = render(HostLoadSection, {
      props: { initialLeases: leases, initialIdle: idle },
    }).body;

    const diagnosticsIdx = body.indexOf('data-testid="host-load-diagnostics"');
    expect(diagnosticsIdx).toBeGreaterThan(-1);
    const aboveFold = body.slice(0, diagnosticsIdx);

    for (const expected of [
      "trace: 2 reading(s) dropped",
      'data-testid="host-load-memguard-warn"',
      "memguard heartbeat is stale",
      'data-testid="host-load-lease-error"',
      'data-testid="host-load-lease-overflow"',
      'data-testid="host-load-idle-error"',
      'data-testid="host-load-steward-throttle"',
      'data-testid="host-load-orphans"',
      'data-testid="host-load-terminate"',
      'data-testid="host-load-leases"',
      "cargo build",
      "stale 65 s",
    ]) {
      expect(aboveFold).toContain(expected);
    }
  });
});

const source = readFileSync(new URL("./HostLoadSection.svelte", import.meta.url), "utf8");

/** A host on vitest's fake clock; `hidden` lets a test put the window in the background. */
function fakeHost(): AdaptiveHost {
  return {
    setTimeout: (handler, ms) => setTimeout(handler, ms),
    clearTimeout: (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
    addEventListener: () => {},
    removeEventListener: () => {},
    isHidden: () => false,
  };
}

/**
 * D-frontend-07 / AC13. Vitest has no DOM, so onMount never runs under
 * `render`; the mounted component is driven by the Health browser harness
 * (harness/healthChecks.js, runHostLoadChecks). This pins the same contract in
 * node: the component's own wiring (source contract), the real adaptive timer
 * and the real store on a fake clock against a slow cmd_host_load_status, and
 * what the component renders while that read is pending.
 */
describe("HostLoadSection refresh while a read is slow", () => {
  it("is wired to the adaptive timer and the shared single-flight read, not a bare interval", () => {
    expect(source).toContain("createAdaptiveTimer(() => void refresh(), REFRESH_MS)");
    expect(source).not.toMatch(/\bsetInterval\(/);
    expect(source).toContain("await refreshHostLoad();");
    expect(source).toContain("stopRefresh?.();");
  });

  it("issues one invoke for overlapping ticks, keeps the previous snapshot on screen, and reads again once it settles", async () => {
    vi.useFakeTimers();
    const first = hostLoadStatusFixture();
    vi.mocked(invoke).mockResolvedValueOnce(first);
    await refreshHostLoad();
    expect(vi.mocked(invoke)).toHaveBeenCalledTimes(1);

    // The next read is slow: it settles only when the test says so.
    const next = hostLoadStatusFixture();
    next.sensor.age_ms = 1234;
    let settle: (status: typeof next) => void = () => {};
    vi.mocked(invoke).mockImplementation(
      () => new Promise((resolve) => { settle = resolve as typeof settle; }),
    );

    // The component's wiring: the adaptive timer calling refreshHostLoad.
    const failures: unknown[] = [];
    const stop = createAdaptiveTimer(
      () => void refreshHostLoad().catch((cause) => failures.push(cause)),
      4_000,
      fakeHost(),
      { readLag: () => 0 },
    );
    try {
      await vi.advanceTimersByTimeAsync(4_000);
      expect(vi.mocked(invoke)).toHaveBeenCalledTimes(2);
      // Three more ticks land while that read is in flight: none issues an invoke.
      await vi.advanceTimersByTimeAsync(12_000);
      expect(vi.mocked(invoke)).toHaveBeenCalledTimes(2);

      // Meanwhile the section shows the previous snapshot: not blank, no error.
      expect(get(hostLoadStatus)).toBe(first);
      const pending = render(HostLoadSection).body;
      expect(pending).toContain('data-testid="host-load-sensor"');
      expect(pending).not.toContain("Reading host load");
      expect(pending).not.toContain('role="alert"');

      settle(next);
      await vi.advanceTimersByTimeAsync(0);
      expect(get(hostLoadStatus)).toBe(next);
      expect(failures).toEqual([]);

      // Settled, so the following tick reads again.
      await vi.advanceTimersByTimeAsync(4_000);
      expect(vi.mocked(invoke)).toHaveBeenCalledTimes(3);
    } finally {
      stop();
    }
  });

  it("backs off while the event loop is late and stops while the window is hidden", async () => {
    vi.useFakeTimers();
    vi.mocked(invoke).mockResolvedValue(hostLoadStatusFixture());
    let lag = 0;
    let hidden = false;
    const host: AdaptiveHost = { ...fakeHost(), isHidden: () => hidden };
    const reads = vi.fn();
    const stop = createAdaptiveTimer(() => { reads(); void refreshHostLoad(); }, 4_000, host, { readLag: () => lag });
    try {
      await vi.advanceTimersByTimeAsync(4_000);
      expect(reads).toHaveBeenCalledTimes(1);

      lag = 800;
      await vi.advanceTimersByTimeAsync(4_000); // the tick armed before the lag still fires
      expect(reads).toHaveBeenCalledTimes(2);
      await vi.advanceTimersByTimeAsync(4_000); // re-armed on the stretched period
      expect(reads).toHaveBeenCalledTimes(2);
      await vi.advanceTimersByTimeAsync(40_000);
      expect(reads.mock.calls.length).toBeGreaterThanOrEqual(3);

      hidden = true;
      await vi.advanceTimersByTimeAsync(0);
      const before = reads.mock.calls.length;
      await vi.advanceTimersByTimeAsync(300_000);
      expect(reads.mock.calls.length).toBe(before);
    } finally {
      stop();
    }
  });

  it("renders queued launches with position, priority, reason, and cancel action", async () => {
    const withQueue = {
      ...hostLoadStatusFixture(),
      launch_queue: [
        {
          ticket_id: "ticket-1",
          position: 1,
          priority: "interactive" as const,
          label: "Task handoff: Fix race",
          task_id: "task-1",
          run_id: "run-1",
          binding: "memory_pressure" as const,
          message: "memory pressure critical (kernel level 4)",
          waited_s: 21,
          enqueued_wall_ms: 1_700_000_000_000,
        },
      ],
    };
    vi.mocked(invoke).mockResolvedValueOnce(withQueue);
    await refreshHostLoad();
    const html = render(HostLoadSection).body;
    expect(html).toContain('data-testid="host-load-launch-queue"');
    expect(html).toContain("Queued launches");
    expect(html).toContain("1st");
    expect(html).toContain("Task handoff: Fix race");
    expect(html).toContain("Interactive");
    expect(html).toContain("Cancel");
  });
});
