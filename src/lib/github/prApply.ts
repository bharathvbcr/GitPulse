// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "@tauri-apps/api/core";
import type { PrExecuteRequest, PrExecuteResult } from "./types";

/**
 * Applies an approved, hash-pinned PR dry-run plan through the trust-gated
 * `cmd_github_pr_apply_plan` Tauri IPC command.
 */
export async function applyPrDryRunPlan(
  request: PrExecuteRequest,
): Promise<PrExecuteResult> {
  return invoke<PrExecuteResult>("cmd_github_pr_apply_plan", { request });
}
