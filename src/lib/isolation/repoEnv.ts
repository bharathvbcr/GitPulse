// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { IsolationPolicy } from "./types";

/** Whether sessions in the repository with this shared Git directory may read `.env` files. */
export function mayReadRepoEnv(policy: IsolationPolicy, commonDir: string): boolean {
  return (policy.repo_env_readable ?? []).includes(commonDir);
}

/** `policy` with that repository excepted from hiding, or no longer. */
export function withRepoEnvReadable(
  policy: IsolationPolicy,
  commonDir: string,
  readable: boolean,
): IsolationPolicy {
  const others = (policy.repo_env_readable ?? []).filter((dir) => dir !== commonDir);
  return { ...policy, repo_env_readable: readable ? [...others, commonDir] : others };
}
