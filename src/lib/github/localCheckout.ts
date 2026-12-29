// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readWriteTarget } from "./prActions";

/**
 * The checkouts among `paths` by the GitHub repository each works with, as
 * `repositoryRef` names it in lower case. The first of two for one repository
 * is kept.
 *
 * It is read from the checkout's remotes. A folder called `web` may be a clone
 * of any repository of that name, where the same pull request number is another
 * pull request. A checkout whose remote cannot be read is left out.
 */
export async function checkoutsByRepository(
  paths: readonly string[],
  read: (path: string) => Promise<{ repository: string }> = readWriteTarget,
): Promise<ReadonlyMap<string, string>> {
  const targets = await Promise.all(
    paths.map(async (path) => ({ path, target: await read(path).catch(() => null) })),
  );
  const found = new Map<string, string>();
  for (const { path, target } of targets) {
    const key = target?.repository.toLowerCase();
    if (key && !found.has(key)) found.set(key, path);
  }
  return found;
}
