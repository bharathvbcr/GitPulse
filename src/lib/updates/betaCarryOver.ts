// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { updateRestriction } from "../enterprise/restrictions";
import { enterprisePolicyStore, loadEnterprisePolicy } from "../stores/enterprisePolicyStore";
import { interfaceStore } from "../stores/interfaceStore";
import { setUpdaterChannel, type UpdaterChannelStatus } from "./updaterClient";

/**
 * Set once this install's preference has been settled with Rust's channel.
 * Apart from the preferences, which travel between machines: the channel is
 * this machine's.
 */
export const BETA_CARRIED_KEY = "gitpulse.updates.beta-carried";

let carrying: Promise<UpdaterChannelStatus> | null = null;

function settled(): boolean {
  try {
    return globalThis.localStorage?.getItem(BETA_CARRIED_KEY) === "1";
  } catch {
    return false;
  }
}

function settle(): void {
  try {
    globalThis.localStorage?.setItem(BETA_CARRIED_KEY, "1");
  } catch {
    // Without storage the preference did not survive either: nothing to carry.
  }
}

/**
 * Carries "Include beta releases" over to Rust, once. Builds before Rust kept
 * the channel wrote only the preference, so Rust still answers the default it
 * never was told otherwise, and following it would end the person's betas
 * without a word. Call it on a status just read, before the preference follows
 * it; the answer is the status to follow. After the first time Rust wins.
 *
 * Rejects when Rust could not save the channel, so that the preference is left
 * as it is and the next read tries again. A channel an organization fixed is
 * final.
 */
export function carryBetaPreference(status: UpdaterChannelStatus): Promise<UpdaterChannelStatus> {
  if (carrying) return carrying;
  if (settled()) return Promise.resolve(status);
  if (!get(interfaceStore).includeBetaUpdates || status.channel !== "oss-stable") {
    settle();
    return Promise.resolve(status);
  }
  carrying = (async () => {
    await loadEnterprisePolicy();
    const locked = updateRestriction(get(enterprisePolicyStore).status).channelLocked;
    const next = locked ? status : await setUpdaterChannel("oss-beta");
    settle();
    return next;
  })().finally(() => {
    carrying = null;
  });
  return carrying;
}
