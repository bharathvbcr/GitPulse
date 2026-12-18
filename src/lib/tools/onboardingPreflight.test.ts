import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import {
  cancelRuntimeDepInstall,
  getRuntimeDepInstallPlan,
  getRuntimeDepsPreflight,
  groupRuntimeDependencies,
  groupStatusSummary,
  runRuntimeDepInstall,
  type RuntimeDepStatus,
} from "./onboardingPreflight";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

beforeEach(() => {
  vi.mocked(invoke).mockReset();
});

function makeDep(overrides: Partial<RuntimeDepStatus>): RuntimeDepStatus {
  return {
    id: "git",
    label: "Git",
    group: "core_vcs",
    optional: false,
    found: true,
    satisfies: true,
    path: "/usr/bin/git",
    version: "2.47.1",
    note: null,
    copy_command: "brew install git",
    path_guidance: null,
    ...overrides,
  };
}

describe("onboardingPreflight IPC wrappers", () => {
  it("invokes cmd_runtime_deps_preflight", async () => {
    vi.mocked(invoke).mockResolvedValue({ host_os: "macos", dependencies: [], core_ready: true });
    const res = await getRuntimeDepsPreflight();
    expect(invoke).toHaveBeenCalledWith("cmd_runtime_deps_preflight");
    expect(res.host_os).toBe("macos");
  });

  it("invokes cmd_runtime_dep_install_plan with dep id", async () => {
    vi.mocked(invoke).mockResolvedValue({
      dep: "go",
      display_command: "brew install go",
      can_execute: true,
    });
    const plan = await getRuntimeDepInstallPlan("go");
    expect(invoke).toHaveBeenCalledWith("cmd_runtime_dep_install_plan", { dep: "go" });
    expect(plan.display_command).toBe("brew install go");
  });

  it("invokes cmd_runtime_dep_install_run with dep id and explicit confirmed boolean", async () => {
    vi.mocked(invoke).mockResolvedValue({ dep: "go", ok: true });
    await runRuntimeDepInstall("go", true);
    expect(invoke).toHaveBeenCalledWith("cmd_runtime_dep_install_run", {
      dep: "go",
      confirmed: true,
    });
  });

  it("invokes cmd_runtime_dep_install_cancel", async () => {
    vi.mocked(invoke).mockResolvedValue(undefined);
    await cancelRuntimeDepInstall();
    expect(invoke).toHaveBeenCalledWith("cmd_runtime_dep_install_cancel");
  });
});

describe("groupRuntimeDependencies and groupStatusSummary", () => {
  it("orders groups and omits empty sandbox group on macOS", () => {
    const deps: RuntimeDepStatus[] = [
      makeDep({ id: "claude", label: "Claude Code", group: "coding_agents", optional: true, found: false, satisfies: false, path: null }),
      makeDep({ id: "go", label: "Go toolchain", group: "build_toolchains", found: false, satisfies: false, path: null }),
      makeDep({ id: "git", label: "Git", group: "core_vcs" }),
      makeDep({ id: "gh", label: "GitHub CLI", group: "core_vcs" }),
      makeDep({ id: "cargo", label: "Rust / Cargo", group: "build_toolchains", found: false, satisfies: false, path: null }),
    ];

    const groups = groupRuntimeDependencies(deps);
    expect(groups.map((g) => g.id)).toEqual(["core_vcs", "build_toolchains", "coding_agents"]);

    expect(groupStatusSummary(groups[0], null)).toEqual({ text: "2/2 ready", tone: "ok" });
    expect(groupStatusSummary(groups[1], "cargo")).toEqual({
      text: "1 installing · 1 action required",
      tone: "warn",
    });
    expect(groupStatusSummary(groups[2], null)).toEqual({ text: "optional", tone: "neutral" });
  });

  it("includes Linux Sandbox group when bwrap is present in the report", () => {
    const deps: RuntimeDepStatus[] = [
      makeDep({ id: "bwrap", label: "Bubblewrap (bwrap)", group: "sandbox", found: false, satisfies: false, path: null }),
    ];
    const groups = groupRuntimeDependencies(deps);
    expect(groups.map((g) => g.id)).toEqual(["sandbox"]);
    expect(groupStatusSummary(groups[0], null)).toEqual({
      text: "1 action required",
      tone: "warn",
    });
  });
});
