// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The host and directory a connection check is about. */
export interface RemotePlace {
  readonly host: string;
  readonly dir: string;
}

/**
 * Whether the form offers to save `host` as a runner. Never where that is always
 * refused: one that is `saved` already, an OS without runners (`supported`), and
 * `user@host`, since a runner is named by an ssh config alias.
 */
export function offersSaveHost(host: string, saved: boolean, supported: boolean): boolean {
  return host.trim() !== "" && !host.includes("@") && !saved && supported;
}

/**
 * Checks the place the form shows now. The fields stay editable while the host
 * is asked (up to 20 s), and an answer about another place says nothing about
 * the one shown by then: it is dropped (`null`), so it can neither approve nor
 * refuse a host that was never checked.
 */
export async function checkRemote<P>(
  shown: () => RemotePlace,
  probe: (host: string, dir: string) => Promise<P>,
): Promise<{ readonly probe: P } | { readonly error: string } | null> {
  const asked = shown();
  const current = () => {
    const now = shown();
    return now.host === asked.host && now.dir === asked.dir;
  };
  try {
    const answer = await probe(asked.host, asked.dir);
    return current() ? { probe: answer } : null;
  } catch (e) {
    return current() ? { error: e instanceof Error ? e.message : String(e) } : null;
  }
}
