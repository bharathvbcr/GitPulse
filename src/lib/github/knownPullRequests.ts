// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The pull requests a checkout's text may refer to, as a store.
 *
 * It changes only when the set of numbers does. Reads land once a minute with
 * new ages and check states, and each change re-renders every message on
 * screen, which would drop a selection the reader is making.
 */

import { derived, readable, type Readable } from "svelte/store";
import { isCaseInsensitiveFs } from "../repos/paths";
import { repoStore } from "../stores/repoStore";
import { knownPullRequests, knownSignature, type KnownPullRequests } from "./pullRequestRefs";
import { pullRequestReads, readForCheckout } from "./pullRequestReads";

const NONE: Readable<KnownPullRequests | null> = readable(null);

export function knownFor(repoPath: string | null | undefined): Readable<KnownPullRequests | null> {
  if (!repoPath) return NONE;
  let signature = "";
  // `derived` publishes an object even when it is the same one, so equal
  // answers are swallowed here instead.
  return derived<[typeof pullRequestReads, typeof repoStore.openTabs], KnownPullRequests | null>(
    [pullRequestReads, repoStore.openTabs],
    ([reads, tabs], set) => {
      const next = knownPullRequests(
        repoPath,
        readForCheckout(reads, repoPath, tabs, { caseInsensitive: isCaseInsensitiveFs() }),
      );
      const nextSignature = knownSignature(next);
      if (nextSignature === signature) return;
      signature = nextSignature;
      set(next);
    },
    null,
  );
}
