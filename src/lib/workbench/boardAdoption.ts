// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { request } from "./client";

/** The host's codes while it copies the board of an earlier version, and when that failed (`workbench/intake.rs`). */
const COPYING = "board_adopting", FAILED = "board_not_adopted";
const ASK_AGAIN_MS = 1_000;

/** Some commands reject with the host's plain object, not a `WorkbenchError`. */
const coded = (cause: unknown, code: string) => typeof cause === "object" && cause !== null && "code" in cause && cause.code === code;
export const boardNotBroughtOver = (cause: unknown) => coded(cause, FAILED);

/** Lets the host try a failed copy again; the next read starts it. */
export async function retryBringingOver(): Promise<void> { await request("board.retry", {}); }

/**
 * `read`, asked again every second while the host is still copying the board of
 * an earlier version. `waiting` hears when that starts and ends. Gives up with
 * the host's answer once `wanted` says nobody is waiting any more.
 */
export async function onceBroughtOver<T>(read: () => Promise<T>, wanted: () => boolean, waiting: (on: boolean) => void): Promise<T> {
  let said = false;
  try {
    for (;;) {
      try { return await read(); }
      catch (cause) {
        if (!coded(cause, COPYING) || !wanted()) throw cause;
        if (!said) { said = true; waiting(true); }
        await new Promise((resolve) => setTimeout(resolve, ASK_AGAIN_MS));
        if (!wanted()) throw cause;
      }
    }
  } finally { if (said && wanted()) waiting(false); }
}
