import { describe, expect, it, vi } from "vitest";
import {
  createSessionPreflightStore,
  dockPreflightSummary,
  installedLaunchers,
  launcherByBackend,
  launcherById,
  maviReadinessHeadline,
  preferredLauncher,
  type SessionPreflight,
} from "./sessionPreflight.svelte";
import {
  announceTrustExtended,
  announceTrustGranted,
  announceTrustRevoked,
} from "../repos/trustExtension";

function samplePreflight(overrides: Partial<SessionPreflight> = {}): SessionPreflight {
  return {
    repo_path: "/repos/demo",
    trusted: false,
    trust: {
      path: "/repos/demo",
      git_dir: "/repos/demo/.git",
      common_dir: "/repos/demo/.git",
      identity: "demo",
      scope: "inert",
      worktrees: 1,
    },
    launchers: [
      {
        id: "claude",
        label: "Claude Code",
        backend: "claude",
        binary: "claude",
        installed: false,
        reason: "claude not found on PATH",
      },
      {
        id: "codex",
        label: "Codex",
        backend: "codex",
        binary: "codex",
        installed: true,
        resolved_path: "/usr/local/bin/codex",
      },
      {
        id: "agy",
        label: "Antigravity",
        backend: "agy",
        binary: "agy",
        installed: false,
        reason: "agy not found on PATH",
      },
      {
        id: "acp:opencode",
        label: "OpenCode",
        backend: "acp",
        binary: "opencode",
        installed: true,
        resolved_path: "/usr/local/bin/opencode",
        launcher_id: "opencode",
      },
    ],
    recommended_id: "codex",
    ...overrides,
  };
}

describe("sessionPreflight pure helpers", () => {
  it("filters installed launchers and looks up by id and backend", () => {
    const data = samplePreflight();
    expect(installedLaunchers(data).map((l) => l.id)).toEqual(["codex", "acp:opencode"]);
    expect(launcherById(data, "codex")?.resolved_path).toBe("/usr/local/bin/codex");
    expect(launcherByBackend(data, "acp", "opencode")?.id).toBe("acp:opencode");
    expect(launcherByBackend(data, "claude")?.installed).toBe(false);
  });

  it("picks the preferred installed launcher, falling back to recommended_id", () => {
    const data = samplePreflight();
    expect(preferredLauncher(data, "acp:opencode")?.id).toBe("acp:opencode");
    expect(preferredLauncher(data, "claude")?.id).toBe("codex");
    expect(preferredLauncher(data)?.id).toBe("codex");

    const noneInstalled = samplePreflight({
      launchers: data.launchers.map((l) => ({ ...l, installed: false })),
      recommended_id: undefined,
    });
    expect(preferredLauncher(noneInstalled)).toBeNull();
  });

  it("formats dock summary and Mavi readiness headline accurately", () => {
    const untrusted = samplePreflight();
    expect(dockPreflightSummary(untrusted)).toEqual({
      untrusted: true,
      installedCount: 2,
      totalCount: 4,
      installedNames: ["Codex", "OpenCode"],
      label: "Untrusted · 2 agents installed",
    });
    expect(maviReadinessHeadline(untrusted)).toBe(
      "Read-only repository · 2 local agents ready (Codex, OpenCode)",
    );

    const trusted = samplePreflight({ trusted: true });
    expect(dockPreflightSummary(trusted)?.label).toBe("2 agents installed");

    const zeroAgents = samplePreflight({
      launchers: untrusted.launchers.map((l) => ({ ...l, installed: false })),
    });
    expect(dockPreflightSummary(zeroAgents)?.label).toBe("Untrusted · no agents installed");
    expect(maviReadinessHeadline(zeroAgents)).toBe(
      "Read-only repository · No local agent CLIs found on PATH",
    );
  });
});

describe("createSessionPreflightStore", () => {
  it("caches per repository and deduplicates concurrent loads", async () => {
    let resolveFirst: ((value: SessionPreflight) => void) | null = null;
    const invokeFn = vi.fn(
      () =>
        new Promise<SessionPreflight>((resolve) => {
          resolveFirst = resolve;
        }),
    );

    const store = createSessionPreflightStore({ invokeFn: invokeFn as never });
    const p1 = store.load("/repos/demo");
    const p2 = store.load("/repos/demo/");
    expect(invokeFn).toHaveBeenCalledTimes(1);
    expect(store.read("/repos/demo").status).toBe("loading");

    const payload = samplePreflight();
    resolveFirst!(payload);
    expect(await p1).toEqual(payload);
    expect(await p2).toEqual(payload);
    expect(store.read("/repos/demo").status).toBe("ready");

    // Subsequent non-forced load returns cached entry without another IPC call.
    expect(await store.load("/repos/demo")).toEqual(payload);
    expect(invokeFn).toHaveBeenCalledTimes(1);
    store.dispose();
  });

  it("refreshes automatically when trust is granted, extended, or revoked", async () => {
    let trusted = false;
    const invokeFn = vi.fn(async () => samplePreflight({ trusted }));
    const requestTrustFn = vi.fn(async () => {
      trusted = true;
      announceTrustGranted("/repos/demo");
      return "/repos/demo";
    });

    const store = createSessionPreflightStore({
      invokeFn: invokeFn as never,
      requestTrustFn: requestTrustFn as never,
    });

    await store.load("/repos/demo");
    expect(store.read("/repos/demo").data?.trusted).toBe(false);
    expect(invokeFn).toHaveBeenCalledTimes(1);

    // Approving trust triggers refresh and flips cached trusted state to true.
    const approved = await store.approveTrust("/repos/demo", "Trust");
    expect(approved).toBe("/repos/demo");
    expect(store.read("/repos/demo").data?.trusted).toBe(true);

    // Extending trust refreshes matching repo.
    const callsBeforeExtend = invokeFn.mock.calls.length;
    announceTrustExtended();
    await vi.waitFor(() => {
      expect(invokeFn.mock.calls.length).toBeGreaterThan(callsBeforeExtend);
    });

    // Revoking trust flips cached trusted state back to false.
    trusted = false;
    announceTrustRevoked("/repos/demo");
    await vi.waitFor(() => {
      expect(store.read("/repos/demo").data?.trusted).toBe(false);
    });

    // Revoking an unrelated repo does not trigger an extra reload.
    const callsBeforeOther = invokeFn.mock.calls.length;
    announceTrustRevoked("/repos/other");
    await Promise.resolve();
    expect(invokeFn.mock.calls.length).toBe(callsBeforeOther);

    store.dispose();
  });

  it("captures IPC errors cleanly without crashing", async () => {
    const invokeFn = vi.fn(async () => {
      throw new Error("preflight failed");
    });
    const store = createSessionPreflightStore({ invokeFn: invokeFn as never });
    const result = await store.load("/repos/demo");
    expect(result).toBeNull();
    expect(store.read("/repos/demo").status).toBe("error");
    expect(store.read("/repos/demo").error).toBe("preflight failed");
    store.dispose();
  });
});
