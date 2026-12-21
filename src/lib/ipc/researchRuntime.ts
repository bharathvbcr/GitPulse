// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "./invoke";

/** Status of a single double-gated Waylode research prototype. */
export interface ResearchStudyStatus {
  study_id: string;
  feature: string;
  env_var: string;
  compiled: boolean;
  runtime_enabled: boolean;
  active: boolean;
  soak_records: number;
  fallback_count: number;
}

/** Snapshot of all registered research prototypes and optional soak ledger metrics. */
export interface ResearchRuntimeStatus {
  studies: ResearchStudyStatus[];
  soak_ledger_path: string | null;
  total_soak_records: number;
}

/** Queries compiled features, active runtime env guards, and soak ledger counts. */
export async function getResearchRuntimeStatus(
  repoPath?: string,
): Promise<ResearchRuntimeStatus> {
  return invoke<ResearchRuntimeStatus>("cmd_research_runtime_status", {
    repoPath: repoPath ?? null,
  });
}
