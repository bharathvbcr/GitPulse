// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Opening an address GitHub gave us, in the browser. */

import { openExternal } from "../desktop/openExternal";
import { toastStore } from "../stores/toastStore";

/** The address when it is a web page; null for anything a payload could smuggle in. */
export function webAddress(url: string): string | null {
  return /^https?:\/\//i.test(url) ? url : null;
}

/** Opens a web address, and says so when nothing opened. */
export async function openWebAddress(url: string): Promise<void> {
  const address = webAddress(url);
  try {
    if (!address) throw new Error("Not a web address");
    await openExternal(address);
  } catch {
    toastStore.error("Couldn't open the page in your browser.");
  }
}
