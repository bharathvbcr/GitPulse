// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The ordinary programs Waylode works with (Git, GitHub CLI, compilers, agent
 * CLIs), as `src-tauri/src/tool_install/runtime_catalog.rs` finds them. Commands
 * come from there: nothing here is ever sent as part of one.
 */
import { invoke } from "../ipc/invoke";

const RUNTIME_DEP_IDS = ["git", "gh", "cargo", "c_compiler", "go", "bwrap", "claude", "codex"] as const;

export type RuntimeDepId = (typeof RUNTIME_DEP_IDS)[number];

export function isRuntimeDepId(name: string): name is RuntimeDepId {
  return (RUNTIME_DEP_IDS as readonly string[]).includes(name);
}

export type RuntimeInstallResult = "installed" | "opened" | "declined" | "cancelled" | "failed";

export interface RuntimeDepPlan {
  command: string | null;
  runnable: boolean;
  /** Why it is only to be copied; null exactly when `runnable`. */
  manual_reason: string | null;
}

export interface RuntimeDepStatus {
  id: RuntimeDepId;
  label: string;
  purpose: string;
  /** False only when nothing by that name was found. */
  found: boolean;
  /** Found, and usable as far as was checked. */
  satisfies: boolean;
  path: string | null;
  version: string | null;
  note: string | null;
  plan: RuntimeDepPlan;
}

export interface RuntimeDepsPreflightReport {
  dependencies: RuntimeDepStatus[];
}

export interface RuntimeDepInstallOutcome {
  dep: RuntimeDepId;
  result: RuntimeInstallResult;
  reason: string | null;
  /** Probed again after an installer ran; null when none did. */
  status: RuntimeDepStatus | null;
}

export async function getRuntimeDeps(): Promise<RuntimeDepsPreflightReport> {
  return invoke<RuntimeDepsPreflightReport>("cmd_runtime_deps_preflight");
}

/** Asks in a dialog the system draws; a No comes back as `declined`. */
export async function runRuntimeDepInstall(dep: RuntimeDepId): Promise<RuntimeDepInstallOutcome> {
  return invoke<RuntimeDepInstallOutcome>("cmd_runtime_dep_install_run", { dep });
}

export async function cancelRuntimeDepInstall(): Promise<void> {
  return invoke<void>("cmd_runtime_dep_install_cancel");
}

/** The ones that need something first, each group in the order it came. */
export function missingFirst(deps: readonly RuntimeDepStatus[]): RuntimeDepStatus[] {
  return [...deps.filter((dep) => !dep.satisfies), ...deps.filter((dep) => dep.satisfies)];
}

/** `report` with the row for `next` replaced. */
export function withStatus(
  report: RuntimeDepsPreflightReport | null,
  next: RuntimeDepStatus | null,
): RuntimeDepsPreflightReport | null {
  if (!report || !next) return report;
  return { dependencies: report.dependencies.map((dep) => (dep.id === next.id ? next : dep)) };
}

/** What a row says beside its name. */
export function runtimeDepState(dep: RuntimeDepStatus): string {
  if (!dep.found) return "Not found";
  if (!dep.satisfies) return "Needs attention";
  return dep.version ? `Found · ${dep.version}` : "Found";
}
