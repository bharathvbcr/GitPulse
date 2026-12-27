// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable, type Readable } from "svelte/store";
import type { EnterprisePolicyState, EnterprisePolicyStatus } from "../enterprise/types";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { formatError } from "../ui/formatError";

export interface EnterprisePolicyStoreState {
  /** The last answer from Rust; null until one, and after a read that failed. */
  status: EnterprisePolicyStatus | null;
  loading: boolean;
  /** Why the policy could not be read. Never the same thing as "unmanaged". */
  error: string | null;
}

const INITIAL_STATE: EnterprisePolicyStoreState = { status: null, loading: false, error: null };

const POLICY_STATES: readonly EnterprisePolicyState[] = [
  "unmanaged",
  "managed",
  "rejected",
  "unsupported",
];

const store = writable<EnterprisePolicyStoreState>(INITIAL_STATE);
let pending: Promise<void> | null = null;

export const enterprisePolicyStore: Readable<EnterprisePolicyStoreState> = {
  subscribe: store.subscribe,
};

export function resetEnterprisePolicyStore(): void {
  pending = null;
  store.set(INITIAL_STATE);
}

async function read(): Promise<void> {
  store.update((s) => ({ ...s, loading: true }));
  try {
    const status = await invoke<EnterprisePolicyStatus | null>("cmd_enterprise_policy_status");
    // An answer this build cannot read must not render as "no policy".
    if (!status || !POLICY_STATES.includes(status.state)) {
      throw new Error("Waylode did not get an answer it understands.");
    }
    store.set({ status, loading: false, error: null });
  } catch (error) {
    store.set({ status: null, loading: false, error: formatError(error) });
  }
}

/** Reads the policy; a call made while one is running shares its answer. */
export function loadEnterprisePolicy(): Promise<void> {
  if (!isTauri()) return Promise.resolve();
  if (!pending) {
    const run = read().finally(() => {
      if (pending === run) pending = null;
    });
    pending = run;
  }
  return pending;
}

/** Opens the policy console, which Waylode serves on this machine, in the browser. */
export function openEnterpriseConsole(): Promise<void> {
  return invoke<void>("cmd_enterprise_console_open");
}
