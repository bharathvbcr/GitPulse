// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What the commit signing setting shows and saves. */

import type { GitSigningSettings, IsolationPolicy, SigningFormat } from "./types";

/** The fields of the form, as read from git and then edited. */
export interface SigningChoice {
  format: SigningFormat;
  program: string;
  signing_key: string;
}

export function signingStatus(policy: IsolationPolicy): string {
  if (!policy.scoped_git_signing) return "Off. Sandboxed sessions do not sign.";
  const profile = policy.host_signing_profile;
  if (!profile?.program || !profile.program_sha256) {
    return "On, but no program and key are confirmed: commits that need a signature fail.";
  }
  let key = profile.signing_key || "gpg's default key";
  if (profile.format === "ssh") key = `key file ${profile.signing_key}`;
  return `On: ${profile.program}, ${key}, ${profile.format}.`;
}

/** The form for what git's settings say, or null for a format that cannot be used. */
export function signingChoice(read: GitSigningSettings): SigningChoice | null {
  if (read.format !== "openpgp" && read.format !== "ssh") return null;
  return { format: read.format, program: read.program, signing_key: read.signing_key };
}

/**
 * `policy` signing with `choice`. No digest is sent: the app takes it from the
 * program itself, and asks before saving it.
 */
export function withSigning(policy: IsolationPolicy, choice: SigningChoice): IsolationPolicy {
  return {
    ...policy,
    scoped_git_signing: true,
    host_signing_profile: {
      format: choice.format,
      signing_key: choice.signing_key.trim(),
      program: choice.program.trim(),
    },
  };
}

export function withoutSigning(policy: IsolationPolicy): IsolationPolicy {
  const rest: IsolationPolicy = { ...policy };
  delete rest.host_signing_profile;
  return { ...rest, scoped_git_signing: false };
}
