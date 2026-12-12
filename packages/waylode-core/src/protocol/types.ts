/**
 * Canonical wire types and runtime validators generated from
 * `src-tauri/crates/waylode-protocol/src/wire.rs` (`GPTF` v1).
 *
 * Pure TypeScript — zero Svelte, DOM, React Native, or Tauri imports.
 */

import {
  isApprovalDecisionKind,
  parseSignedApprovalDecision,
  parseSignedSteeringConfirm,
  type CapabilitySet,
  type SignedApprovalDecision,
  type SignedSteeringConfirm,
} from "./generated";

export * from "./generated";

export type ControlCapability = CapabilitySet;

export const isValidApprovalDecisionKind = isApprovalDecisionKind;

/**
 * Defense-in-depth boundary check rejecting `updatedInput`, `updatedPermissions`,
 * or any unknown key on a `SignedApprovalDecision` before transmission (Opus P0-4).
 */
export function assertCleanSignedApprovalDecision(
  candidate: unknown,
): asserts candidate is SignedApprovalDecision {
  parseSignedApprovalDecision(candidate, "SignedApprovalDecision");
}

/**
 * Defense-in-depth boundary check rejecting unexpected keys on `SignedSteeringConfirm`
 * before transmission (Opus review #23).
 */
export function assertCleanSignedSteeringConfirm(
  candidate: unknown,
): asserts candidate is SignedSteeringConfirm {
  const parsed = parseSignedSteeringConfirm(candidate, "SignedSteeringConfirm");
  if (!/^[0-9a-f]{64}$/.test(parsed.text_sha256)) {
    throw new Error("SignedSteeringConfirm.text_sha256 must be 64 lowercase hex chars");
  }
}
