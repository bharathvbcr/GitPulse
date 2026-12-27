// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { FloorTrustLevel, IsolationPosture } from "../isolation/types";

/**
 * TypeScript wire contracts mirroring `src-tauri/src/enterprise_status.rs`
 * and, for `LockedSetting`, `src-tauri/src/enterprise_policy/locks.rs`.
 */

/**
 * `rejected`: a policy file exists but failed verification, so updates are
 * blocked and lockable settings cannot be changed. `unsupported`: this
 * platform has no managed directory to read one from.
 */
export type EnterprisePolicyState = "unmanaged" | "managed" | "rejected" | "unsupported";

export interface LockedSetting {
  path: string;
  label: string;
  value: string;
}

export interface EnterpriseFloorStatus {
  trust_level: FloorTrustLevel;
  org_id: string | null;
  min_posture: string | null;
  violations: string[];
  /** Why the floor could not be verified; new sessions are blocked while set. */
  error: string | null;
}

export interface EnterprisePolicyStatus {
  state: EnterprisePolicyState;
  path: string | null;
  searched_paths: string[];
  reason: string | null;
  updates_disabled: boolean;
  pinned_channel: string | null;
  custom_update_base_url: string | null;
  locked_settings: LockedSetting[];
  /** Policy entries that are not enforced: unknown keys and bad values. */
  problems: string[];
  floor: EnterpriseFloorStatus;
}

export const POSTURE_LABELS: Record<IsolationPosture, string> = {
  native: "Native",
  contained: "Contained",
  container: "Container",
};

/** The name Settings gives a posture; a value this build does not know as sent. */
export function postureLabel(posture: string): string {
  return posture in POSTURE_LABELS ? POSTURE_LABELS[posture as IsolationPosture] : posture;
}
