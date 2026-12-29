// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { EnterprisePolicyStatus } from "./types";

/** What an organization policy takes away from the Updates page, and why. */
export interface UpdateRestriction {
  /** No update may be checked for, staged or applied. */
  readonly updatesOff: boolean;
  /** The release channel cannot be changed. */
  readonly channelLocked: boolean;
  /** One plain sentence or two for the reader; empty when nothing is restricted. */
  readonly reason: string;
}

const UNRESTRICTED: UpdateRestriction = { updatesOff: false, channelLocked: false, reason: "" };

/** A reason from Rust ends as it was written; ours goes on with another sentence. */
function sentence(text: string): string {
  return /[.!?]$/.test(text) ? text : `${text}.`;
}

/**
 * Why the setting at `path` cannot be changed here, or "" when it can. As in
 * Rust, a rejected policy freezes every lockable setting: what it meant to
 * lock is not known.
 */
export function settingRestriction(status: EnterprisePolicyStatus | null, path: string): string {
  if (status?.state === "rejected") {
    return "Off, and can't be changed until an administrator fixes your organization's policy.";
  }
  return status?.locked_settings.some((setting) => setting.path === path)
    ? "Turned off by your organization."
    : "";
}

/**
 * The same precedence Rust applies in `desktop/updater.rs`: a rejected policy
 * and `updates_disabled` block everything, a pin alone fixes the channel.
 */
export function updateRestriction(status: EnterprisePolicyStatus | null): UpdateRestriction {
  if (!status) return UNRESTRICTED;
  const file = status.path ?? "the policy file";
  if (status.state === "rejected") {
    // The reason names the file when that matters, so it is not named twice.
    const failure = status.reason
      ? `Couldn't verify the policy file: ${sentence(status.reason)}`
      : `Couldn't verify ${file}.`;
    return {
      updatesOff: true,
      channelLocked: true,
      reason: `${failure} Updates are blocked until an administrator fixes it.`,
    };
  }
  if (status.updates_disabled) {
    return { updatesOff: true, channelLocked: true, reason: `Updates are turned off in ${file}.` };
  }
  if (status.pinned_channel) {
    return {
      updatesOff: false,
      channelLocked: true,
      reason: `The release channel is fixed to ${status.pinned_channel} in ${file}.`,
    };
  }
  return UNRESTRICTED;
}
