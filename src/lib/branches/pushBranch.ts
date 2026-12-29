// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readPushDestination } from "../github/prActions";
import type { MutationOutcome, MutationTarget } from "../repos/storeTypes";
import { askConfirm } from "../stores/modalStore";
import { repoStore } from "../stores/repoStore";
import { formatError } from "../ui/formatError";

/**
 * Pushes one named branch. Where the host would refuse to publish it unasked,
 * because more than one remote could be meant, the person is shown where it
 * goes, with what the host said, and the push is held to that. `null` when they
 * said no. `target` is taken before the question, so a tab switch under the
 * dialog cannot redirect the push.
 */
export async function pushNamedBranch(
  name: string,
  target: MutationTarget | null = repoStore.captureTarget(),
): Promise<MutationOutcome | null> {
  const plain = () => repoStore.push(undefined, name, false, target);
  if (!target) return plain();
  const refused = await readPushDestination(target.path, name, true).then(
    () => null,
    (error) => formatError(error, "branches"),
  );
  if (refused === null) return plain();
  // With no destination to show, the plain push is refused too, and says why.
  const to = await readPushDestination(target.path, name).catch(() => null);
  if (!to) return plain();
  const confirmed = await askConfirm({
    title: `Push ${name}?`,
    message: `${refused}\n\nOr push it from here: Waylode then pushes ${name} to ${to.remote} (${to.url}).`,
    confirmLabel: `Push to ${to.remote}`,
  });
  return confirmed ? repoStore.push(to.remote, name, false, target, to) : null;
}
