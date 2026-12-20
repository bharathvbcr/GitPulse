// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The sentence shown to the person when part of the mods machinery fails: what could not be done, and why. */
export function modsFailureMessage(what: string, error: unknown): string {
  const detail = (error instanceof Error ? error.message : String(error)).trim();
  return detail ? `Mods couldn't ${what}. ${detail}` : `Mods couldn't ${what}.`;
}
