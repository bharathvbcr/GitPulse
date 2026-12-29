// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readPushDestination } from "../github/prActions";
import type { MutationOutcome, MutationTarget } from "../repos/storeTypes";
import { askConfirm } from "../stores/modalStore";
import { repoStore } from "../stores/repoStore";

/**
 * Pushes one named branch. Where the host would refuse to publish it unasked,
 * because more than one remote could be meant, the person is shown where it
 * goes and the push is held to that. `null` when they said no. `target` is taken
 * before the question, so a tab switch under the dialog cannot redirect the push.
 */
export async function pushNamedBranch(
  name: string,
  target: MutationTarget | null = repoStore.captureTarget(),
): Promise<MutationOutcome | null> {
  const plain = () => repoStore.push(undefined, name, false, target);
  if (!target) return plain();
  const clear = await readPushDestination(target.path, name, true).then(() => true, () => false);
  if (clear) return plain();
  // With no destination to show, the plain push is refused too, and says why.
  const to = await readPushDestination(target.path, name).catch(() => null);
  if (!to) return plain();
  const confirmed = await askConfirm({
    title: `Push ${name}?`,
    message:
      `It is not clear which remote ${name} belongs to: it may have none of its own, and the checked-out branch may use another. ` +
      `Waylode pushes ${name} to ${to.remote} (${to.url}).`,
    confirmLabel: `Push to ${to.remote}`,
  });
  return confirmed ? repoStore.push(to.remote, name, false, target, to) : null;
}
