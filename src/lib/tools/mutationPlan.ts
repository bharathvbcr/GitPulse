/**
 * Shared confirmation helper for backend-enforced `MutationPlan` tokens.
 *
 * Mirrors `src-tauri/src/mutation_plan.rs`. Every onboarding write previews its
 * exact disk targets and commands from Rust, renders them inside the app's own
 * `askConfirm` dialog (never `window.confirm`, which returns null in
 * WKWebView), and submits the single-use `plan_id` only after approval.
 *
 * When a token expires or becomes stale while the user is reviewing the
 * dialog, the backend rejects it with `IpcErrorKind::MutationPlanInvalid`; this
 * helper refreshes the preview and prompts again instead of silently retrying
 * without consent.
 */

import { askConfirm as defaultAskConfirm } from "../stores/modalStore";
import { ipcErrorKind, readIpcError } from "../ipc/invoke";

/** Mirrors `MutationActionKind` in `src-tauri/src/mutation_plan.rs`. */
export type MutationActionKind = "append_line" | "install_binary" | "write_config";

export interface MutationTarget {
  path: string;
  action: MutationActionKind;
  command?: string | null;
  detail?: string | null;
}

export interface MutationPlan {
  plan_id: string;
  expires_at: string;
  summary: string;
  targets: MutationTarget[];
  requires_mutation: boolean;
}

const ACTION_LABELS: Record<MutationActionKind, string> = {
  append_line: "Append to file",
  install_binary: "Install binary",
  write_config: "Update config",
};

/**
 * Format a `MutationPlan` into readable multi-line text for `askConfirm`,
 * listing every target path and command the backend previewed.
 */
export function formatMutationPlanMessage(
  plan: MutationPlan,
  refreshNotice?: string | null,
): string {
  const lines: string[] = [];
  if (refreshNotice) {
    lines.push(refreshNotice, "");
  }
  lines.push(plan.summary);
  if (plan.targets.length > 0) {
    lines.push("", "Planned changes:");
    for (const target of plan.targets) {
      const label = ACTION_LABELS[target.action] ?? target.action;
      lines.push(`• ${label}: ${target.path}`);
      if (target.detail) {
        lines.push(`  ${target.detail}`);
      }
      if (target.command) {
        lines.push(`  Command: ${target.command}`);
      }
    }
  } else {
    lines.push("", "No files need to be modified.");
  }
  return lines.join("\n");
}

export interface MutationPlanConfirmOptions<T> {
  title: string;
  confirmLabel?: string;
  cancelLabel?: string;
  destructive?: boolean;
  /** Request a fresh dry-run `MutationPlan` from the Rust backend. */
  fetchPlan: () => Promise<MutationPlan>;
  /** Submit the approved single-use `plan_id` to the mutating command. */
  execute: (planId: string, plan: MutationPlan) => Promise<T>;
  /** Override `askConfirm` for unit tests. */
  askConfirm?: typeof defaultAskConfirm;
  /**
   * Maximum number of preview refreshes when the backend rejects a token with
   * `mutation_plan_invalid` (expired or stale state). Defaults to 1.
   */
  maxRefreshRetries?: number;
}

export type MutationPlanRunResult<T> =
  | { status: "completed"; result: T; plan: MutationPlan }
  | { status: "cancelled"; plan: MutationPlan };

/**
 * Preview a backend `MutationPlan`, confirm every target in `askConfirm`, and
 * execute with the verified `plan_id`. Refreshes and re-prompts if the token
 * expired or mismatched before confirmation.
 */
export async function confirmAndRunMutationPlan<T>(
  options: MutationPlanConfirmOptions<T>,
): Promise<MutationPlanRunResult<T>> {
  const confirm = options.askConfirm ?? defaultAskConfirm;
  const maxRetries = Math.max(0, options.maxRefreshRetries ?? 1);
  let refreshNotice: string | null = null;

  for (let attempt = 0; attempt <= maxRetries; attempt += 1) {
    const plan = await options.fetchPlan();
    const confirmed = await confirm({
      title: options.title,
      message: formatMutationPlanMessage(plan, refreshNotice),
      confirmLabel: options.confirmLabel ?? "Continue",
      cancelLabel: options.cancelLabel,
      destructive: options.destructive,
    });
    if (!confirmed) {
      return { status: "cancelled", plan };
    }
    try {
      const result = await options.execute(plan.plan_id, plan);
      return { status: "completed", result, plan };
    } catch (error) {
      if (ipcErrorKind(error) === "mutation_plan_invalid" && attempt < maxRetries) {
        refreshNotice =
          readIpcError(error)?.message ??
          "The previous preview expired or changed. Review the updated plan and confirm again.";
        continue;
      }
      throw error;
    }
  }

  throw new Error("Mutation plan confirmation exhausted refresh retries");
}
