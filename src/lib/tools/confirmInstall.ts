import { askConfirm } from "../stores/modalStore";
import {
  getExternalToolInstallPlan,
  installExternalTool,
  type DevcouncilInAppPreset,
  type ExternalTool,
  type InstallOutcome,
  type InstallPlan,
  type InstallRung,
} from "./externalTools";

export interface ConfirmInstallDeps {
  askConfirm: typeof askConfirm;
  getExternalToolInstallPlan: typeof getExternalToolInstallPlan;
  installExternalTool: typeof installExternalTool;
}

const RUNG_DISPLAY: Record<InstallRung, string> = {
  already_on_path: "Already on PATH",
  prebuilt_release: "Prebuilt release",
  toolchain_remote: "Toolchain remote build",
  local_checkout: "Local source checkout",
};

function toolTitle(plan: InstallPlan): string {
  if (plan.tool === "devmap" && plan.preset === "analysis") {
    return "DevCouncil Analysis suite (Code Map, dcstore, dcverify, dcgrep)";
  }
  return plan.tool;
}

function planLines(plan: InstallPlan): string[] {
  const lines: string[] = [
    `${toolTitle(plan)} (${plan.selected_rung ? RUNG_DISPLAY[plan.selected_rung] : "unavailable"})`,
  ];
  const targets =
    plan.binary_paths.length > 0
      ? plan.binary_paths
      : plan.binary_path
        ? [plan.binary_path]
        : [];
  for (const target of targets) {
    lines.push(`- Binary: ${target}`);
  }
  if (plan.source_checkout) {
    lines.push(`- Source: ${plan.source_checkout}`);
  }
  if (plan.command) {
    lines.push(`- Command: ${plan.command}`);
  }
  return lines;
}

/** Formats the preview dialog body for a single tool install plan. */
export function formatInstallPlanConfirmText(plan: InstallPlan): string {
  return [
    "Waylode will install and record the following files:",
    "",
    ...planLines(plan),
    `- Config: ${plan.config_path}`,
    "",
    "Nothing is downloaded or written unless you confirm.",
  ].join("\n");
}

/** Formats one consolidated preview dialog body for a multi-tool stack install. */
export function formatInstallStackConfirmText(plans: readonly InstallPlan[]): string {
  const lines: string[] = [
    "Waylode will install and record the following files:",
    "",
  ];
  const configPaths = new Set<string>();
  for (const plan of plans) {
    lines.push(...planLines(plan), "");
    if (plan.config_path) configPaths.add(plan.config_path);
  }
  for (const cfg of configPaths) {
    lines.push(`- Config: ${cfg}`);
  }
  lines.push("", "Nothing is downloaded or written unless you confirm.");
  return lines.join("\n");
}

/**
 * Prompts once for a consolidated list of `InstallPlan`s via Waylode's in-app
 * `askConfirm` dialog. Returns `false` when canceled (zero disk writes).
 */
export async function confirmInstallPlans(
  plans: readonly InstallPlan[],
  deps: Pick<ConfirmInstallDeps, "askConfirm"> = { askConfirm },
): Promise<boolean> {
  if (plans.length === 0) return false;
  if (plans.length === 1) {
    const plan = plans[0];
    return deps.askConfirm({
      title: `Install ${toolTitle(plan)}?`,
      message: formatInstallPlanConfirmText(plan),
      confirmLabel: "Install",
    });
  }
  return deps.askConfirm({
    title: "Install DevCouncil & Manvi?",
    message: formatInstallStackConfirmText(plans),
    confirmLabel: "Install",
  });
}

/**
 * Loads a read-only `InstallPlan`, previews every target binary path, command,
 * and `tools.json` edit in Waylode's `askConfirm` dialog, and invokes
 * `installExternalTool` only after explicit user confirmation.
 *
 * Returns `null` when the user cancels (zero filesystem writes, no installer
 * spawned). Preserves `requestRepositoryTrust` inside `installExternalTool`
 * for `local_checkout` installs.
 */
export async function confirmAndInstall(
  tool: ExternalTool,
  rung?: InstallRung | null,
  preset?: DevcouncilInAppPreset | null,
  deps: ConfirmInstallDeps = {
    askConfirm,
    getExternalToolInstallPlan,
    installExternalTool,
  },
): Promise<InstallOutcome | null> {
  const plan = await deps.getExternalToolInstallPlan(tool, rung, preset);
  if (!plan.ready) {
    return {
      tool,
      ok: false,
      binary: null,
      lookup: null,
      version: null,
      source_used: plan.source_checkout,
      command: plan.command,
      exit_code: null,
      stdout: "",
      stderr: "",
      timed_out: false,
      cancelled: false,
      reason: plan.block ?? `No install option is available for ${tool}`,
      rung: plan.selected_rung,
    };
  }
  const confirmed = await confirmInstallPlans([plan], { askConfirm: deps.askConfirm });
  if (!confirmed) return null;
  return deps.installExternalTool(tool, rung ?? plan.selected_rung, preset);
}
