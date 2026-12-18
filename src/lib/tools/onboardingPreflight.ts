/**
 * Unified runtime dependency preflight and confirmed package-manager installer client.
 *
 * Mirrors `src-tauri/src/tool_install/runtime_catalog.rs`. All install commands
 * are resolved exclusively from backend catalog constants; the frontend requests
 * a dry-run preview via `getRuntimeDepInstallPlan` before invoking
 * `runRuntimeDepInstall(dep, true)`.
 */
import { invoke } from "../ipc/invoke";

export type RuntimeDepId =
  | "git"
  | "gh"
  | "cargo"
  | "c_compiler"
  | "go"
  | "bwrap"
  | "claude"
  | "codex";

export type RuntimeDepGroup =
  | "core_vcs"
  | "build_toolchains"
  | "sandbox"
  | "coding_agents";

export interface RuntimeDepStatus {
  id: RuntimeDepId;
  label: string;
  group: RuntimeDepGroup;
  optional: boolean;
  found: boolean;
  satisfies: boolean;
  path: string | null;
  version: string | null;
  note: string | null;
  copy_command: string;
  path_guidance: string | null;
}

export interface RuntimeDepsPreflightReport {
  host_os: string;
  dependencies: RuntimeDepStatus[];
  core_ready: boolean;
}

export interface RuntimeDepInstallPlan {
  dep: RuntimeDepId;
  label: string;
  host_os: string;
  package_manager: string;
  argv: string[];
  display_command: string;
  copy_command: string;
  requires_elevation: boolean;
  can_execute: boolean;
  unavailable_reason: string | null;
  modifies_shell_rc: boolean;
  path_guidance: string | null;
}

export interface RuntimeDepInstallOutcome {
  dep: RuntimeDepId;
  ok: boolean;
  command: string;
  package_manager: string;
  exit_code: number | null;
  stdout: string;
  stderr: string;
  timed_out: boolean;
  cancelled: boolean;
  reason: string | null;
  status: RuntimeDepStatus;
  path_guidance: string | null;
}

export interface RuntimeDepGroupSection {
  id: RuntimeDepGroup;
  title: string;
  optional: boolean;
  items: RuntimeDepStatus[];
}

const GROUP_ORDER: ReadonlyArray<{ id: RuntimeDepGroup; title: string; optional: boolean }> = [
  { id: "core_vcs", title: "Core VCS & Forge", optional: false },
  { id: "build_toolchains", title: "Build Toolchains", optional: false },
  { id: "sandbox", title: "Linux Sandbox", optional: false },
  { id: "coding_agents", title: "Coding Agents (Optional)", optional: true },
];

/** Query read-only preflight status for all core runtime dependencies on the host OS. */
export function getRuntimeDepsPreflight(): Promise<RuntimeDepsPreflightReport> {
  return invoke<RuntimeDepsPreflightReport>("cmd_runtime_deps_preflight");
}

/** Request a structured dry-run install plan without executing any subprocess. */
export function getRuntimeDepInstallPlan(dep: RuntimeDepId): Promise<RuntimeDepInstallPlan> {
  return invoke<RuntimeDepInstallPlan>("cmd_runtime_dep_install_plan", { dep });
}

/**
 * Execute the backend-vetted install plan for `dep`.
 *
 * Requires `confirmed === true` after the user reviews the dry-run preview;
 * the backend fails closed if `confirmed` is false.
 */
export function runRuntimeDepInstall(
  dep: RuntimeDepId,
  confirmed: boolean,
): Promise<RuntimeDepInstallOutcome> {
  return invoke<RuntimeDepInstallOutcome>("cmd_runtime_dep_install_run", {
    dep,
    confirmed,
  });
}

/** Request best-effort cancellation of any in-flight runtime dependency install. */
export function cancelRuntimeDepInstall(): Promise<void> {
  return invoke<void>("cmd_runtime_dep_install_cancel");
}

/** Group dependencies into ordered UI sections, omitting empty groups (e.g. Linux Sandbox on macOS/Windows). */
export function groupRuntimeDependencies(
  dependencies: RuntimeDepStatus[],
): RuntimeDepGroupSection[] {
  const sections: RuntimeDepGroupSection[] = [];
  for (const meta of GROUP_ORDER) {
    const items = dependencies.filter((d) => d.group === meta.id);
    if (items.length > 0) {
      sections.push({
        id: meta.id,
        title: meta.title,
        optional: meta.optional,
        items,
      });
    }
  }
  return sections;
}

/** Concise group-header status badge matching the onboarding preflight layout. */
export function groupStatusSummary(
  section: RuntimeDepGroupSection,
  installingDep: RuntimeDepId | null,
): { text: string; tone: "ok" | "warn" | "neutral" } {
  const installingCount = section.items.filter((d) => d.id === installingDep).length;
  const readyCount = section.items.filter((d) => d.satisfies).length;
  const total = section.items.length;

  if (section.optional) {
    if (installingCount > 0) {
      return { text: `${installingCount} installing`, tone: "warn" };
    }
    if (readyCount === total) {
      return { text: `${readyCount}/${total} ready`, tone: "ok" };
    }
    return { text: "optional", tone: "neutral" };
  }

  if (readyCount === total && installingCount === 0) {
    return { text: `${readyCount}/${total} ready`, tone: "ok" };
  }

  const missingNotInstalling = section.items.filter(
    (d) => !d.satisfies && d.id !== installingDep,
  ).length;
  const parts: string[] = [];
  if (installingCount > 0) {
    parts.push(`${installingCount} installing`);
  }
  if (missingNotInstalling > 0) {
    parts.push(`${missingNotInstalling} action required`);
  }
  return {
    text: parts.length > 0 ? parts.join(" · ") : `${readyCount}/${total} ready`,
    tone: "warn",
  };
}
