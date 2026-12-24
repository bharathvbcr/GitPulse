// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * `key` with the repository path in it changed from `from` to `to`, or null when
 * it is another repository's. The drafts and review comments use such keys:
 * `<kind>:<path>`, followed by nothing, by NUL or by `:`.
 */
export function movedPathKey(key: string, from: string, to: string): string | null {
  const at = key.indexOf(`:${from}`);
  if (at < 0) return null;
  const rest = key.slice(at + 1 + from.length);
  return rest === "" || rest[0] === "\u0000" || rest[0] === ":" ? `${key.slice(0, at + 1)}${to}${rest}` : null;
}
