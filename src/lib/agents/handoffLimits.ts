// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { AgentWorkHandoff } from "./inboxTypes";

/** Most paths named in one line; the rest are counted. */
const SHOWN_PATHS = 3;

const CLOSED: ReadonlySet<string> = new Set(["completed", "failed", "declined", "cancelled"]);

/** The time of day, with the date as well when that is not today. */
function when(ms: number, now: number): string {
  const at = new Date(ms);
  const time = at.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  if (at.toDateString() === new Date(now).toDateString()) return time;
  return `${at.toLocaleDateString(undefined, { day: "numeric", month: "short" })}, ${time}`;
}

/**
 * What a handoff limits its receiver to, in one line. Null when it limits nothing: it carries no
 * limits, is closed, or is an offer that can no longer be accepted.
 */
export function handoffLimitText(
  handoff: Pick<AgentWorkHandoff, "authority" | "status" | "lapsed">,
  now: number,
): string | null {
  const limit = handoff.authority;
  if (!limit || handoff.lapsed || CLOSED.has(handoff.status)) return null;
  const until = when(limit.expires_at_ms, now);
  // Past its end a limit holds nothing, also while the work is still open or blocked.
  if (limit.expires_at_ms <= now) return `Limits ended ${until}`;
  const paths = limit.paths ?? [];
  const more = paths.length - SHOWN_PATHS;
  const what = limit.read_only
    ? "Read-only"
    : paths.length > 0
      ? `May edit ${paths.slice(0, SHOWN_PATHS).join(", ")}${more > 0 ? ` and ${more} more` : ""}`
      : "Limited";
  return `${what} until ${until}${handoff.status === "blocked" ? "; no edits while blocked" : ""}`;
}
